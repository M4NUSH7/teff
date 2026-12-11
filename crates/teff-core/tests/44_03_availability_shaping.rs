mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use support::{FakeClock, FakeSleep};
use teff_core::judge_avail::{Availability, Lane, MAX_OPEN, SHORT_RETRY, Verdict, classify};
use teff_core::judge_dispatch::{DispatchCfg, ItemOutcome, LaneFailure, LaneRun, WireLog, WireStatus, run_on_lane};
use teff_core::judge_shape::{halve, plan_groups, request_tokens};
use teff_core::judge_transport::{DecisionTransport, Source, TransportError, TransportLimits, TransportReply};
use teff_gate::ask::Use;
use teff_gate::judge::{JudgeContext, JudgeRequest, JudgeUsage};
use teff_gate::protocol::{Card, Kind, Question};

const TAG: &str = "aaaa";

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

fn fallback(open_for: Duration, halve: bool, reason: &str) -> Verdict {
    Verdict::Fallback { open_for, halve, reason: reason.to_string() }
}

fn words(text: &str) -> usize {
    text.split_whitespace().count()
}

fn wide() -> TransportLimits {
    TransportLimits { max_items: usize::MAX, max_questions: 1000, max_tokens: 262_144 }
}

#[derive(Clone, Debug)]
struct Call {
    cards: Vec<String>,
    questions: usize,
    timeout: Duration,
}

type Rule = Box<dyn Fn(usize, &Call) -> Result<(), TransportError> + Send + Sync>;

/// A transport that replays a rule per call; an answer is the number of its card, `card-7` gives `[7.0]`.
struct Fake {
    limits: TransportLimits,
    rule: Rule,
    calls: Mutex<Vec<Call>>,
    in_flight: AtomicUsize,
    peak: AtomicUsize,
}

impl Fake {
    fn new(limits: TransportLimits, rule: Rule) -> Arc<Fake> {
        Arc::new(Fake {
            limits,
            rule,
            calls: Mutex::new(Vec::new()),
            in_flight: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        })
    }

    fn ok() -> Arc<Fake> {
        Fake::new(wide(), Box::new(|_, _| Ok(())))
    }

    fn always(error: TransportError) -> Arc<Fake> {
        Fake::new(wide(), Box::new(move |_, _| Err(error.clone())))
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn peak(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }
}

impl DecisionTransport for Fake {
    fn source(&self) -> Source {
        Source::Google
    }

    fn model(&self) -> &str {
        "fake-model"
    }

    fn limits(&self) -> TransportLimits {
        self.limits
    }

    fn send<'a>(
        &'a self,
        reqs: &'a [JudgeRequest<'a>],
        timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        let call = Call {
            cards: reqs.iter().map(|r| r.card.text.clone()).collect(),
            questions: reqs.iter().map(|r| r.questions.len()).sum(),
            timeout,
        };
        let index = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(call.clone());
            calls.len() - 1
        };
        let verdict = (self.rule)(index, &call);
        let answers: Vec<Vec<Option<Vec<f32>>>> = reqs
            .iter()
            .map(|r| {
                let n = r.card.text.strip_prefix("card-").and_then(|t| t.parse::<f32>().ok()).unwrap_or(0.0);
                r.questions.iter().map(|_| Some(vec![n])).collect()
            })
            .collect();
        Box::pin(async move {
            let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            for _ in 0..5 {
                tokio::task::yield_now().await;
            }
            self.in_flight.fetch_sub(1, Ordering::SeqCst);
            verdict?;
            Ok(TransportReply {
                model: "fake-model".into(),
                answers,
                usage: Some(JudgeUsage { input_tokens: 10, output_tokens: 0, cost_usd: Some(0.001) }),
            })
        })
    }
}

/// Requests `card-0`, `card-1`, ... each with `counts[i]` noul questions.
struct Items {
    cards: Vec<Card>,
    questions: Vec<Vec<Question>>,
}

fn question(text: &str) -> Question {
    Question { kind: Kind::Noul, text: text.to_string(), options: vec!["no".into(), "yes".into()] }
}

impl Items {
    fn with_counts(counts: &[usize]) -> Items {
        Items {
            cards: (0..counts.len()).map(|i| Card { text: format!("card-{i}") }).collect(),
            questions: counts.iter().map(|&n| (0..n).map(|_| question("is it ok")).collect()).collect(),
        }
    }

    fn new(count: usize) -> Items {
        Items::with_counts(&vec![1; count])
    }

    fn reqs(&self) -> Vec<JudgeRequest<'_>> {
        self.cards
            .iter()
            .zip(&self.questions)
            .map(|(card, questions)| JudgeRequest { use_: Use::Scope, card, questions, context: None })
            .collect()
    }
}

