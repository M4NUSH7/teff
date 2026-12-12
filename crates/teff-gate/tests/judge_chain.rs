use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use teff_gate::ask::{AnswerSink, Asker, TierCount, Use, judge_tier_counts, reset_scripted_counts};
use teff_gate::judge::{
    AnswerMeta, ContextSource, Judge, JudgeContext, JudgeError, JudgeMode, JudgeReply, JudgeRequest, JudgeUsage,
    Limits, Redactor, Tier,
};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

static SERIAL: Mutex<()> = Mutex::new(());

struct Restore;
impl Drop for Restore {
    fn drop(&mut self) {
        reset_scripted_counts();
    }
}

fn setup() -> (std::sync::MutexGuard<'static, ()>, Restore) {
    let guard = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let restore = Restore;
    reset_scripted_counts();
    (guard, restore)
}

fn q() -> Question {
    Question { kind: Kind::Noul, text: "true?".into(), options: vec![] }
}

fn answer(p: f32, model: &str) -> Answer {
    Answer { probabilities: vec![p], decoded: Decoded::Noul(p >= 0.5), checkpoint: model.into(), cached: false }
}

type Outcome = Result<(), JudgeError>;

// A remote-shaped stub: records what it saw and either answers or fails every request.
struct Stub {
    leaves: bool,
    limits: Limits,
    outcome: Outcome,
    calls: AtomicUsize,
    seen: Mutex<Vec<(String, Option<String>)>>,
}

