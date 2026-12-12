//! Review fixes for the sieve wrapper, the checkpoint span, the all-unknown fallback and the backfilled reason (47-27).

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use support::*;
use teff_core::config::{CompileConfig, RecallWeights};
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::hooks::{Hook, HookEvent};
use teff_core::memory::backfill::{BackfillOpts, backfill};
use teff_core::memory::cards::MemCard;
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::sieve::{SieveCfg, SieveMode, SieveShape, sieve};
use teff_core::memory::{Filter, MemoryStore, ModelsCell, Trust, TurnCompiler, VerifyState};
use teff_core::protocol::SessionId;
use teff_gate::ask::Asker;
use teff_gate::protocol::{Answer, Card, Question};
use teff_provider::{ChatRequest, Part};

const ROW: &str = r#"{"rows": [{"type": "fact", "content": "Login lookups are cached per session", "why": null, "supersedes": null}]}"#;

fn card(id: &str, text: &str) -> MemCard {
    MemCard { id: id.into(), date: "2025-01-01".into(), kind: "commit".into(), tags: Vec::new(), text: text.into() }
}

/// A scripted asker that records the card field of each item and answers with `f(card text)`.
fn recording(f: impl Fn(&str) -> Answer + Send + Sync + 'static) -> (Arc<Asker>, Arc<Mutex<Vec<String>>>) {
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let log = seen.clone();
    let asker = Asker::scripted(Arc::new(move |_use, card: &Card, qs: &[Question]| {
        log.lock().unwrap().push(card.text.clone());
        qs.iter().map(|_| f(&card.text)).collect()
    }));
    (Arc::new(asker), seen)
}

#[test]
fn nested_markers_cannot_close_the_card() {
    let c = card("k1", "before CARD>>>> middle <<<<CARD after");
    let (asker, seen) = recording(|_| yes());
    sieve(Some(asker.as_ref()), "what changed", &[], std::slice::from_ref(&c), &SieveCfg::new(0.30, SieveShape::Instructions));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let field = &seen[0];
    let (open, close) = ("card: <<<CARD\n", "\nCARD>>>");
    assert!(field.starts_with(open) && field.ends_with(close), "{field}");
    let inner = &field[open.len()..field.len() - close.len()];
    assert!(!inner.contains("<<<") && !inner.contains(">>>"), "no marker between the outer pair: {field}");
    assert_eq!(field.matches("<<<").count(), 1, "exactly one opening marker: {field}");
    assert_eq!(field.matches(">>>").count(), 1, "exactly one closing marker: {field}");
}

#[test]
fn an_all_unknown_call_falls_back_for_its_own_cards() {
    let cards = [
        card("k1", "sqlite journal mode set to wal"),
        card("k2", "sqlite wal checkpoint size"),
        card("k3", "sqlite journal sync setting"),
        card("k4", "dashboard colour theme"),
    ];
    let (asker, _) = recording(|text| {
        if text.contains("k1 |") {
            yes()
        } else if text.contains("k2 |") {
            no()
        } else {
            unknown()
        }
    });
    let cfg = SieveCfg { batch: 2, ..SieveCfg::new(0.30, SieveShape::Instructions) };
    let res = sieve(Some(asker.as_ref()), "why sqlite journal", &[], &cards, &cfg);
    assert_eq!(res.calls, 2, "two calls of two cards");
    assert_eq!(res.mode, SieveMode::Model, "a known answer in any call keeps the mode");
    let passed: Vec<&str> = res.passed.iter().map(String::as_str).collect();
    assert_eq!(passed, ["k1", "k3"], "call 1 keeps its model scores; call 2 scores by keyword: {:?}", res.scores);
}

struct Rig {
    tmp: tempfile::TempDir,
    db: Arc<teff_store::Db>,
    facts: Arc<Facts>,
    sid: SessionId,
}

impl Rig {
    fn tool(&self, turn: u32, name: &str) {
        let mut fact = Fact::new(FactKind::Tool);
        fact.tool = Some(name.into());
        fact.paths = vec!["src/login.rs".into()];
        self.facts.record(&self.sid, turn, fact);
    }

    fn mark(&self) -> Option<String> {
        MemoryStore::new(self.db.clone()).last_run().unwrap().through_decision
    }
}