struct Env {
    clock: FakeClock,
    sleep: FakeSleep,
    cfg: DispatchCfg,
}

fn env() -> Env {
    let clock = FakeClock::new();
    let sleep = FakeSleep::new();
    let cfg = DispatchCfg {
        single_timeout: secs(2),
        batch_timeout: secs(10),
        cooldown: secs(60),
        count: Arc::new(words),
        sleep: sleep.sleep_fn(),
    };
    Env { clock, sleep, cfg }
}

fn lane_of(fake: &Arc<Fake>, concurrency: usize) -> Lane {
    Lane::new(fake.clone(), concurrency)
}

async fn run(lane: &Lane, items: &Items, env: &Env) -> Result<LaneRun, LaneFailure> {
    let reqs = items.reqs();
    let now = env.clock.now_fn();
    run_on_lane(lane, &reqs, &env.cfg, &now, TAG).await
}

fn answered(value: f32) -> ItemOutcome {
    ItemOutcome::Answered { answers: vec![Some(vec![value])] }
}

fn wire(status: WireStatus, questions: u32) -> WireLog {
    WireLog { status, questions }
}

fn rate_limited(secs_: u64) -> TransportError {
    TransportError::RateLimited { retry_after: Some(secs(secs_)) }
}

#[test]
fn classify_table() {
    let cooldown = secs(60);
    assert_eq!(SHORT_RETRY, secs(2));
    assert_eq!(MAX_OPEN, secs(600));
    let cases = [
        (TransportError::Timeout, fallback(cooldown, false, "timeout")),
        (TransportError::Server { status: 503 }, fallback(cooldown, false, "503")),
        (rate_limited(1), Verdict::RetrySame(secs(1))),
        (rate_limited(2), Verdict::RetrySame(secs(2))),
        (rate_limited(3), fallback(secs(3), true, "rate limited")),
        (rate_limited(30), fallback(secs(30), true, "rate limited")),
        (rate_limited(5000), fallback(MAX_OPEN, true, "rate limited")),
        (TransportError::RateLimited { retry_after: None }, fallback(cooldown, true, "rate limited")),
        (TransportError::Auth, Verdict::KeyRejected),
        (TransportError::LimitExceeded { rule: "too many".into() }, Verdict::Split),
        (TransportError::Blocked { code: "safety".into() }, Verdict::Blocked),
        (TransportError::Malformed, Verdict::Malformed),
        (TransportError::Unavailable("connection"), fallback(cooldown, false, "connection")),
    ];
    for (error, want) in cases {
        assert_eq!(classify(&error, cooldown), want, "{error:?}");
    }
    // The cooldown only matters where the reply names no delay.
    assert_eq!(classify(&TransportError::Timeout, secs(5)), fallback(secs(5), false, "timeout"));
}

#[tokio::test]
async fn short_retry_waits_then_retries_same_lane() {
    let env = env();
    let fake = Fake::new(
        wide(),
        Box::new(|index, _| if index == 0 { Err(rate_limited(1)) } else { Ok(()) }),
    );
    let lane = lane_of(&fake, 8);
    let items = Items::new(1);
    let result = run(&lane, &items, &env).await.unwrap();
    assert_eq!(env.sleep.waits(), vec![secs(1)]);
    assert_eq!(fake.calls().len(), 2);
    assert_eq!(lane.availability(env.clock.now(), TAG), Availability::Closed);
    assert_eq!(lane.concurrency(), 8);
    assert_eq!(result.items, vec![answered(0.0)]);
    assert_eq!(result.model, "fake-model");
}

#[tokio::test]
async fn second_short_429_falls_back() {
    let env = env();
    let fake = Fake::always(rate_limited(1));
    let lane = lane_of(&fake, 8);
    let failure = run(&lane, &Items::new(1), &env).await.unwrap_err();
    assert_eq!(failure.reason, "rate limited");
    assert!(
        matches!(&failure.verdict, Verdict::Fallback { halve: true, reason, .. } if reason == "rate limited"),
        "{:?}",
        failure.verdict
    );
    assert_eq!(env.sleep.waits(), vec![secs(1)], "the first 429 is waited out, the second is not");
    assert_eq!(fake.calls().len(), 2);
    assert_eq!(lane.concurrency(), 4);
    assert!(matches!(lane.availability(env.clock.now(), TAG), Availability::Open { until: Some(_) }));
    assert_eq!(lane.last_reason().as_deref(), Some("rate limited"));
}

