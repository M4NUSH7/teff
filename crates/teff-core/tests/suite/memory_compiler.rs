//! The turn compiler: mechanical summaries with no model call, tags from path rules only, and the
//! session-end budget and project root of the scribe it starts.

use crate::memory_support as support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use support::*;
use teff_core::config::CompileConfig;
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::hooks::{Hook, HookEvent};
use teff_core::memory::{MemoryStore, ModelsCell, TurnCompiler};
use teff_core::models::Models;
use teff_core::protocol::{Event, Op, SessionId};
use teff_core::session::Approvals;
use teff_core::sot::{SotState, Vocabulary};
use teff_core::testing::engine_with;
use teff_provider::{ChatRequest, EventStream, Provider, ProviderError};
use teff_store::Db;

const SOT: &str = "[[keyword]]\nname = \"AUTH\"\ndescription = \"Login\"\npaths = [\"src/auth/**\"]\n\n\
[[keyword]]\nname = \"LEGACY\"\ndescription = \"Old\"\npaths = [\"old/**\"]\nstate = \"inactive\"\n";

struct Rig {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    facts: Arc<Facts>,
    sid: SessionId,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    Rig {
        _tmp: tmp,
        facts: Arc::new(Facts::new(db.clone())),
        db,
        sid: SessionId("s1".into()),
    }
}

impl Rig {
    fn tool(&self, turn: u32, name: &str, paths: &[&str], error: Option<&str>) {
        let mut f = Fact::new(FactKind::Tool);
        f.tool = Some(name.into());
        f.paths = paths.iter().map(|p| p.to_string()).collect();
        f.exit_code = error.map(|_| 1);
        f.error = error.map(str::to_string);
        self.facts.record(&self.sid, turn, f);
    }

    fn compiler(&self, models: Arc<dyn Models>, sot: Option<Arc<SotState>>) -> TurnCompiler {
        TurnCompiler::new(self.db.clone(), self.facts.clone(), Arc::new(ModelsCell::fixed(models)), sot)
    }

    fn summary(&self, turn: u32) -> Option<teff_core::facts::TurnSummary> {
        self.facts.summary(&self.sid, turn).unwrap()
    }
}

fn sot() -> Arc<SotState> {
    Arc::new(SotState::new(std::path::PathBuf::from("."), Vocabulary::parse(SOT).unwrap(), None, None))
}

#[tokio::test]
async fn a_turns_summary_carries_tags_from_the_path_rules_only() {
    let r = rig();
    turn(&r.db, "s1", 1, "make login faster", "I cached the session lookup.");
    r.tool(1, "edit", &["src/auth/login.rs"], None);
    r.tool(1, "shell", &["old/x.rs"], Some("exit 1: boom"));
    let (script, models) = models(&[]);
    r.compiler(Arc::new(models), Some(sot())).run_pending(&r.sid).await;

    let s = r.summary(1).expect("a summary");
    // `old/**` is inactive: only the active path rule counts.
    assert_eq!(s.sot_tags, ["AUTH"]);
    assert_eq!(s.model, None);
    assert!(script.requests().is_empty());
}