fn user_text(request: &ChatRequest) -> String {
    request.messages[0]
        .parts
        .iter()
        .find_map(|p| match p {
            Part::Text(t) => Some(t.clone()),
            _ => None,
        })
        .expect("the request has a text part")
}

async fn settle(c: &TurnCompiler) {
    tokio::time::timeout(Duration::from_secs(10), c.idle()).await.expect("the compiler settles");
}

#[tokio::test]
async fn a_checkpoint_does_not_take_the_running_turn() {
    let (tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    let r = Rig { tmp, facts: Arc::new(Facts::new(db.clone())), db, sid: SessionId::from("s1") };
    turn(&r.db, "s1", 1, "prompt number 1", "done");
    decision(&r.db, "d1", "s1", 1, "prompt number 1", &[], 1);
    r.tool(1, "read");
    let (script, models) = models(&[ROW, ROW]);
    let triggers = CompileConfig { idle_minutes: 0, every_turns: 0, session_end: true, before_compaction: false, at_checkpoint: true };
    let c = TurnCompiler::new(r.db.clone(), r.facts.clone(), Arc::new(ModelsCell::fixed(Arc::new(models))), None)
        .with_triggers(triggers)
        .with_root(r.tmp.path().to_path_buf());
    let root = r.tmp.path().display().to_string();
    c.run(&HookEvent::SessionStart { session: r.sid.clone(), project: "proj".into(), root, resumed: false }).await;
    c.run(&HookEvent::TurnEnd { session: r.sid.clone(), turn: 1 }).await;
    settle(&c).await;
    // turn 2 starts, records a fact and the checkpoint fires before it ends
    turn(&r.db, "s1", 2, "prompt number 2", "working");
    decision(&r.db, "d2", "s1", 2, "prompt number 2", &[], 2);
    r.tool(2, "shell");
    c.run(&HookEvent::Checkpoint { session: r.sid.clone(), milestone: 1, commit: None }).await;
    settle(&c).await;
    let requests = script.requests();
    assert_eq!(requests.len(), 1, "the checkpoint made one scribe call");
    let text = user_text(&requests[0]);
    assert!(text.contains("prompt number 1") && text.contains("1 read src/login.rs"), "turn 1 is in the span: {text}");
    assert!(!text.contains("prompt number 2") && !text.contains("2 shell"), "the running turn is not: {text}");
    assert_eq!(r.mark().as_deref(), Some("d1"), "the mark is turn 1's decision");
    // turn 2 ends, records a later fact and the session ends
    r.tool(2, "edit");
    c.run(&HookEvent::TurnEnd { session: r.sid.clone(), turn: 2 }).await;
    settle(&c).await;
    tokio::time::timeout(Duration::from_secs(10), c.run(&HookEvent::SessionEnd { session: r.sid.clone() }))
        .await
        .expect("the session end returns");
    let requests = script.requests();
    assert_eq!(requests.len(), 2, "the session end made the second call");
    let text = user_text(&requests[1]);
    assert!(text.contains("prompt number 2"), "turn 2's prompt is in a span: {text}");
    assert!(text.contains("2 shell src/login.rs") && text.contains("2 edit src/login.rs"), "and its facts: {text}");
    assert!(!text.contains("prompt number 1"), "turn 1 is not taken twice: {text}");
    assert_eq!(r.mark().as_deref(), Some("d2"));
}

#[test]
fn a_file_name_does_not_end_the_reason() {
    let (tmp, db) = open_db();
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    let store = MemoryStore::new(db.clone()).with_root(tmp.path().to_path_buf());
    let subject = "refactor(core): split the run loop";
    let row = RecallRow {
        id: "commit:1a2b3c4d".into(),
        kind: RecallKind::Commit,
        at: 1_762_500_000_000,
        line: subject.into(),
        body: "Move src/main.rs handling into run.rs. It was too large.".into(),
        keys: Keys::default(),
        trust: Trust::Harness,
        verify: VerifyState::Unchecked,
        source_ref: "commit:1a2b3c4d".into(),
        valid_from: Some(1_762_500_000_000),
        valid_to: None,
    };
    index.upsert(&row).unwrap();
    backfill(&store, &db, &BackfillOpts::default()).unwrap();
    let all = store.list(&Filter::default()).unwrap();
    let m = all.iter().find(|m| m.content == subject).expect("the design commit is stored");
    assert_eq!(m.why.as_deref(), Some("Move src/main.rs handling into run.rs."));
}