#[tokio::test]
async fn long_429_opens_for_the_given_delay_and_halves() {
    let env = env();
    // Calls 0 to 2 are limited for 30 s; call 3 onward succeed.
    let fake = Fake::new(
        wide(),
        Box::new(|index, _| if index <= 2 { Err(rate_limited(30)) } else { Ok(()) }),
    );
    let lane = lane_of(&fake, 8);
    let items = Items::new(1);
    let started = env.clock.now();
    let failure = run(&lane, &items, &env).await.unwrap_err();
    assert_eq!(failure.reason, "rate limited");
    assert_eq!(
        lane.availability(started, TAG),
        Availability::Open { until: Some(started + secs(30)) }
    );
    assert_eq!(lane.concurrency(), 4);
    assert!(env.sleep.waits().is_empty(), "a long delay is not waited out");
    run(&lane, &items, &env).await.unwrap_err();
    assert_eq!(lane.concurrency(), 2);
    lane.close();
    assert_eq!(lane.concurrency(), 8);
    assert_eq!(lane.availability(started, TAG), Availability::Closed);

    // The next call after the deadline is the probe; its success closes the lane and restores concurrency.
    run(&lane, &items, &env).await.unwrap_err();
    assert_eq!(lane.concurrency(), 4);
    env.clock.advance(secs(30));
    assert_eq!(lane.availability(env.clock.now(), TAG), Availability::Probe);
    assert!(lane.take_probe(env.clock.now()));
    let result = run(&lane, &items, &env).await.unwrap();
    assert_eq!(result.items, vec![answered(0.0)]);
    assert_eq!(lane.availability(env.clock.now(), TAG), Availability::Closed);
    assert_eq!(lane.concurrency(), 8);
}

#[test]
fn breaker_probe_goes_to_one_caller() {
    let clock = FakeClock::new();
    let lane = lane_of(&Fake::ok(), 8);
    let t0 = clock.now();
    assert_eq!(lane.availability(t0, TAG), Availability::Closed);
    lane.open(t0, secs(30), "rate limited");
    assert_eq!(lane.availability(t0, TAG), Availability::Open { until: Some(t0 + secs(30)) });
    assert_eq!(lane.last_reason().as_deref(), Some("rate limited"));
    clock.advance(secs(29));
    assert!(matches!(lane.availability(clock.now(), TAG), Availability::Open { .. }));
    assert!(!lane.take_probe(clock.now()), "no probe before the deadline");

    clock.advance(secs(1));
    assert_eq!(lane.availability(clock.now(), TAG), Availability::Probe);
    assert!(lane.take_probe(clock.now()), "the first caller gets the probe");
    assert!(!lane.take_probe(clock.now()), "the second caller does not");
    assert!(matches!(lane.availability(clock.now(), TAG), Availability::Open { .. }));

    // A failed probe reopens with the new delay and the next deadline has its own probe.
    lane.open(clock.now(), secs(60), "timeout");
    assert_eq!(lane.availability(clock.now(), TAG), Availability::Open { until: Some(clock.now() + secs(60)) });
    clock.advance(secs(60));
    assert_eq!(lane.availability(clock.now(), TAG), Availability::Probe);
    assert!(lane.take_probe(clock.now()));

    // A successful probe closes the lane.
    lane.close();
    assert_eq!(lane.availability(clock.now(), TAG), Availability::Closed);
}

#[tokio::test]
async fn key_rejected_stays_open_until_the_key_changes() {
    let clock = FakeClock::new();
    let lane = lane_of(&Fake::ok(), 8);
    lane.reject_key("aaaa");
    assert_eq!(lane.availability(clock.now(), "aaaa"), Availability::Open { until: None });
    clock.advance(secs(100_000));
    assert_eq!(lane.availability(clock.now(), "aaaa"), Availability::Open { until: None });
    assert_eq!(lane.availability(clock.now(), "bbbb"), Availability::Closed);

    // A 401 on a call rejects the key it was sent with.
    let env = env();
    let fake = Fake::always(TransportError::Auth);
    let lane = lane_of(&fake, 8);
    let failure = run(&lane, &Items::new(1), &env).await.unwrap_err();
    assert_eq!(failure.verdict, Verdict::KeyRejected);
    assert_eq!(lane.availability(env.clock.now(), TAG), Availability::Open { until: None });
    assert_eq!(lane.availability(env.clock.now(), "cccc"), Availability::Closed);
}