#[tokio::test]
async fn a_turns_tags_are_written_to_its_decision_so_sot_search_finds_it() {
    let r = rig();
    decision(&r.db, "d1", "s1", 1, "make login faster", &[], 1);
    decision(&r.db, "d2", "s1", 2, "rename the readme", &[], 2);
    turn(&r.db, "s1", 1, "make login faster", "done");
    r.tool(1, "edit", &["src/auth/login.rs"], None);
    let (_, models) = models(&[r#"{"status": "SUCCESS", "summary": "cached the lookup"}"#]);
    r.compiler(Arc::new(models), Some(sot())).run_pending(&r.sid).await;
    let store = MemoryStore::new(r.db.clone());
    let hits: Vec<String> = store.search("sot:AUTH", 10).unwrap().into_iter().map(|h| h.id).collect();
    assert_eq!(hits, ["d1"]);
}

#[tokio::test]
async fn a_turn_with_a_summary_is_not_compiled_again() {
    let r = rig();
    turn(&r.db, "s1", 1, "p", "a");
    let (script, models) = models(&[]);
    let c = r.compiler(Arc::new(models), None);
    c.run_pending(&r.sid).await;
    r.tool(1, "read", &["a.rs"], None);
    c.run_pending(&r.sid).await;
    assert!(script.requests().is_empty());
    assert_eq!(r.summary(1).unwrap().summary, "tools: none");
}

/// Answers after a delay, to show the next turn does not wait for it.
struct Slow {
    inner: ScriptedProvider,
    delay: Duration,
}

impl Provider for Slow {
    fn id(&self) -> &str {
        "slow"
    }

    fn stream<'a>(&'a self, req: &'a ChatRequest) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            tokio::time::sleep(self.delay).await;
            self.inner.stream(req).await
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        self.inner.list_models()
    }
}

#[tokio::test]
async fn pre_compact_compiles_every_turn_without_a_summary() {
    let r = rig();
    for t in 1..=3 {
        turn(&r.db, "s1", t, "p", "a");
    }
    let (script, models) = models(&[]);
    let c = r.compiler(Arc::new(models), None);
    c.run(&HookEvent::PreCompact { session: r.sid.clone(), context_used: 0.9 }).await;
    c.idle().await;
    assert!(script.requests().is_empty());
    assert_eq!((1..=3).map(|t| r.summary(t).unwrap().summary).collect::<Vec<_>>(), ["tools: none"; 3]);
}

#[tokio::test]
async fn the_wired_session_summarises_each_turn_in_the_background_and_waits_at_its_end() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    // the subject is turn summaries: keep the session-end scribe from adding a request
    let home = teff_core::testing::test_home(&root);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[memory.compile]
session_end = false
").unwrap();
    let agent = ScriptedProvider::new(vec![text_reply("did it")]);
    let (utility, utility_models) = models(&[]);
    let utility_models = Arc::new(utility_models);
    let (mut front, handle) = engine_with(&root, agent.clone(), Approvals::Interactive, move |b| {
        b.get::<ModelsCell>().expect("the cell is in the slots").set(utility_models);
    });
    front.ops.send(Op::UserPrompt { text: "do the thing".into(), images: vec![] }).await.unwrap();
    while !matches!(front.events.recv().await, Some(Event::TurnEnded { .. }) | None) {}
    front.ops.send(Op::Shutdown).await.unwrap();
    while !matches!(front.events.recv().await, Some(Event::SessionEnded) | None) {}
    handle.wait().await.unwrap();

    assert_eq!(agent.requests().len(), 1, "the agent's own script is untouched by the compiler");
    assert_eq!(utility.requests().len(), 0, "a turn summary asks no model");
    let project = teff_store::project::discover(&root).unwrap();
    let db = Db::open(&home.join("library").join(project.folder_name()).join("teff.db")).unwrap();
    let (status, summary): (String, String) = db
        .read(|c| Ok(c.query_row("SELECT status, summary FROM turn_summaries", [], |r| Ok((r.get(0)?, r.get(1)?)))?))
        .unwrap();
    assert_eq!((status.as_str(), summary.as_str()), ("INFO", "tools: none"));
}

const ROW: &str = r#"{"rows": [{"type": "fact", "content": "login lookups are cached", "why": null, "supersedes": null}]}"#;

fn triggers(every_turns: u32, session_end: bool) -> CompileConfig {
    CompileConfig { idle_minutes: 0, every_turns, session_end, before_compaction: false, at_checkpoint: false }
}

fn slow(delay: Duration) -> Arc<dyn Models> {
    let slow = Slow { inner: ScriptedProvider::new(vec![text_reply(ROW)]), delay };
    Arc::new(StaticModels::new(Arc::new(slow)))
}

