//! The scribe replaces the model summary and the periodic extraction: when it runs, what it leaves alone and when it defers (47-04b).

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;
use std::time::Duration;

use support::*;
use teff_core::config::CompileConfig;
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::hooks::{Hook, HookEvent, HookKind};
use teff_core::memory::{Filter, MemoryStore, ModelsCell, TurnCompiler};
use teff_core::models::Models;
use teff_core::protocol::SessionId;
use teff_store::Db;

const ROW: &str = r#"{"rows": [{"type": "fact", "content": "Login lookups are cached per session", "why": null, "supersedes": null}]}"#;
const STORED: &str = "Login lookups are cached per session";

struct Rig {
    tmp: tempfile::TempDir,
    db: Arc<Db>,
    facts: Arc<Facts>,
    sid: SessionId,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    Rig { tmp, facts: Arc::new(Facts::new(db.clone())), db, sid: SessionId::from("s1") }
}

/// Every trigger off; a test turns on the one it is about.
fn off() -> CompileConfig {
    CompileConfig { idle_minutes: 0, every_turns: 0, session_end: false, before_compaction: false, at_checkpoint: false }
}

impl Rig {
    /// `n` turns of session s1, each with its messages and a decision `d<turn>`.
    fn turns(&self, n: u32) {
        for t in 1..=n {
            let prompt = format!("prompt number {t}");
            turn(&self.db, "s1", t, &prompt, "done");
            decision(&self.db, &format!("d{t}"), "s1", t, &prompt, &[], i64::from(t));
        }
    }

    fn tool(&self, turn: u32, name: &str, error: Option<&str>) {
        let mut fact = Fact::new(FactKind::Tool);
        fact.tool = Some(name.into());
        fact.paths = vec!["src/login.rs".into()];
        fact.exit_code = error.map(|_| 1);
        fact.error = error.map(str::to_string);
        self.facts.record(&self.sid, turn, fact);
    }

    fn compiler(&self, models: Arc<dyn Models>, triggers: CompileConfig) -> TurnCompiler {
        TurnCompiler::new(self.db.clone(), self.facts.clone(), Arc::new(ModelsCell::fixed(models)), None)
            .with_triggers(triggers)
            .with_root(self.tmp.path().to_path_buf())
    }

    async fn start(&self, c: &TurnCompiler) {
        let root = self.tmp.path().display().to_string();
        c.run(&HookEvent::SessionStart { session: self.sid.clone(), project: "proj".into(), root, resumed: false }).await;
    }

    async fn turn_end(&self, c: &TurnCompiler, turn: u32) {
        c.run(&HookEvent::TurnEnd { session: self.sid.clone(), turn }).await;
    }

    fn store(&self) -> MemoryStore {
        MemoryStore::new(self.db.clone()).with_root(self.tmp.path().to_path_buf())
    }

    fn mark(&self) -> Option<String> {
        self.store().last_run().unwrap().through_decision
    }
}

async fn settle(c: &TurnCompiler) {
    tokio::time::timeout(Duration::from_secs(10), c.idle()).await.expect("the compiler settles");
}

fn runs(db: &Db) -> i64 {
    count(db, "SELECT count(*) FROM compile_runs")
}