#[test]
fn plan_groups_respects_all_three_limits() {
    let count = |s: &str| words(s);
    let many = Items::new(2500);
    let reqs = many.reqs();
    let limits = TransportLimits { max_items: usize::MAX, max_questions: 1000, max_tokens: usize::MAX };
    assert_eq!(plan_groups(&reqs, &limits, &count), vec![0..1000, 1000..2000, 2000..2500]);

    let five = Items::new(5);
    let reqs = five.reqs();
    let limits = TransportLimits { max_items: 1, max_questions: 1000, max_tokens: usize::MAX };
    assert_eq!(plan_groups(&reqs, &limits, &count), vec![0..1, 1..2, 2..3, 3..4, 4..5]);

    // A token limit splits where the sum would pass it.
    let six = Items::new(6);
    let reqs = six.reqs();
    let each = request_tokens(&reqs[0], &count);
    assert_eq!(each, 1 + 3 + 1 + 1, "card, question text and both options");
    let limits = TransportLimits { max_items: usize::MAX, max_questions: 1000, max_tokens: each * 2 + 1 };
    assert_eq!(plan_groups(&reqs, &limits, &count), vec![0..2, 2..4, 4..6]);
    let limits = TransportLimits { max_items: usize::MAX, max_questions: 1000, max_tokens: each * 2 - 1 };
    assert_eq!(plan_groups(&reqs, &limits, &count), vec![0..1, 1..2, 2..3, 3..4, 4..5, 5..6]);

    // The context counts too.
    let ctx = JudgeContext { text: "two words".into(), sha: "abc".into() };
    let with_context =
        JudgeRequest { use_: Use::Scope, card: &six.cards[0], questions: &six.questions[0], context: Some(&ctx) };
    assert_eq!(request_tokens(&with_context, &count), each + 2);

    // One request over the limit forms its own range and its neighbours do not join it.
    let mut big = Items::new(5);
    big.cards[2].text = vec!["word"; 100].join(" ");
    let reqs = big.reqs();
    let limits = TransportLimits { max_items: usize::MAX, max_questions: 1000, max_tokens: each * 2 + 1 };
    assert_eq!(plan_groups(&reqs, &limits, &count), vec![0..2, 2..3, 3..5]);
    big.cards[0].text = vec!["word"; 100].join(" ");
    big.cards[2].text = "card-2".into();
    let reqs = big.reqs();
    assert_eq!(plan_groups(&reqs, &limits, &count), vec![0..1, 1..3, 3..5]);

    // The sum of questions is the limit, not the count of requests.
    let counts = Items::with_counts(&[2, 2, 2, 2]);
    let reqs = counts.reqs();
    let limits = TransportLimits { max_items: usize::MAX, max_questions: 5, max_tokens: usize::MAX };
    assert_eq!(plan_groups(&reqs, &limits, &count), vec![0..2, 2..4]);

    // Halving.
    assert_eq!(halve(2..6), Some((2..4, 4..6)));
    assert_eq!(halve(2..4), Some((2..3, 3..4)));
    assert_eq!(halve(5..6), None);
    let (a, b) = halve(0..3).unwrap();
    assert!(a.start == 0 && a.end == b.start && b.end == 3 && !a.is_empty() && !b.is_empty());
}

#[tokio::test]
async fn groups_are_sent_in_parallel_up_to_concurrency() {
    let env = env();
    let fake = Fake::new(
        TransportLimits { max_items: 1, max_questions: 1000, max_tokens: 262_144 },
        Box::new(|_, _| Ok(())),
    );
    let lane = lane_of(&fake, 2);
    let result = run(&lane, &Items::new(5), &env).await.unwrap();
    assert_eq!(fake.calls().len(), 5);
    assert_eq!(fake.peak(), 2, "two groups in flight, never more");
    let want: Vec<ItemOutcome> = (0..5).map(|i| answered(i as f32)).collect();
    assert_eq!(result.items, want, "answers keep request order");
    assert_eq!(result.usage.unwrap().input_tokens, 50, "usage sums over the groups");
    assert_eq!(result.wire, vec![wire(WireStatus::Ok, 1); 5]);
    assert_eq!(lane.availability(env.clock.now(), TAG), Availability::Closed);
}