impl Stub {
    fn remote(outcome: Outcome) -> Arc<Self> {
        Arc::new(Self {
            leaves: true,
            limits: Limits { max_questions: 12, max_card_tokens: 6000 },
            outcome,
            calls: AtomicUsize::new(0),
            seen: Mutex::new(vec![]),
        })
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Judge for Stub {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        self.leaves
    }
    fn limits(&self) -> Limits {
        self.limits
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        reqs.iter()
            .map(|r| {
                self.seen.lock().unwrap().push((r.card.text.clone(), r.context.map(|c| c.text.clone())));
                self.outcome.map(|()| JudgeReply {
                    answers: r.questions.iter().map(|_| answer(0.9, "remote-model")).collect(),
                    usage: Some(JudgeUsage { input_tokens: 10, output_tokens: 2, cost_usd: Some(0.001) }),
                    provider: "prov".into(),
                    model: "remote-model".into(),
                    latency_ms: 7,
                })
            })
            .collect()
    }
}

#[derive(Default)]
struct Sink {
    rows: Mutex<Vec<(String, AnswerMeta)>>,
    warnings: Mutex<Vec<String>>,
    usage: AtomicUsize,
}

impl AnswerSink for Sink {
    fn record(&self, _: Use, _: &Card, _: &Question, _: &Answer) {
        panic!("the asker records through record_judged");
    }
    fn record_judged(&self, _: Use, card: &Card, _: &Question, _: &Answer, meta: &AnswerMeta) {
        self.rows.lock().unwrap().push((card.text.clone(), meta.clone()));
    }
    fn usage(&self, _: Use, _: &JudgeReply) {
        self.usage.fetch_add(1, Ordering::SeqCst);
    }
    fn warning(&self, cause: &str) {
        self.warnings.lock().unwrap().push(cause.into());
    }
}

// The scripted asker is the local tier; its script counts calls.
fn local(sink: &Arc<Sink>) -> (Asker, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let ask = Asker::scripted(Arc::new(move |_, _, qs| {
        seen.fetch_add(1, Ordering::SeqCst);
        qs.iter().map(|_| answer(0.2, "scripted-fixture")).collect()
    }))
    .with_sink(sink.clone());
    (ask, calls)
}

fn card(text: &str) -> Card {
    Card { text: text.into() }
}

#[test]
fn a_failed_remote_falls_through_to_scripted_and_a_good_remote_never_reaches_it() {
    let (_serial, _restore) = setup();
    let sink = Arc::new(Sink::default());
    let (ask, scripted_calls) = local(&sink);
    let remote = Stub::remote(Err(JudgeError::Timeout));
    ask.set_remote(remote.clone());
    let rows = ask.ask_batch(Use::Scope, &[(card("c"), vec![q(), q()]), (card("d"), vec![q()])]);
    assert_eq!(rows[0][0].checkpoint, "scripted-fixture");
    assert_eq!((remote.calls(), scripted_calls.load(Ordering::SeqCst)), (1, 2));
    assert!(sink.rows.lock().unwrap().iter().all(|(_, m)| m.tier == Tier::Scripted));
    assert_eq!(
        judge_tier_counts(),
        vec![(Use::Scope, TierCount { remote: 0, scripted: 3, fallback: 0, remote_unknown: 0, scripted_unknown: 0 })]
    );
    ask.ask(Use::Scope, &card("c"), &[q()]);
    assert_eq!(*sink.warnings.lock().unwrap(), vec!["judge remote: timeout".to_string()]);

    reset_scripted_counts();
    let sink = Arc::new(Sink::default());
    let (ask, scripted_calls) = local(&sink);
    ask.set_remote(Stub::remote(Ok(())));
    let rows = ask.ask(Use::Scope, &card("c"), &[q(), q()]);
    assert_eq!(rows[0].checkpoint, "remote-model");
    assert_eq!(scripted_calls.load(Ordering::SeqCst), 0);
    let recorded = sink.rows.lock().unwrap().clone();
    assert!(recorded.iter().all(|(_, m)| m.tier == Tier::Remote && m.model.as_deref() == Some("remote-model")));
    assert_eq!(sink.usage.load(Ordering::SeqCst), 1);
    assert_eq!(
        judge_tier_counts(),
        vec![(Use::Scope, TierCount { remote: 2, scripted: 0, fallback: 0, remote_unknown: 0, scripted_unknown: 0 })]
    );
}

// A remote tier whose replies are shaped wrongly: no answers, answers without probabilities, or too few.
#[derive(Clone, Copy)]
enum Shape {
    Empty,
    NoProbabilities,
    Short,
}

struct Odd(Shape);

impl Judge for Odd {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        true
    }
    fn limits(&self) -> Limits {
        Limits { max_questions: 12, max_card_tokens: 6000 }
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        reqs.iter()
            .map(|r| {
                let answers = match self.0 {
                    Shape::Empty => vec![],
                    Shape::NoProbabilities => r.questions.iter().map(|_| crate::unknown_answer()).collect(),
                    Shape::Short => r.questions.iter().skip(1).map(|_| answer(0.9, "remote-model")).collect(),
                };
                Ok(JudgeReply { answers, usage: None, provider: "prov".into(), model: "remote-model".into(), latency_ms: 7 })
            })
            .collect()
    }
}

fn unknown_answer() -> Answer {
    teff_gate::ask::unknown(0)
}

#[test]
fn a_malformed_or_short_remote_reply_goes_on_to_scripted_in_auto() {
    let (_serial, _restore) = setup();
    for shape in [Shape::Empty, Shape::NoProbabilities, Shape::Short] {
        reset_scripted_counts();
        let sink = Arc::new(Sink::default());
        let (ask, scripted_calls) = local(&sink);
        ask.set_remote(Arc::new(Odd(shape)));
        let rows = ask.ask_batch(Use::Scope, &[(card("c"), vec![q(), q()]), (card("d"), vec![q()])]);
        assert!(rows.iter().flatten().all(|a| a.checkpoint == "scripted-fixture"), "{:?}", rows);
        assert_eq!(scripted_calls.load(Ordering::SeqCst), 2);
        assert!(sink.rows.lock().unwrap().iter().all(|(_, m)| m.tier == Tier::Scripted));
        assert!(sink.warnings.lock().unwrap().contains(&"judge remote: malformed reply".to_string()));
    }
}