/// Waits until `compile_runs` holds `n` rows, for a run that no hook call waits for.
async fn until_runs(db: &Db, n: i64, wait: Duration) {
    tokio::time::timeout(wait, async {
        while runs(db) < n {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the scribe run was recorded");
}

#[tokio::test]
async fn a_turn_makes_no_model_call_and_writes_the_mechanical_summary() {
    let r = rig();
    turn(&r.db, "s1", 1, "make login faster", "I cached the lookup.");
    r.tool(1, "read", None);
    r.tool(1, "shell", Some("exit 1: boom"));
    let (script, models) = models(&[r#"{"status": "SUCCESS", "summary": "model text"}"#]);
    let c = r.compiler(Arc::new(models), off());
    r.start(&c).await;
    r.turn_end(&c, 1).await;
    settle(&c).await;
    assert_eq!(script.requests().len(), 0, "a turn end calls no model");
    let s = r.facts.summary(&r.sid, 1).unwrap().expect("the turn has a summary");
    assert_eq!((s.status.as_str(), s.summary.as_str()), ("FAILURE", "tools: read 1, shell 1; error: exit 1: boom"));
    assert_eq!(s.model, None, "the mechanical summary names no model");
}

#[tokio::test]
async fn scribe_runs_at_session_end_and_advances_the_mark() {
    let r = rig();
    r.turns(2);
    let (script, models) = models(&[ROW]);
    let c = r.compiler(Arc::new(models), CompileConfig { session_end: true, ..off() });
    r.start(&c).await;
    tokio::time::timeout(Duration::from_secs(10), c.run(&HookEvent::SessionEnd { session: r.sid.clone() }))
        .await
        .expect("the session end returns");
    assert_eq!(script.requests().len(), 1, "one scribe call for the span");
    let stored = r.store().list(&Filter::default()).unwrap();
    assert_eq!(stored.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), [STORED]);
    assert_eq!(r.mark().as_deref(), Some("d2"), "the mark is the last prompt of the span");
    assert_eq!(runs(&r.db), 1);
}

#[tokio::test]
async fn scribe_runs_before_compaction() {
    for enabled in [true, false] {
        let r = rig();
        r.turns(1);
        let (script, models) = models(&[ROW]);
        let c = r.compiler(Arc::new(models), CompileConfig { before_compaction: enabled, ..off() });
        r.start(&c).await;
        tokio::time::timeout(Duration::from_secs(10), c.run(&HookEvent::PreCompact { session: r.sid.clone(), context_used: 0.9 }))
            .await
            .expect("the hook returns");
        settle(&c).await;
        assert_eq!(script.requests().len(), usize::from(enabled), "before_compaction {enabled}");
        assert_eq!(r.mark().as_deref(), enabled.then_some("d1"));
    }
}

#[tokio::test]
async fn scribe_runs_on_checkpoint_when_enabled() {
    for enabled in [true, false] {
        let r = rig();
        r.turns(2);
        let (script, models) = models(&[ROW]);
        let c = r.compiler(Arc::new(models), CompileConfig { at_checkpoint: enabled, ..off() });
        if enabled {
            assert!(c.wants(HookKind::Checkpoint, None), "the hook asks for the checkpoint event");
        }
        r.start(&c).await;
        c.run(&HookEvent::Checkpoint { session: r.sid.clone(), milestone: 1, commit: None }).await;
        settle(&c).await;
        assert_eq!(script.requests().len(), usize::from(enabled), "at_checkpoint {enabled}");
        assert_eq!(r.mark().as_deref(), enabled.then_some("d1"));
    }
}

#[tokio::test]
async fn scribe_runs_after_idle() {
    let r = rig();
    r.turns(1);
    let (script, models) = models(&[ROW]);
    // idle_minutes counts whole minutes; the wait below is real time, as in the compile trigger tests.
    let c = r.compiler(Arc::new(models), CompileConfig { idle_minutes: 1, ..off() });
    r.start(&c).await;
    r.turn_end(&c, 1).await;
    assert_eq!(script.requests().len(), 0, "nothing runs before the idle time has passed");
    until_runs(&r.db, 1, Duration::from_secs(90)).await;
    assert_eq!(script.requests().len(), 1, "the idle timer fires one run");
    assert_eq!(r.mark().as_deref(), Some("d1"));
    let stored = r.store().list(&Filter::default()).unwrap();
    assert_eq!(stored.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), [STORED]);
}

#[tokio::test]
async fn every_turns_zero_means_no_periodic_run() {
    for every in [0u32, 20] {
        let r = rig();
        r.turns(20);
        let (script, models) = models(&[ROW]);
        let c = r.compiler(Arc::new(models), CompileConfig { every_turns: every, ..off() });
        r.start(&c).await;
        for t in 1..=20 {
            r.turn_end(&c, t).await;
        }
        settle(&c).await;
        assert_eq!(script.requests().len(), usize::from(every == 20), "every_turns {every} over 20 turns");
    }
}

#[tokio::test]
async fn next_start_writes_a_span_left_by_a_crashed_session() {
    let r = rig();
    session(&r.db, "s2", None, "orchestrator");
    // s1 made two decisions and never ended: no session end, no run, so the mark is still empty.
    r.turns(2);
    let (script, models) = models(&[ROW]);
    let c = r.compiler(Arc::new(models), off());
    c.run(&HookEvent::SessionStart {
        session: SessionId::from("s2"),
        project: "proj".into(),
        root: r.tmp.path().display().to_string(),
        resumed: false,
    })
    .await;
    settle(&c).await;
    until_runs(&r.db, 1, Duration::from_secs(10)).await;
    assert_eq!(script.requests().len(), 1, "the start of the new session runs the scribe once");
    assert_eq!(r.mark().as_deref(), Some("d2"), "the span of the crashed session is written");
    let stored = r.store().list(&Filter::default()).unwrap();
    assert_eq!(stored.iter().map(|m| m.content.as_str()).collect::<Vec<_>>(), [STORED]);
}

#[tokio::test]
async fn no_model_defers_without_moving_the_mark() {
    let r = rig();
    r.turns(1);
    let c = r.compiler(Arc::new(NoModels), CompileConfig { session_end: true, ..off() });
    r.start(&c).await;
    tokio::time::timeout(Duration::from_secs(10), c.run(&HookEvent::SessionEnd { session: r.sid.clone() }))
        .await
        .expect("the session end returns");
    assert_eq!(runs(&r.db), 1, "the deferral is recorded as a run");
    let report: String = r
        .db
        .read(|conn| Ok(conn.query_row("SELECT report FROM compile_runs ORDER BY started_at DESC, id DESC LIMIT 1", [], |row| row.get(0))?))
        .unwrap();
    assert!(report.starts_with("scribe deferred:"), "{report}");
    assert!(report.contains("set the utility role"), "the report carries the hint: {report}");
    assert_eq!(r.mark(), None, "the mark does not move");
    assert_eq!(count(&r.db, "SELECT count(*) FROM errors"), 0, "a deferral is not an error row");
}

#[tokio::test]
async fn invalid_reply_does_not_move_the_mark() {
    let r = rig();
    r.turns(1);
    let (script, models) = models(&["nope", "still nope"]);
    let c = r.compiler(Arc::new(models), CompileConfig { session_end: true, ..off() });
    r.start(&c).await;
    tokio::time::timeout(Duration::from_secs(10), c.run(&HookEvent::SessionEnd { session: r.sid.clone() }))
        .await
        .expect("the session end returns");
    assert_eq!(script.requests().len(), 2, "one retry with the error");
    assert_eq!(count(&r.db, "SELECT count(*) FROM errors WHERE code = 'memory_scribe'"), 1, "one error row");
    assert_eq!(r.mark(), None, "the span is retried at the next trigger");
    assert!(r.store().list(&Filter::default()).unwrap().is_empty());
}

/// The turn facts of a two-turn session, and how many model calls it made.
async fn facts_after_a_session(scribe: bool) -> (Vec<Fact>, usize) {
    let r = rig();
    r.turns(2);
    r.tool(1, "read", None);
    r.tool(2, "shell", Some("exit 2: bad"));
    let (script, models) = models(&[ROW]);
    let c = r.compiler(Arc::new(models), CompileConfig { session_end: scribe, ..off() });
    r.start(&c).await;
    for t in 1..=2 {
        r.turn_end(&c, t).await;
    }
    settle(&c).await;
    tokio::time::timeout(Duration::from_secs(10), c.run(&HookEvent::SessionEnd { session: r.sid.clone() }))
        .await
        .expect("the session end returns");
    let facts = r.facts.for_session(&r.sid).unwrap().into_iter().map(|stored| stored.fact).collect();
    (facts, script.requests().len())
}

#[tokio::test]
async fn facts_are_identical_with_and_without_the_scribe() {
    let (with, calls) = facts_after_a_session(true).await;
    let (without, none) = facts_after_a_session(false).await;
    assert_eq!(calls, 1, "the scribe ran in the first session");
    assert_eq!(none, 0, "and not in the second");
    assert_eq!(with.len(), 2, "the two tool facts and nothing else");
    assert_eq!(with, without, "no model writes a fact");
}