#[tokio::test]
async fn limit_exceeded_splits_and_retries_on_the_same_lane() {
    let env = env();
    let fake = Fake::new(
        wide(),
        Box::new(|_, call| {
            if call.cards.len() > 2 {
                Err(TransportError::LimitExceeded { rule: "too many".into() })
            } else {
                Ok(())
            }
        }),
    );
    let lane = lane_of(&fake, 8);
    let result = run(&lane, &Items::new(4), &env).await.unwrap();
    let mut calls = fake.calls();
    assert_eq!(calls.remove(0).cards.len(), 4);
    calls.sort_by(|a, b| a.cards.cmp(&b.cards));
    let halves: Vec<_> = calls.iter().map(|c| c.cards.clone()).collect();
    assert_eq!(halves, vec![vec!["card-0", "card-1"], vec!["card-2", "card-3"]]);
    let want: Vec<ItemOutcome> = (0..4).map(|i| answered(i as f32)).collect();
    assert_eq!(result.items, want);
    assert_eq!(lane.availability(env.clock.now(), TAG), Availability::Closed);

    // A group of one request cannot split.
    let fake = Fake::always(TransportError::LimitExceeded { rule: "too many".into() });
    let lane = lane_of(&fake, 8);
    let failure = run(&lane, &Items::new(1), &env).await.unwrap_err();
    assert_eq!(failure.reason, "limit");
    assert_eq!(failure.verdict, Verdict::Split);
    assert_eq!(fake.calls().len(), 1);
    assert_eq!(failure.wire, vec![wire(WireStatus::Error, 1)]);
}

#[tokio::test]
async fn blocked_is_bisected_to_one_item() {
    let env = env();
    let fake = Fake::new(
        wide(),
        Box::new(|_, call| {
            if call.cards.iter().any(|c| c == "card-1") {
                Err(TransportError::Blocked { code: "safety".into() })
            } else {
                Ok(())
            }
        }),
    );
    let lane = lane_of(&fake, 8);
    let result = run(&lane, &Items::new(3), &env).await.unwrap();
    assert_eq!(result.items, vec![answered(0.0), ItemOutcome::Blocked, answered(2.0)]);
    assert!(fake.calls().iter().any(|c| c.cards == ["card-1"]), "the blocked request is sent alone");
    assert_eq!(lane.availability(env.clock.now(), TAG), Availability::Closed);
}

#[tokio::test]
async fn timeouts_follow_the_question_count() {
    let env = env();
    let fake = Fake::ok();
    let lane = lane_of(&fake, 8);
    run(&lane, &Items::new(1), &env).await.unwrap();
    run(&lane, &Items::with_counts(&[2]), &env).await.unwrap();
    run(&lane, &Items::new(2), &env).await.unwrap();
    let calls = fake.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!((calls[0].questions, calls[0].timeout), (1, secs(2)), "one question, one request");
    assert_eq!((calls[1].questions, calls[1].timeout), (2, secs(10)), "two questions of one request");
    assert_eq!((calls[2].questions, calls[2].timeout), (2, secs(10)), "two requests");
}

#[tokio::test]
async fn wire_log_has_one_entry_per_request() {
    let env = env();
    let fake = Fake::new(
        wide(),
        Box::new(|index, _| if index == 0 { Err(rate_limited(1)) } else { Ok(()) }),
    );
    let lane = lane_of(&fake, 8);
    let result = run(&lane, &Items::new(1), &env).await.unwrap();
    assert_eq!(result.wire, vec![wire(WireStatus::RateLimited, 1), wire(WireStatus::Ok, 1)]);

    let fake = Fake::new(
        wide(),
        Box::new(|_, call| {
            if call.cards.len() > 1 {
                Err(TransportError::LimitExceeded { rule: "too many".into() })
            } else {
                Ok(())
            }
        }),
    );
    let lane = lane_of(&fake, 8);
    let result = run(&lane, &Items::new(2), &env).await.unwrap();
    assert_eq!(result.wire, vec![wire(WireStatus::Error, 2), wire(WireStatus::Ok, 1), wire(WireStatus::Ok, 1)]);

    // A failed call keeps the log of what it sent.
    let fake = Fake::always(TransportError::Server { status: 503 });
    let lane = lane_of(&fake, 8);
    let failure = run(&lane, &Items::new(1), &env).await.unwrap_err();
    assert_eq!(failure.reason, "503");
    assert_eq!(failure.wire, vec![wire(WireStatus::Error, 1)]);
    assert_eq!(lane.concurrency(), 8, "a server error opens the lane but does not halve");
}

#[tokio::test]
async fn malformed_does_not_open_the_breaker() {
    let env = env();
    let fake = Fake::always(TransportError::Malformed);
    let lane = lane_of(&fake, 8);
    let items = Items::with_counts(&[2, 1]);
    let result = run(&lane, &items, &env).await.unwrap();
    assert_eq!(
        result.items,
        vec![
            ItemOutcome::Answered { answers: vec![None, None] },
            ItemOutcome::Answered { answers: vec![None] },
        ]
    );
    assert_eq!(fake.calls().len(), 1);
    assert_eq!(lane.availability(env.clock.now(), TAG), Availability::Closed);
    assert_eq!(lane.concurrency(), 8);
}
