//! The reviewer cascade in the asker, and the yes/no band in the decoder.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use teff_gate::ask::{AnswerSink, Asker, Use, judge_cascade_counts, judge_tier_counts, reset_scripted_counts};
use teff_gate::judge::{
    AnswerMeta, CascadeMeta, Judge, JudgeError, JudgeMode, JudgeReply, JudgeRequest, Limits, Redactor, ReviewReply,
    ReviewRequest, Reviewer, Tier,
};
use teff_gate::labels::answer_from_probabilities;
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
    reset_scripted_counts();
    (guard, Restore)
}

fn yes_no(text: &str) -> Question {
    Question { kind: Kind::Noul, text: text.into(), options: vec!["no".into(), "yes".into()] }
}

fn choice(text: &str) -> Question {
    Question { kind: Kind::Choice, text: text.into(), options: vec!["a".into(), "b".into(), "c".into()] }
}

const BAND: (f32, f32) = (0.30, 0.90);

fn noul(p: f32) -> Answer {
    answer_from_probabilities(&yes_no("q"), vec![p], BAND, "judge-model")
}

// A remote-shaped tier: each question gets the answer its text names in `table`, else unknown with no probabilities.
struct Remote {
    table: Vec<(&'static str, Answer)>,
    calls: AtomicUsize,
    fail: Option<JudgeError>,
}

impl Remote {
    fn new(table: Vec<(&'static str, Answer)>) -> Arc<Self> {
        Arc::new(Self { table, calls: AtomicUsize::new(0), fail: None })
    }
    fn failing(error: JudgeError) -> Arc<Self> {
        Arc::new(Self { table: vec![], calls: AtomicUsize::new(0), fail: Some(error) })
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl Judge for Remote {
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
        self.calls.fetch_add(1, Ordering::SeqCst);
        reqs.iter()
            .map(|r| {
                if let Some(e) = self.fail {
                    return Err(e);
                }
                let answers = r
                    .questions
                    .iter()
                    .map(|q| {
                        self.table
                            .iter()
                            .find(|(text, _)| *text == q.text)
                            .map(|(_, a)| a.clone())
                            .unwrap_or_else(|| teff_gate::ask::unknown(0))
                    })
                    .collect();
                Ok(JudgeReply { answers, usage: None, provider: "prov".into(), model: "judge-model".into(), latency_ms: 3 })
            })
            .collect()
    }
}

type Seen = Vec<(String, String, Option<String>)>;

type ReplyFn = Box<dyn Fn(&str) -> Result<ReviewReply, JudgeError> + Send + Sync>;

// What the reviewer saw (card, question, session) and what it answers per question text.
struct Review {
    seen: Mutex<Seen>,
    batches: AtomicUsize,
    reply: ReplyFn,
}

impl Review {
    fn new(reply: impl Fn(&str) -> Result<ReviewReply, JudgeError> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { seen: Mutex::new(vec![]), batches: AtomicUsize::new(0), reply: Box::new(reply) })
    }
    fn says(decoded: Decoded) -> Arc<Self> {
        Self::new(move |_| Ok(ReviewReply { decoded, model: "reviewer-model".into() }))
    }
    fn requests(&self) -> Seen {
        self.seen.lock().unwrap().clone()
    }
}

impl Reviewer for Review {
    fn review_batch(&self, reqs: &[ReviewRequest<'_>]) -> Vec<Result<ReviewReply, JudgeError>> {
        self.batches.fetch_add(1, Ordering::SeqCst);
        reqs.iter()
            .map(|r| {
                self.seen.lock().unwrap().push((r.card.text.clone(), r.question.text.clone(), r.session.map(str::to_owned)));
                (self.reply)(&r.question.text)
            })
            .collect()
    }
}

#[derive(Default)]
struct Sink {
    rows: Mutex<Vec<(String, Answer, AnswerMeta)>>,
    warnings: Mutex<Vec<String>>,
}

impl Sink {
    fn row(&self, question: &str) -> (Answer, AnswerMeta) {
        let rows = self.rows.lock().unwrap();
        let (_, a, m) = rows.iter().find(|(q, _, _)| q == question).expect("a recorded row");
        (a.clone(), m.clone())
    }
}

impl AnswerSink for Sink {
    fn record(&self, _: Use, _: &Card, _: &Question, _: &Answer) {
        panic!("the asker records through record_judged");
    }
    fn record_judged(&self, _: Use, _: &Card, q: &Question, a: &Answer, meta: &AnswerMeta) {
        self.rows.lock().unwrap().push((q.text.clone(), a.clone(), meta.clone()));
    }
    fn session_id(&self) -> Option<String> {
        Some("session-1".into())
    }
    fn warning(&self, cause: &str) {
        self.warnings.lock().unwrap().push(cause.into());
    }
}

struct Mask;
impl Redactor for Mask {
    fn redact(&self, text: &str) -> String {
        text.replace("SECRET", "<redacted>")
    }
}

fn asker(remote: Arc<Remote>, reviewer: Option<Arc<Review>>) -> (Asker, Arc<Sink>) {
    let sink = Arc::new(Sink::default());
    let ask = Asker::new(Arc::new(|s| s.split_whitespace().count()), Some(sink.clone()));
    ask.set_remote(remote);
    ask.set_redactor(Arc::new(Mask));
    if let Some(r) = reviewer {
        ask.set_reviewer(r);
    }
    (ask, sink)
}

fn three() -> Vec<Question> {
    vec![yes_no("covered?"), yes_no("in scope?"), yes_no("met?")]
}

fn three_answers() -> Vec<(&'static str, Answer)> {
    vec![("covered?", noul(0.95)), ("in scope?", noul(0.5)), ("met?", noul(0.1))]
}

#[test]
fn the_band_decodes_at_or_below_as_no_at_or_above_as_yes_and_strictly_inside_as_unsure() {
    for (p, expected) in [
        (0.20, Decoded::Noul(false)),
        (0.95, Decoded::Noul(true)),
        (0.30, Decoded::Noul(false)),
        (0.60, Decoded::Unknown),
        (0.90, Decoded::Noul(true)),
    ] {
        let a = noul(p);
        assert_eq!(a.decoded, expected, "p {p}");
        assert_eq!(a.probabilities, vec![p], "probabilities are kept");
    }
    // Below the low bound is no even when the value is above one half.
    let a = answer_from_probabilities(&yes_no("q"), vec![0.55], (0.60, 0.90), "m");
    assert_eq!(a.decoded, Decoded::Noul(false));
}

#[test]
fn choice_answers_keep_the_confidence_floors_and_a_rejected_one_is_unsure() {
    let q = choice("which?");
    let sure = answer_from_probabilities(&q, vec![0.8, 0.1, 0.1], BAND, "m");
    assert_eq!(sure.decoded, Decoded::Choice(0));
    let flat = answer_from_probabilities(&q, vec![0.4, 0.35, 0.25], BAND, "m");
    assert_eq!(flat.decoded, Decoded::Unknown);
    assert_eq!(flat.probabilities, vec![0.4, 0.35, 0.25]);
}

#[test]
fn only_the_unsure_question_goes_to_the_reviewer_with_the_redacted_card() {
    let (_g, _r) = setup();
    let reviewer = Review::says(Decoded::Noul(true));
    let (ask, sink) = asker(Remote::new(three_answers()), Some(reviewer.clone()));
    let card = Card { text: "plan with SECRET inside".into() };
    let answers = ask.ask(Use::Coverage, &card, &three());
    assert_eq!(reviewer.batches.load(Ordering::SeqCst), 1);
    assert_eq!(
        reviewer.requests(),
        vec![("plan with <redacted> inside".to_string(), "in scope?".to_string(), Some("session-1".to_string()))],
        "one request, one question, the redacted card"
    );
    assert_eq!(answers[0].decoded, Decoded::Noul(true));
    assert_eq!(answers[2].decoded, Decoded::Noul(false));
    let a = &answers[1];
    assert_eq!((a.decoded, a.probabilities.clone(), a.checkpoint.as_str()), (Decoded::Noul(true), vec![1.0], "reviewer-model"));
    // The record keeps the judge's own probabilities and says who resolved the answer.
    let (stored, meta) = sink.row("in scope?");
    assert_eq!(stored, *a);
    assert_eq!(meta.tier, Tier::Remote);
    assert_eq!(
        meta.cascade,
        Some(CascadeMeta { first_probabilities: vec![0.5], reviewer_model: Some("reviewer-model".into()), resolved: true })
    );
    let (_, confident) = sink.row("covered?");
    assert_eq!(
        confident.cascade,
        Some(CascadeMeta { first_probabilities: vec![0.95], reviewer_model: None, resolved: false }),
        "a confident remote answer keeps its own probabilities and no reviewer"
    );
    let totals = judge_cascade_counts();
    assert_eq!(totals.len(), 1);
    assert_eq!((totals[0].1.unsure, totals[0].1.resolved, totals[0].1.unresolved), (1, 1, 0));
    // A resolved question is a remote answer and not an unknown one.
    assert_eq!(judge_tier_counts()[0].1.remote, 3);
    assert_eq!(judge_tier_counts()[0].1.remote_unknown, 0);
}

#[test]
fn a_reviewer_answer_for_a_choice_question_is_one_hot() {
    let (_g, _r) = setup();
    let flat = answer_from_probabilities(&choice("which?"), vec![0.4, 0.35, 0.25], BAND, "judge-model");
    let reviewer = Review::says(Decoded::Choice(2));
    let (ask, _) = asker(Remote::new(vec![("which?", flat)]), Some(reviewer.clone()));
    let answers = ask.ask(Use::Difficulty, &Card { text: "c".into() }, &[choice("which?")]);
    assert_eq!(answers[0].decoded, Decoded::Choice(2));
    assert_eq!(answers[0].probabilities, vec![0.0, 0.0, 1.0]);
}

#[test]
fn a_failing_refusing_or_misfitting_reviewer_leaves_the_answer_unsure() {
    let (_g, _r) = setup();
    let cases: [(Arc<Review>, &str); 3] = [
        (Review::new(|_| Err(JudgeError::Timeout)), "judge cascade: timeout"),
        (Review::says(Decoded::Unknown), ""),
        (Review::says(Decoded::Choice(1)), ""),
    ];
    for (reviewer, warning) in cases {
        reset_scripted_counts();
        let (ask, sink) = asker(Remote::new(three_answers()), Some(reviewer));
        let answers = ask.ask(Use::Coverage, &Card { text: "plan".into() }, &three());
        assert_eq!(answers[1].decoded, Decoded::Unknown);
        assert_eq!(answers[1].probabilities, vec![0.5], "the judge's probabilities stay");
        assert_eq!(answers[0].decoded, Decoded::Noul(true));
        let (_, meta) = sink.row("in scope?");
        let cascade = meta.cascade.expect("cascade meta");
        assert!(!cascade.resolved);
        assert!(cascade.reviewer_model.is_some(), "it was sent");
        let counts = judge_cascade_counts()[0].1;
        assert_eq!((counts.unsure, counts.resolved, counts.unresolved), (1, 0, 1));
        let warnings = sink.warnings.lock().unwrap().clone();
        assert_eq!(warnings.iter().filter(|w| w.starts_with("judge cascade")).count(), usize::from(!warning.is_empty()));
        if !warning.is_empty() {
            assert_eq!(warnings, [warning]);
        }
    }
}

#[test]
fn a_reviewer_that_has_no_model_warns_once_and_leaves_the_answer_unsure() {
    let (_g, _r) = setup();
    let reviewer = Review::new(|_| Err(JudgeError::Unavailable("no reviewer model")));
    let (ask, sink) = asker(Remote::new(three_answers()), Some(reviewer));
    for _ in 0..2 {
        let answers = ask.ask(Use::Coverage, &Card { text: "plan".into() }, &three());
        assert_eq!(answers[1].decoded, Decoded::Unknown);
    }
    assert_eq!(sink.warnings.lock().unwrap().clone(), ["judge cascade: no reviewer model"]);
}

#[test]
fn the_cascade_off_sends_nothing() {
    let (_g, _r) = setup();
    let reviewer = Review::says(Decoded::Noul(true));
    let (ask, sink) = asker(Remote::new(three_answers()), Some(reviewer.clone()));
    ask.set_cascade(false);
    let answers = ask.ask(Use::Coverage, &Card { text: "plan".into() }, &three());
    assert_eq!(reviewer.batches.load(Ordering::SeqCst), 0);
    assert_eq!(answers[1].decoded, Decoded::Unknown);
    assert!(judge_cascade_counts().is_empty());
    let (_, meta) = sink.row("in scope?");
    assert_eq!(meta.cascade.map(|c| c.reviewer_model), Some(None), "never sent");
}

#[test]
fn mode_off_asks_nothing() {
    let (_g, _r) = setup();
    let reviewer = Review::says(Decoded::Noul(true));
    let remote = Remote::new(three_answers());
    let (ask, _) = asker(remote.clone(), Some(reviewer.clone()));
    ask.set_mode(JudgeMode::Off);
    let answers = ask.ask(Use::Coverage, &Card { text: "plan".into() }, &three());
    assert!(answers.iter().all(|a| a.decoded == Decoded::Unknown));
    assert_eq!((remote.calls(), reviewer.batches.load(Ordering::SeqCst)), (0, 0));
}

#[test]
fn a_malformed_remote_reply_or_a_transport_failure_is_not_cascaded() {
    let (_g, _r) = setup();
    // No answer for any question: the remote reply carries no usable probabilities.
    let reviewer = Review::says(Decoded::Noul(true));
    let (ask, sink) = asker(Remote::new(vec![]), Some(reviewer.clone()));
    let answers = ask.ask(Use::Coverage, &Card { text: "plan".into() }, &three());
    assert!(answers.iter().all(|a| a.decoded == Decoded::Unknown && a.probabilities.is_empty()));
    assert_eq!(sink.warnings.lock().unwrap().clone(), ["judge remote: malformed reply"]);
    let reviewer_failing = Review::says(Decoded::Noul(true));
    let (ask, _) = asker(Remote::failing(JudgeError::Timeout), Some(reviewer_failing.clone()));
    ask.ask(Use::Coverage, &Card { text: "plan".into() }, &three());
    assert_eq!(reviewer.batches.load(Ordering::SeqCst) + reviewer_failing.batches.load(Ordering::SeqCst), 0);
    assert!(judge_cascade_counts().is_empty());
}

#[test]
fn an_unknown_answer_of_the_scripted_tier_is_not_cascaded() {
    let (_g, _r) = setup();
    let reviewer = Review::says(Decoded::Noul(true));
    let ask = Asker::scripted(Arc::new(|_, _, qs| {
        qs.iter()
            .map(|_| Answer { probabilities: vec![0.5], decoded: Decoded::Unknown, checkpoint: "scripted".into(), cached: false })
            .collect()
    }));
    ask.set_reviewer(reviewer.clone());
    let answers = ask.ask(Use::Coverage, &Card { text: "plan".into() }, &three());
    assert!(answers.iter().all(|a| a.decoded == Decoded::Unknown));
    assert_eq!(reviewer.batches.load(Ordering::SeqCst), 0);
}

#[test]
fn without_a_reviewer_the_answers_are_as_before() {
    let (_g, _r) = setup();
    let (ask, sink) = asker(Remote::new(three_answers()), None);
    let answers = ask.ask(Use::Coverage, &Card { text: "plan".into() }, &three());
    assert_eq!(answers[1].decoded, Decoded::Unknown);
    assert_eq!(answers[1].probabilities, vec![0.5]);
    assert!(judge_cascade_counts().is_empty());
    assert!(sink.warnings.lock().unwrap().is_empty());
}
