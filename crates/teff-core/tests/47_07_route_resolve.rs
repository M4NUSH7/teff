//! Routing a question to a kind with a scope check, and resolving its scope (47-07).

use std::sync::{Arc, Mutex};

use teff_core::memory::ask::AskRequest;
use teff_core::memory::route::{AskKind, Routed, route};
use teff_core::sot::Vocabulary;
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};

const KIND_Q: &str = "What kind of question about the project's past work is this?";
const SCOPE_Q: &str = "in scope: does the question ask about this project's own past work, decisions, changes or history?";
const OPTIONS: [&str; 5] = [
    "timeline: how something changed over time",
    "latest: the most recent change or decision on something",
    "lookup: one fact, or where something is",
    "why: the reason for a decision",
    "open: anything else",
];
const KINDS: [AskKind; 5] = [AskKind::Timeline, AskKind::Latest, AskKind::Lookup, AskKind::Why, AskKind::Open];

type Seen = Arc<Mutex<Vec<(Use, String, Vec<Question>)>>>;

fn vocab() -> Vocabulary {
    Vocabulary::parse(
        "[[keyword]]\nname = \"DECISIONS\"\ndescription = \"the decision layer\"\naliases = [\"decision layer\", \"decisions record\"]\npaths = [\"src/decisions/**\"]\n\n\
         [[keyword]]\nname = \"AUTH\"\ndescription = \"login and sessions\"\npaths = [\"src/auth/**\"]\n",
    )
    .unwrap()
}

fn choice(i: usize) -> Answer {
    let probabilities = (0..5).map(|j| if j == i { 0.84 } else { 0.04 }).collect();
    Answer { probabilities, decoded: Decoded::Choice(i), checkpoint: "test".into(), cached: false }
}

fn noul(p: Option<f32>) -> Answer {
    match p {
        Some(p) => Answer { probabilities: vec![p], decoded: Decoded::Noul(p >= 0.5), checkpoint: "test".into(), cached: false },
        None => Answer { probabilities: vec![], decoded: Decoded::Unknown, checkpoint: "none".into(), cached: false },
    }
}

/// An asker that records every item and answers the route request with `kind` and `scope`, a keyword request with yes.
fn asker(kind: Option<usize>, scope: Option<f32>) -> (Asker, Seen) {
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let asker = Asker::scripted(Arc::new(move |use_, card: &Card, qs: &[Question]| {
        log.lock().unwrap().push((use_, card.text.clone(), qs.to_vec()));
        if use_ == Use::SotKeyword {
            return qs.iter().map(|_| noul(Some(0.9))).collect();
        }
        let routed = qs.first().is_some_and(|q| q.kind == Kind::Choice);
        qs.iter()
            .enumerate()
            .map(|(i, _)| match (routed, i) {
                (true, 0) => kind.map_or_else(|| noul(None), choice),
                _ => noul(scope),
            })
            .collect()
    }));
    (asker, seen)
}

fn req(question: &str) -> AskRequest {
    AskRequest { question: question.into(), ..AskRequest::default() }
}

fn ask(question: &str, kind: Option<usize>, scope: Option<f32>) -> (Routed, Seen) {
    let (asker, seen) = asker(kind, scope);
    (route(Some(&asker), &vocab(), &req(question)), seen)
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn one_call_carries_a_choice_and_a_scope_check() {
    let (_, seen) = ask("what is the decision layer", Some(2), Some(0.9));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "one call");
    let (use_, card, qs) = &seen[0];
    assert_eq!(*use_, Use::MemoryRelevant);
    assert!(card.contains("what is the decision layer"), "{card}");
    assert_eq!(qs.len(), 2);
    assert_eq!((qs[0].kind, qs[0].text.as_str()), (Kind::Choice, KIND_Q));
    assert_eq!(qs[0].options, strings(&OPTIONS));
    assert_eq!((qs[1].kind, qs[1].text.as_str()), (Kind::Noul, SCOPE_Q));
}

#[test]
fn choice_sets_the_kind() {
    for (i, want) in KINDS.into_iter().enumerate() {
        let (routed, _) = ask("the decision layer", Some(i), Some(0.9));
        assert_eq!(routed.kind, want, "option {i}");
    }
}

#[test]
fn unsure_choice_uses_the_rule_fallback() {
    let (routed, _) = ask("why did we pick the decision layer", None, Some(0.9));
    assert_eq!(routed.kind, AskKind::Why);
}

#[test]
fn rule_fallback_order_is_why_timeline_latest_lookup_open() {
    let cases = [
        ("why is the decision layer slow", AskKind::Why),
        ("I wonder what the reason for this is", AskKind::Why),
        ("history of the decision layer", AskKind::Timeline),
        ("how did decisions evolve", AskKind::Timeline),
        ("the latest change to the decision layer", AskKind::Latest),
        ("last decision on auth", AskKind::Latest),
        ("where is the decision layer", AskKind::Lookup),
        ("which file holds the decision layer", AskKind::Lookup),
        ("tell me about the decision layer", AskKind::Open),
        ("why did the latest build fail", AskKind::Why),
        ("how did the latest change land", AskKind::Timeline),
        ("what is the history of billing", AskKind::Timeline),
    ];
    for (question, want) in cases {
        let routed = route(None, &vocab(), &req(question));
        assert_eq!(routed.kind, want, "{question}");
    }
}

#[test]
fn scope_check_below_point_three_is_out_of_scope() {
    assert!(!ask("the decision layer", Some(4), Some(0.29)).0.in_scope);
    assert!(ask("the decision layer", Some(4), Some(0.30)).0.in_scope);
    assert!(ask("the decision layer", Some(4), None).0.in_scope, "no answer counts as in scope");
}

#[test]
fn scope_resolves_through_aliases_and_globs() {
    let routed = route(None, &vocab(), &req("what is the decision layer"));
    assert_eq!(routed.scope.tags, ["DECISIONS"]);
    assert_eq!(routed.scope.paths, ["src/decisions/**"]);
    assert!(routed.scope.is_resolved());
    let by_scope = AskRequest { question: "what happened".into(), scope: Some("decisions record".into()), since: Some(5), ..AskRequest::default() };
    let routed = route(None, &vocab(), &by_scope);
    assert_eq!(routed.scope.tags, ["DECISIONS"]);
    assert_eq!(routed.scope.since, Some(5));
}

#[test]
fn explicit_path_tokens_become_paths() {
    let routed = route(None, &vocab(), &req("what changed in src/a/b.rs"));
    assert_eq!(routed.scope.paths, ["src/a/b.rs"]);
    assert!(routed.scope.tags.is_empty());
    let routed = route(None, &vocab(), &req("changes under src/other/"));
    assert!(routed.scope.paths.contains(&"src/other/".to_string()), "{:?}", routed.scope.paths);
}

#[test]
fn empty_resolution_makes_one_pick_tags_call() {
    let (routed, seen) = ask("what happened with the invoices", Some(4), Some(0.9));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "the route call and one resolve call");
    assert_eq!(seen[0].0, Use::MemoryRelevant);
    assert_eq!(seen[1].0, Use::SotKeyword);
    assert_eq!(routed.scope.tags, ["AUTH", "DECISIONS"]);
}

#[test]
fn without_an_asker_no_call_is_made() {
    let routed = route(None, &vocab(), &req("why did we pick the decision layer"));
    assert_eq!(routed.kind, AskKind::Why);
    assert_eq!(routed.scope.tags, ["DECISIONS"]);
    assert!(routed.in_scope);
}