#[test]
fn a_malformed_remote_reply_alone_leaves_the_answers_unknown() {
    let (_serial, _restore) = setup();
    let sink = Arc::new(Sink::default());
    let (ask, scripted_calls) = local(&sink);
    ask.set_remote(Arc::new(Odd(Shape::NoProbabilities)));
    ask.set_mode(JudgeMode::Remote);
    let rows = ask.ask(Use::Scope, &card("c"), &[q(), q()]);
    assert!(rows.iter().all(|a| a.decoded == Decoded::Unknown));
    assert_eq!(scripted_calls.load(Ordering::SeqCst), 0);
    assert!(sink.rows.lock().unwrap().iter().all(|(_, m)| m.tier == Tier::Fallback));
}

#[test]
fn modes_off_remote_and_missing_consent_keep_cards_where_they_belong() {
    let (_serial, _restore) = setup();
    let sink = Arc::new(Sink::default());
    let (ask, scripted_calls) = local(&sink);
    let remote = Stub::remote(Ok(()));
    ask.set_remote(remote.clone());

    ask.set_mode(JudgeMode::Off);
    let rows = ask.ask(Use::Scope, &card("secret card"), &[q(), q()]);
    assert!(rows.iter().all(|a| a.decoded == Decoded::Unknown));
    assert_eq!((remote.calls(), scripted_calls.load(Ordering::SeqCst)), (0, 0));
    assert!(sink.rows.lock().unwrap().iter().all(|(_, m)| m.tier == Tier::Fallback));
    assert!(!ask.available());

    let failing = Stub::remote(Err(JudgeError::Server));
    ask.set_remote(failing.clone());
    ask.set_mode(JudgeMode::Remote);
    let rows = ask.ask(Use::Scope, &card("c"), &[q()]);
    assert_eq!(rows[0].decoded, Decoded::Unknown);
    assert_eq!((failing.calls(), scripted_calls.load(Ordering::SeqCst)), (1, 0));

    // Without judge_remote_ok the mode that reaches the asker has no remote tier.
    ask.set_remote(remote.clone());
    assert_eq!(JudgeMode::Auto.with_remote_consent(false), JudgeMode::Off);
    assert_eq!(JudgeMode::Remote.with_remote_consent(false), JudgeMode::Off);
    assert_eq!(JudgeMode::Auto.with_remote_consent(true), JudgeMode::Auto);
    ask.set_mode(JudgeMode::Auto.with_remote_consent(false));
    ask.ask(Use::Scope, &card("c"), &[q()]);
    assert_eq!((remote.calls(), scripted_calls.load(Ordering::SeqCst)), (0, 0));
    ask.set_mode(JudgeMode::Remote.with_remote_consent(false));
    ask.ask(Use::Scope, &card("c"), &[q()]);
    assert_eq!((remote.calls(), scripted_calls.load(Ordering::SeqCst)), (0, 0));
    assert!(!ask.available());
}

#[test]
fn size_limits_skip_a_tier_not_the_call() {
    let (_serial, _restore) = setup();
    let sink = Arc::new(Sink::default());
    let (ask, scripted_calls) = local(&sink);
    let remote = Stub::remote(Ok(()));
    ask.set_remote(remote.clone());
    let big = card(&"word ".repeat(2000));

    ask.set_mode(JudgeMode::Off);
    assert_eq!(ask.ask(Use::Scope, &big, &[q()])[0].decoded, Decoded::Unknown);
    assert_eq!(scripted_calls.load(Ordering::SeqCst), 0);

    ask.set_mode(JudgeMode::Auto);
    let rows = ask.ask(Use::Scope, &big, &[q()]);
    assert_eq!(rows[0].checkpoint, "remote-model");
    assert_eq!((remote.calls(), scripted_calls.load(Ordering::SeqCst)), (1, 0));

    let rows = ask.ask(Use::Scope, &card("c"), &vec![q(); 13]);
    assert!(rows.iter().all(|a| a.decoded == Decoded::Unknown));
    assert_eq!((remote.calls(), scripted_calls.load(Ordering::SeqCst)), (1, 0));
}

struct Mask;
impl Redactor for Mask {
    fn redact(&self, text: &str) -> String {
        text.replace("SECRET", "[x]")
    }
}

struct Ctx(AtomicUsize);
impl ContextSource for Ctx {
    fn context(&self, _: Use, _: &Card) -> Option<JudgeContext> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Some(JudgeContext { text: "state SECRET".into(), sha: "abc".into() })
    }
}

