//! The turn compiler: the JSON path, one retry, the mechanical fallback, no model, tags from path
//! rules only, and never delaying the next turn.

use crate::memory_support as support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use support::*;
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::hooks::{Hook, HookEvent};
use teff_core::memory::{ModelsCell, TurnCompiler};
use teff_core::models::Models;
use teff_core::protocol::{Event, Op, SessionId};
use teff_core::session::Approvals;
use teff_core::sot::{SotState, Vocabulary};
use teff_core::testing::engine_with;
use teff_provider::{ChatRequest, EventStream, Part, Provider, ProviderError};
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

fn text_of(req: &ChatRequest) -> String {
    req.messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| if let Part::Text(t) = p { Some(t.as_str()) } else { None })
        .collect::<Vec<_>>()
        .join("\n")
}

fn sot() -> Arc<SotState> {
    Arc::new(SotState::new(std::path::PathBuf::from("."), Vocabulary::parse(SOT).unwrap(), None, None))
}

#[tokio::test]
async fn a_valid_answer_is_stored_with_tags_from_the_path_rules_only() {
    let r = rig();
    turn(&r.db, "s1", 1, "make login faster", "I cached the session lookup.");
    r.tool(1, "edit", &["src/auth/login.rs"], None);
    r.tool(1, "shell", &["old/x.rs"], Some("exit 1: boom"));
    let (script, models) = models(&[r#"{"status": "PARTIAL", "summary": "cached the lookup; tests fail", "sot_tags": ["INVENTED"]}"#]);
    let c = r.compiler(Arc::new(models), Some(sot()));
    c.run_pending(&r.sid).await;

    let s = r.summary(1).expect("a summary");
    assert_eq!((s.status.as_str(), s.summary.as_str()), ("PARTIAL", "cached the lookup; tests fail"));
    // `old/**` is inactive, `INVENTED` is the model's: only the active path rule counts.
    assert_eq!(s.sot_tags, ["AUTH"]);
    let reqs = script.requests();
    assert_eq!(reqs.len(), 1);
    let prompt = text_of(&reqs[0]);
    for part in ["make login faster", "I cached the session lookup.", "edit paths=src/auth/login.rs", "shell paths=old/x.rs exit=1 error=exit 1: boom"] {
        assert!(prompt.contains(part), "{part} in {prompt}");
    }
    let Part::Text(system) = &reqs[0].system[0] else { panic!() };
    assert!(system.contains("INFO|SUCCESS|FAILURE|PARTIAL") && system.contains("200"));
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
    let store = teff_core::memory::MemoryStore::new(r.db.clone());
    let hits: Vec<String> = store.search("sot:AUTH", 10).unwrap().into_iter().map(|h| h.id).collect();
    assert_eq!(hits, ["d1"]);
}

#[tokio::test]
async fn the_final_text_is_cut_to_1000_tokens_keeping_the_head() {
    let r = rig();
    let long = format!("HEAD-MARK {}TAIL-MARK", "filler words go here ".repeat(3000));
    turn(&r.db, "s1", 1, "go", &long);
    let (script, models) = models(&[r#"{"status": "INFO", "summary": "ok"}"#]);
    r.compiler(Arc::new(models), None).run_pending(&r.sid).await;
    let prompt = text_of(&script.requests()[0]);
    assert!(prompt.contains("HEAD-MARK") && !prompt.contains("TAIL-MARK"));
    assert!(teff_core::tokens::count(&prompt) < 1300);
}

#[tokio::test]
async fn invalid_json_a_long_summary_or_an_unknown_status_gets_one_retry_with_the_error() {
    for (bad, expect) in [
        ("not json at all".to_string(), "not valid JSON"),
        (format!(r#"{{"status": "INFO", "summary": "{}"}}"#, "s".repeat(201)), "201 characters"),
        (r#"{"status": "DONE", "summary": "fine"}"#.to_string(), "not one of"),
    ] {
        let r = rig();
        turn(&r.db, "s1", 1, "p", "a");
        let (script, models) = models(&[bad.as_str(), r#"{"status": "SUCCESS", "summary": "second try"}"#]);
        r.compiler(Arc::new(models), None).run_pending(&r.sid).await;
        let reqs = script.requests();
        assert_eq!(reqs.len(), 2, "{expect}");
        let retry = text_of(&reqs[1]);
        assert!(retry.contains("rejected") && retry.contains(expect), "{retry}");
        let s = r.summary(1).unwrap();
        assert_eq!((s.status.as_str(), s.summary.as_str()), ("SUCCESS", "second try"));
    }
}

#[tokio::test]
async fn a_second_failure_writes_the_mechanical_summary() {
    let r = rig();
    turn(&r.db, "s1", 1, "p", "a");
    r.tool(1, "read", &["a.rs"], None);
    r.tool(1, "shell", &[], Some("compile error:\nE0432"));
    r.tool(1, "read", &["b.rs"], None);
    let (script, models) = models(&["nope", "still nope"]);
    r.compiler(Arc::new(models), None).run_pending(&r.sid).await;
    assert_eq!(script.requests().len(), 2);
    let s = r.summary(1).unwrap();
    assert_eq!(s.status, "FAILURE");
    assert_eq!(s.summary, "tools: read 2, shell 1; error: compile error: E0432");
    assert_eq!(s.model, None);
}

#[tokio::test]
async fn no_utility_model_gives_mechanical_summaries_and_one_warning_per_session() {
    let r = rig();
    session(&r.db, "s2", None, "orchestrator");
    for t in 1..=2 {
        turn(&r.db, "s1", t, "p", "a");
        r.tool(t, "read", &["a.rs"], None);
    }
    turn(&r.db, "s2", 1, "p", "a");
    let c = r.compiler(Arc::new(NoModels), None);
    c.run_pending(&r.sid).await;
    c.run_pending(&SessionId("s2".into())).await;
    assert_eq!(r.summary(1).unwrap().summary, "tools: read 1");
    assert_eq!(r.summary(2).unwrap().status, "INFO");
    let warnings = |session: &str| -> Vec<String> {
        let sid = SessionId(session.into());
        r.facts
            .for_session(&sid)
            .unwrap()
            .into_iter()
            .filter(|f| f.fact.tool.as_deref() == Some("memory"))
            .map(|f| f.fact.detail.unwrap()["warning"].as_str().unwrap().to_string())
            .collect()
    };
    let (w1, w2) = (warnings("s1"), warnings("s2"));
    assert_eq!((w1.len(), w2.len()), (1, 1), "one per session");
    assert!(w1[0].contains("set the utility role"), "{}", w1[0]);
    assert_eq!(count(&r.db, "SELECT count(*) FROM errors"), 0);
}

#[tokio::test]
async fn a_turn_with_a_summary_is_not_compiled_again() {
    let r = rig();
    turn(&r.db, "s1", 1, "p", "a");
    let (script, models) = models(&[r#"{"status": "INFO", "summary": "once"}"#]);
    let c = r.compiler(Arc::new(models), None);
    c.run_pending(&r.sid).await;
    c.run_pending(&r.sid).await;
    assert_eq!(script.requests().len(), 1);
    assert_eq!(r.summary(1).unwrap().summary, "once");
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
async fn the_hook_returns_at_once_while_a_slow_model_is_still_working() {
    let r = rig();
    turn(&r.db, "s1", 1, "p", "a");
    let slow = Slow {
        inner: ScriptedProvider::new(vec![text_reply(r#"{"status": "SUCCESS", "summary": "slow but sure"}"#)]),
        delay: Duration::from_millis(600),
    };
    let c = r.compiler(Arc::new(StaticModels::new(Arc::new(slow))), None);
    let started = Instant::now();
    c.run(&HookEvent::TurnEnd { session: r.sid.clone(), turn: 1 }).await;
    assert!(started.elapsed() < Duration::from_millis(300), "the hook waited {:?}", started.elapsed());
    assert!(r.summary(1).is_none(), "the summary cannot be there yet");
    c.idle().await;
    assert_eq!(r.summary(1).unwrap().summary, "slow but sure");
}

#[tokio::test]
async fn pre_compact_compiles_every_turn_without_a_summary() {
    let r = rig();
    for t in 1..=3 {
        turn(&r.db, "s1", t, "p", "a");
    }
    let (script, models) = models(&[
        r#"{"status": "INFO", "summary": "one"}"#,
        r#"{"status": "INFO", "summary": "two"}"#,
        r#"{"status": "INFO", "summary": "three"}"#,
    ]);
    let c = r.compiler(Arc::new(models), None);
    c.run(&HookEvent::PreCompact { session: r.sid.clone(), context_used: 0.9 }).await;
    c.idle().await;
    assert_eq!(script.requests().len(), 3);
    assert_eq!((1..=3).map(|t| r.summary(t).unwrap().summary).collect::<Vec<_>>(), ["one", "two", "three"]);
}

#[tokio::test]
async fn the_wired_session_summarises_each_turn_in_the_background_and_waits_at_its_end() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    // the subject is turn summaries: keep the session-end compile (24/08) from adding a request
    let home = teff_core::testing::test_home(&root);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[memory.compile]
session_end = false
").unwrap();
    let agent = ScriptedProvider::new(vec![text_reply("did it")]);
    let (utility, utility_models) = models(&[r#"{"status": "SUCCESS", "summary": "did the thing"}"#]);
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
    assert_eq!(utility.requests().len(), 1);
    let project = teff_store::project::discover(&root).unwrap();
    let db = Db::open(&home.join("library").join(project.folder_name()).join("teff.db")).unwrap();
    let (status, summary): (String, String) = db
        .read(|c| Ok(c.query_row("SELECT status, summary FROM turn_summaries", [], |r| Ok((r.get(0)?, r.get(1)?)))?))
        .unwrap();
    assert_eq!((status.as_str(), summary.as_str()), ("SUCCESS", "did the thing"));
}

#[tokio::test]
async fn a_session_end_leaves_another_sessions_task_running_and_returns_within_the_budget() {
    let r = rig();
    session(&r.db, "s2", None, "orchestrator");
    turn(&r.db, "s2", 1, "p", "a");
    let slow = Slow {
        inner: ScriptedProvider::new(vec![text_reply(r#"{"status": "SUCCESS", "summary": "other session"}"#)]),
        delay: Duration::from_millis(1500),
    };
    let c = r
        .compiler(Arc::new(StaticModels::new(Arc::new(slow))), None)
        .with_budget(Duration::from_millis(400));
    let other = SessionId("s2".into());
    c.run(&HookEvent::TurnEnd { session: other.clone(), turn: 1 }).await;
    let started = Instant::now();
    c.run(&HookEvent::SessionEnd { session: r.sid.clone() }).await;
    assert!(started.elapsed() < Duration::from_millis(1200), "the session end waited {:?}", started.elapsed());
    tokio::time::timeout(Duration::from_secs(10), async {
        while r.facts.summary(&other, 1).unwrap().is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the other session's task was not aborted");
    assert_eq!(r.facts.summary(&other, 1).unwrap().unwrap().summary, "other session");
}

#[tokio::test]
async fn a_session_end_never_waits_longer_than_its_total_budget() {
    let r = rig();
    turn(&r.db, "s1", 1, "p", "a");
    let slow = Slow {
        inner: ScriptedProvider::new(vec![text_reply(r#"{"status": "SUCCESS", "summary": "too late"}"#)]),
        delay: Duration::from_secs(8),
    };
    let c = r
        .compiler(Arc::new(StaticModels::new(Arc::new(slow))), None)
        .with_budget(Duration::from_millis(400));
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(4), c.run(&HookEvent::SessionEnd { session: r.sid.clone() }))
        .await
        .expect("the session end is bounded by its budget");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
}

#[tokio::test]
async fn a_session_that_never_started_compiles_against_the_project_root() {
    let r = rig();
    let root = r._tmp.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/zzlogin_fixture.rs"), "fn a() {}\nfn login() {}\nfn b() {}\n").unwrap();
    session(&r.db, "s2", None, "orchestrator");
    let other = SessionId("s2".into());
    let mut fact = Fact::new(FactKind::Tool);
    fact.tool = Some("edit".into());
    fact.paths = vec!["src/zzlogin_fixture.rs".into()];
    r.facts.record(&other, 1, fact);
    summary(&r.db, "s2", 1, "SUCCESS", "edited the login lookup", &[], 1);
    let (script, models) = models(&[r#"[{"content":"login lookups are cached","type":"fact","cites":["src/zzlogin_fixture.rs:2"]}]"#]);
    let triggers = teff_core::config::CompileConfig { idle_minutes: 0, every_turns: 1, session_end: false, before_compaction: false, at_checkpoint: false };
    let c = r.compiler(Arc::new(models), None).with_triggers(triggers).with_root(root.clone());
    // the main session started with the project root; the other one never fires SessionStart
    c.run(&HookEvent::SessionStart { session: r.sid.clone(), project: "proj".into(), root: root.display().to_string(), resumed: false }).await;
    c.run(&HookEvent::TurnEnd { session: other.clone(), turn: 1 }).await;
    c.idle().await;
    assert_eq!(script.requests().len(), 1, "the compile ran");
    assert_eq!(count(&r.db, "SELECT count(*) FROM memories"), 1, "the path:line citation resolved against the project root");
}

#[tokio::test]
async fn an_installed_root_serves_a_session_with_no_session_start_at_all() {
    let r = rig();
    let root = r._tmp.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/zzlogin_fixture.rs"), "fn a() {}\nfn login() {}\n").unwrap();
    let mut fact = Fact::new(FactKind::Tool);
    fact.tool = Some("edit".into());
    fact.paths = vec!["src/zzlogin_fixture.rs".into()];
    r.facts.record(&r.sid, 1, fact);
    summary(&r.db, "s1", 1, "SUCCESS", "edited the login lookup", &[], 1);
    let (_script, models) = models(&[r#"[{"content":"login lookups are cached","type":"fact","cites":["src/zzlogin_fixture.rs:2"]}]"#]);
    let triggers = teff_core::config::CompileConfig { idle_minutes: 0, every_turns: 1, session_end: false, before_compaction: false, at_checkpoint: false };
    let c = r.compiler(Arc::new(models), None).with_triggers(triggers).with_root(root);
    c.run(&HookEvent::TurnEnd { session: r.sid.clone(), turn: 1 }).await;
    c.idle().await;
    assert_eq!(count(&r.db, "SELECT count(*) FROM memories"), 1);
}

#[tokio::test]
async fn without_an_installed_root_a_session_never_compiles_against_another_sessions_root() {
    let r = rig();
    let root = r._tmp.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/zzlogin_fixture.rs"), "fn a() {}
fn login() {}
fn b() {}
").unwrap();
    session(&r.db, "s2", None, "orchestrator");
    let other = SessionId("s2".into());
    let mut fact = Fact::new(FactKind::Tool);
    fact.tool = Some("edit".into());
    fact.paths = vec!["src/zzlogin_fixture.rs".into()];
    r.facts.record(&other, 1, fact);
    summary(&r.db, "s2", 1, "SUCCESS", "edited the login lookup", &[], 1);
    let (script, models) = models(&[r#"[{"content":"login lookups are cached","type":"fact","cites":["src/zzlogin_fixture.rs:2"]}]"#]);
    let triggers = teff_core::config::CompileConfig { idle_minutes: 0, every_turns: 1, session_end: false, before_compaction: false, at_checkpoint: false };
    let c = r.compiler(Arc::new(models), None).with_triggers(triggers);
    // another session started with the project root; this one never did and the compiler has no installed root
    c.run(&HookEvent::SessionStart { session: r.sid.clone(), project: "proj".into(), root: root.display().to_string(), resumed: false }).await;
    c.run(&HookEvent::TurnEnd { session: other.clone(), turn: 1 }).await;
    c.idle().await;
    assert_eq!(script.requests().len(), 0, "no root for this session: the compile is deferred");
    assert_eq!(count(&r.db, "SELECT count(*) FROM memories"), 0);
    assert_eq!(count(&r.db, "SELECT count(*) FROM compile_runs"), 0, "no run row, no mark advance");
}