#[tokio::test]
async fn a_session_end_leaves_another_sessions_task_running_and_returns_at_once() {
    let r = rig();
    session(&r.db, "s2", None, "orchestrator");
    decision(&r.db, "d1", "s2", 1, "cache login lookups", &[], 1);
    let c = r
        .compiler(slow(Duration::from_millis(1500)), None)
        .with_triggers(triggers(1, false))
        .with_root(r._tmp.path().to_path_buf())
        .with_budget(Duration::from_secs(10));
    c.run(&HookEvent::TurnEnd { session: SessionId("s2".into()), turn: 1 }).await;
    let started = Instant::now();
    c.run(&HookEvent::SessionEnd { session: r.sid.clone() }).await;
    assert!(started.elapsed() < Duration::from_millis(1200), "the session end waited {:?}", started.elapsed());
    c.idle().await;
    assert_eq!(count(&r.db, "SELECT count(*) FROM memories"), 1, "the other session's task was not aborted");
}

#[tokio::test]
async fn a_session_end_never_waits_longer_than_its_total_budget() {
    let r = rig();
    turn(&r.db, "s1", 1, "p", "a");
    decision(&r.db, "d1", "s1", 1, "p", &[], 1);
    let c = r
        .compiler(slow(Duration::from_secs(8)), None)
        .with_root(r._tmp.path().to_path_buf())
        .with_budget(Duration::from_millis(400));
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(4), c.run(&HookEvent::SessionEnd { session: r.sid.clone() }))
        .await
        .expect("the session end is bounded by its budget");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
    assert_eq!(MemoryStore::new(r.db.clone()).last_run().unwrap().through_decision, None);
}

#[tokio::test]
async fn a_session_that_never_started_compiles_against_the_project_root() {
    let r = rig();
    let root = r._tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    session(&r.db, "s2", None, "orchestrator");
    let other = SessionId("s2".into());
    decision(&r.db, "d1", "s2", 1, "cache login lookups", &[], 1);
    let (script, models) = models(&[ROW]);
    let c = r.compiler(Arc::new(models), None).with_triggers(triggers(1, false)).with_root(root.clone());
    // the main session started with the project root; the other one never fires SessionStart
    c.run(&HookEvent::SessionStart { session: r.sid.clone(), project: "proj".into(), root: root.display().to_string(), resumed: false }).await;
    c.run(&HookEvent::TurnEnd { session: other.clone(), turn: 1 }).await;
    c.idle().await;
    assert_eq!(script.requests().len(), 1, "one scribe run for the span");
    assert_eq!(count(&r.db, "SELECT count(*) FROM memories"), 1);
}

#[tokio::test]
async fn an_installed_root_serves_a_session_with_no_session_start_at_all() {
    let r = rig();
    let root = r._tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    decision(&r.db, "d1", "s1", 1, "cache login lookups", &[], 1);
    let (_script, models) = models(&[ROW]);
    let c = r.compiler(Arc::new(models), None).with_triggers(triggers(1, false)).with_root(root);
    c.run(&HookEvent::TurnEnd { session: r.sid.clone(), turn: 1 }).await;
    c.idle().await;
    assert_eq!(count(&r.db, "SELECT count(*) FROM memories"), 1);
}

#[tokio::test]
async fn without_an_installed_root_a_session_never_compiles_against_another_sessions_root() {
    let r = rig();
    let root = r._tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    session(&r.db, "s2", None, "orchestrator");
    let other = SessionId("s2".into());
    decision(&r.db, "d1", "s2", 1, "cache login lookups", &[], 1);
    let (script, models) = models(&[ROW]);
    let c = r.compiler(Arc::new(models), None).with_triggers(triggers(1, false));
    // another session started with the project root; this one never did and the compiler has no installed root
    c.run(&HookEvent::SessionStart { session: r.sid.clone(), project: "proj".into(), root: root.display().to_string(), resumed: false }).await;
    c.run(&HookEvent::TurnEnd { session: other.clone(), turn: 1 }).await;
    c.idle().await;
    assert_eq!(script.requests().len(), 0, "no root for this session: the run is deferred");
    assert_eq!(count(&r.db, "SELECT count(*) FROM memories"), 0);
    assert_eq!(count(&r.db, "SELECT count(*) FROM compile_runs"), 0, "no run row, no mark advance");
}