#[test]
fn only_a_tier_that_leaves_the_machine_gets_context_and_redaction() {
    let (_serial, _restore) = setup();
    let sink = Arc::new(Sink::default());
    let (ask, scripted_calls) = local(&sink);
    let source = Arc::new(Ctx(AtomicUsize::new(0)));
    ask.set_context_source(source.clone());
    ask.set_redactor(Arc::new(Mask));
    let remote = Stub::remote(Ok(()));
    ask.set_remote(remote.clone());

    ask.ask(Use::Scope, &card("token SECRET"), &[q()]);
    assert_eq!(remote.seen.lock().unwrap()[0], ("token [x]".to_string(), Some("state [x]".to_string())));
    let (shown, meta) = sink.rows.lock().unwrap()[0].clone();
    assert_eq!((shown.as_str(), meta.context_sha.as_deref()), ("token [x]", Some("abc")));

    sink.rows.lock().unwrap().clear();
    ask.set_remote(Stub::remote(Err(JudgeError::Auth)));
    ask.ask(Use::Scope, &card("token SECRET"), &[q()]);
    let (shown, meta) = sink.rows.lock().unwrap()[0].clone();
    assert_eq!((shown.as_str(), meta.tier, meta.context_sha), ("token SECRET", Tier::Scripted, None));

    // With no remote tier only the scripted slot answers, and it gets no context.
    sink.rows.lock().unwrap().clear();
    let before = source.0.load(Ordering::SeqCst);
    let (alone, alone_calls) = local(&sink);
    alone.set_context_source(source.clone());
    alone.set_redactor(Arc::new(Mask));
    alone.ask(Use::Scope, &card("token SECRET"), &[q()]);
    assert_eq!(source.0.load(Ordering::SeqCst), before);
    assert_eq!(alone_calls.load(Ordering::SeqCst), 1);
    assert_eq!(scripted_calls.load(Ordering::SeqCst), 1);
    assert_eq!(sink.rows.lock().unwrap()[0].0, "token SECRET");
}

// A remote that reports itself unusable (every model cooling).
struct Cooling(Arc<Stub>);
impl Judge for Cooling {
    fn tier(&self) -> Tier {
        self.0.tier()
    }
    fn leaves_machine(&self) -> bool {
        true
    }
    fn limits(&self) -> Limits {
        self.0.limits()
    }
    fn usable(&self) -> bool {
        false
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        self.0.ask_batch(reqs)
    }
}

#[test]
fn an_unusable_remote_builds_no_context() {
    let (_serial, _restore) = setup();
    let sink = Arc::new(Sink::default());
    let (ask, _) = local(&sink);
    let source = Arc::new(Ctx(AtomicUsize::new(0)));
    ask.set_context_source(source.clone());
    ask.set_remote(Arc::new(Cooling(Stub::remote(Err(JudgeError::Unavailable("cooling"))))));

    ask.ask_batch(Use::Scope, &[(card("one"), vec![q()]), (card("two"), vec![q()])]);
    assert_eq!(source.0.load(Ordering::SeqCst), 0);
}

#[test]
fn a_batch_of_three_items_with_one_card_builds_the_context_once() {
    let (_serial, _restore) = setup();
    let sink = Arc::new(Sink::default());
    let (ask, _) = local(&sink);
    let source = Arc::new(Ctx(AtomicUsize::new(0)));
    ask.set_context_source(source.clone());
    let remote = Stub::remote(Ok(()));
    ask.set_remote(remote.clone());

    let items = [
        (card("same"), vec![q()]),
        (card("same"), vec![q(), q()]),
        (card("same"), vec![q()]),
    ];
    ask.ask_batch(Use::Scope, &items);
    assert_eq!(remote.seen.lock().unwrap().len(), 3);
    assert_eq!(source.0.load(Ordering::SeqCst), 1);

    ask.ask_batch(
        Use::Scope,
        &[(card("one"), vec![q()]), (card("two"), vec![q()])],
    );
    assert_eq!(source.0.load(Ordering::SeqCst), 3);
}
