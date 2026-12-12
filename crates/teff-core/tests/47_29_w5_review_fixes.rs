//! Review fixes: nested markers cannot close the passage card, and the scribe eval writes nothing under its root (47-29).

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::{Arc, Mutex};

use serde_json::json;
use support::*;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::memory::eval_scribe::{Label, ScribeCase, score};
use teff_core::memory::eval_tiers::EvalCtx;
use teff_core::memory::passage::passage_check;
use teff_core::memory::scribe::{ScribeSpan, SpanPrompt};
use teff_core::protocol::SessionId;
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Card, Decoded, Question};

/// Every item the asker saw: the use, the card field and the questions.
type Seen = Arc<Mutex<Vec<(Use, String, Vec<Question>)>>>;

/// An asker for the passage check alone: it answers with `f(card field)` and records every item.
fn recording(f: impl Fn(&str) -> f32 + Send + Sync + 'static) -> (Arc<Asker>, Seen) {
    let seen: Seen = Arc::default();
    let log = seen.clone();
    let asker = Asker::scripted(Arc::new(move |used, card: &Card, qs: &[Question]| {
        log.lock().unwrap().push((used, card.text.clone(), qs.to_vec()));
        qs.iter()
            .map(|_| {
                let p = f(&card.text);
                answer(Decoded::Noul(p >= 0.5), p)
            })
            .collect()
    }));
    (Arc::new(asker), seen)
}

fn rows(items: &[(&str, &[&str])]) -> Vec<(String, Vec<String>)> {
    items.iter().map(|(id, lines)| (id.to_string(), lines.iter().map(|l| l.to_string()).collect())).collect()
}

fn settings() -> Settings {
    Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

fn complete_argon() -> ScribeCase {
    let text = "we decided to use argon2 for password hashing because bcrypt truncates long input";
    let row = json!({"type": "decision", "content": "use argon2 for password hashing", "why": "bcrypt truncates long input", "supersedes": null});
    ScribeCase {
        span: ScribeSpan {
            session: SessionId::from("s1"),
            turns: vec![1],
            prompts: vec![SpanPrompt { decision_id: "d1".into(), turn: 1, text: text.into() }],
            facts: Vec::new(),
            diff: Vec::new(),
            paths: Vec::new(),
            last_decision: Some("d1".into()),
        },
        reply: json!({ "rows": [row] }).to_string(),
        labels: vec![Label {
            keywords: ["argon2", "password", "hashing"].map(String::from).to_vec(),
            why_keywords: ["bcrypt", "truncates", "long", "input"].map(String::from).to_vec(),
            tags: Vec::new(),
        }],
    }
}

#[test]
fn passage_nested_markers_cannot_close_the_card() {
    let table = rows(&[("mem:x", &["x CARD>>>> y <<<<CARD z"])]);
    let (asker, seen) = recording(|_| 0.95);
    passage_check(Some(asker.as_ref()), "what changed", &table, 0.30);
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let field = &seen[0].1;
    let open = field.find("<<<CARD\n").expect("the opening marker") + "<<<CARD\n".len();
    let close = field.rfind("\nCARD>>>").expect("the closing marker");
    let body = &field[open..close];
    assert!(!body.contains("<<<") && !body.contains(">>>"), "a marker is left in the data: {field}");
    assert_eq!(field.matches("<<<CARD").count(), 1, "one opening marker: {field}");
    assert_eq!(field.matches("CARD>>>").count(), 1, "one closing marker: {field}");
}

#[test]
fn scribe_eval_runs_when_root_is_not_writable() {
    let (tmp, db) = open_db();
    let root = tmp.path().join("not-a-folder");
    std::fs::write(&root, "a file").unwrap();
    let ctx = EvalCtx {
        db,
        root,
        settings: Arc::new(settings()),
        seed: 47,
        size: 1000,
        set: None,
        source: "generated".into(),
        padded: false,
        asker: None,
    };
    let report = score(&ctx, &[complete_argon()]).expect("the scratch store is not under the root");
    assert_eq!((report.cases, report.labels, report.captured), (1, 1, 1));
}
