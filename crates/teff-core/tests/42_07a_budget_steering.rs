//! Budget steering: a short line at 70 and 85 percent of the run budget, a pause at 100 that resumes.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use loop_common::{Env, finish, run_turn, started};
use serde_json::json;
use teff_core::agent::AgentOutcome;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::engine::{CallGuard, EngineError, Pipeline, Turn, TurnIo};
use teff_core::kernel::steer::{Band, STEER_HARD, STEER_SOFT, band, line, pause_requested, steer_line};
use teff_core::kernel::types::{KernelState, PauseReason, Size};
use teff_core::lifecycle::budget::{self, BudgetGuard};
use teff_core::models::{Models, Picked};
use teff_core::protocol::{Event, Role, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_provider::{Role as MsgRole, StopReason, StreamEvent};
use teff_store::Db;

const SOFT_LINE: &str = "budget: 70% used; finish the current milestone and avoid new exploration";
const HARD_LINE: &str = "budget: 85% used; stop exploring, make the smallest change that passes the check, then end";

// ---------------------------------------------------------------------------------------
// Bands and lines: pure functions.

#[test]
fn band_edges() {
    assert_eq!((STEER_SOFT, STEER_HARD), (0.70, 0.85));
    assert_eq!(band(0.69, 1.0), Band::None);
    assert_eq!(band(0.70, 1.0), Band::Soft);
    assert_eq!(band(0.849, 1.0), Band::Soft);
    assert_eq!(band(0.85, 1.0), Band::Hard);
    assert_eq!(band(0.999, 1.0), Band::Hard);
    assert_eq!(band(1.0, 1.0), Band::Over);
    assert_eq!(band(2.5, 1.0), Band::Over);
}

#[test]
fn zero_limit_has_no_band() {
    for spent in [0.0, 0.5, 5.0] {
        assert_eq!(band(spent, 0.0), Band::None, "spent {spent}");
    }
    assert_eq!(band(1.0, -1.0), Band::None);
}

#[test]
fn lines_differ_by_band() {
    let soft = line(Band::Soft).expect("a soft line");
    let hard = line(Band::Hard).expect("a hard line");
    assert_ne!(soft, hard);
    assert_eq!((soft.as_str(), hard.as_str()), (SOFT_LINE, HARD_LINE));
    assert_eq!(line(Band::None), None);
    assert_eq!(line(Band::Over), None);
}

// ---------------------------------------------------------------------------------------
// A job run from inside a turn, so a `Shared` exists; its result comes back to the test.

type Job<P, R> = for<'a, 'b> fn(&'a mut Turn<'b>, &'a P) -> BoxFuture<'a, R>;

struct Run<P, R> {
    job: Job<P, R>,
    param: P,
    out: Arc<Mutex<Option<R>>>,
}

impl<P: Send + Sync + 'static, R: Send + 'static> Pipeline for Run<P, R> {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let result = (self.job)(t, &self.param).await;
            *self.out.lock().unwrap() = Some(result);
            Ok(())
        })
    }
}

/// Opens a session with the kernel flag and run budget given, runs `job` in one turn, and returns its result.
async fn in_turn<P: Send + Sync + 'static, R: Send + 'static>(
    kernel: bool,
    limit: f64,
    script: ScriptedProvider,
    job: Job<P, R>,
    param: P,
) -> (R, Vec<Event>) {
    let env = Env::new();
    kit::configure(&env.home(), "auto", "", Some(json!({"kernel": {"enabled": kernel}, "budget": {"session_usd": limit}})));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Run { job, param, out: out.clone() });
    let o = kit::open(&env.home(), &env.root, kit::Fleet::single(script), kit::direct_ask(), Approvals::DenyAll, move |b| {
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let result = out.lock().unwrap().take();
    (result.expect("the job ran"), events)
}

struct Spends(Vec<f64>);

/// Adds each spend to the session's ledger and keeps the steer line after each.
fn lines_after<'a, 'b>(t: &'a mut Turn<'b>, spends: &'a Spends) -> BoxFuture<'a, Vec<Option<String>>> {
    Box::pin(async move {
        let session = t.session().0.clone();
        let mut lines = Vec::new();
        for cost in &spends.0 {
            let (session, cost) = (session.clone(), *cost);
            t.db()
                .write(move |tx| {
                    tx.execute(
                        "INSERT INTO usage_log (id,session_id,turn,provider,model_requested,cost_usd,created_at) VALUES (lower(hex(randomblob(16))),?1,1,'test','test',?2,1)",
                        (session, cost),
                    )?;
                    Ok(())
                })
                .unwrap();
            lines.push(steer_line(t.shared(), t.session()));
        }
        lines
    })
}

#[tokio::test]
async fn steer_line_is_none_when_kernel_disabled() {
    let (off, _) = in_turn(false, 5.0, ScriptedProvider::new(vec![]), lines_after, Spends(vec![4.5])).await;
    assert_eq!(off, [None], "90 percent spent, flag off");
    let (on, _) = in_turn(true, 5.0, ScriptedProvider::new(vec![]), lines_after, Spends(vec![4.5])).await;
    assert_eq!(on, [line(Band::Hard)], "the same spend with the flag on has a line");
}

#[tokio::test]
async fn steer_line_follows_family_spend() {
    let (lines, _) = in_turn(true, 5.0, ScriptedProvider::new(vec![]), lines_after, Spends(vec![3.6, 0.8])).await;
    assert_eq!(lines, [line(Band::Soft), line(Band::Hard)], "72 percent, then 88 percent of 5.00");
    assert_ne!(lines[0], lines[1]);
}

// ---------------------------------------------------------------------------------------
// The guard and the pause, on a database of their own.

fn settings(kernel: bool, limit: f64) -> Settings {
    let mut workflow = Workflow::default();
    workflow.kernel.enabled = kernel;
    workflow.budget.session_usd = limit;
    Settings {
        config: Config::default(),
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

fn session() -> SessionId {
    SessionId("s1".into())
}

/// A database with session `s1` and `spend` dollars of priced usage.
fn fixture(spend: f64) -> (tempfile::TempDir, Arc<Db>) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    db.write(move |tx| {
        tx.execute("INSERT INTO sessions (id,parent_id,role,mode,output_style,created_at,updated_at) VALUES ('s1',NULL,'orchestrator','manual','efficient',0,0)", [])?;
        tx.execute(
            "INSERT INTO usage_log (id,session_id,turn,provider,model_requested,cost_usd,created_at) VALUES (lower(hex(randomblob(16))),'s1',1,'test','test',?1,1)",
            [spend],
        )?;
        Ok(())
    })
    .unwrap();
    (dir, db)
}

/// One ledger row with an early time, so rows the code under test writes sort after it.
fn ledger(db: &Db, kind: &'static str, amount: f64, at: i64) {
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO budget_ledger (id,session_id,kind,amount_usd,spent_usd,created_at) VALUES (lower(hex(randomblob(16))),'s1',?1,?2,0,?3)",
            (kind, amount, at),
        )?;
        Ok(())
    })
    .unwrap();
}

fn ledger_rows(db: &Db) -> Vec<(String, f64)> {
    db.flush().unwrap();
    db.read(|c| {
        Ok(c.prepare("SELECT kind, amount_usd FROM budget_ledger ORDER BY rowid")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

fn kinds(db: &Db) -> Vec<String> {
    ledger_rows(db).into_iter().map(|(kind, _)| kind).collect()
}

fn picked() -> Picked {
    StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))).pick(Role::Orchestrator).unwrap()
}

fn io(approvals: Approvals) -> (TurnIo, tokio::sync::mpsc::Receiver<Event>, tokio::sync::watch::Sender<bool>) {
    let (events, rx) = tokio::sync::mpsc::channel(128);
    let (cancel, watch) = tokio::sync::watch::channel(false);
    (TurnIo::detached(1, events, watch, approvals), rx, cancel)
}

const REACHED: &str = "budget $1.00 reached ($1.00 spent)";

#[tokio::test]
async fn guard_pauses_without_asking_in_kernel_mode() {
    let (_dir, db) = fixture(1.0);
    let guard = BudgetGuard::new(db.clone(), 1.0);
    let (io, mut events, _cancel) = io(Approvals::DenyAll);
    let (settings, picked) = (settings(true, 1.0), picked());
    let first = guard.before_model_call(&session(), &picked, &settings, &io).await;
    assert_eq!(first, Ok(()), "a pause is a state, not a question");
    assert_eq!(kinds(&db), ["limit", "pause"]);
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        seen.push(event);
    }
    assert!(seen.iter().any(|e| matches!(e, Event::Paused { reason, until: None } if reason == REACHED)), "{seen:?}");
    assert!(!seen.iter().any(|e| matches!(e, Event::ApprovalRequested { .. })), "{seen:?}");
    let second = guard.before_model_call(&session(), &picked, &settings, &io).await;
    assert_eq!(second, Ok(()));
    assert_eq!(kinds(&db), ["limit", "pause"], "the latest row is a pause, so no second one");
}

#[tokio::test]
async fn guard_unchanged_when_disabled() {
    let (_dir, db) = fixture(1.0);
    let guard = BudgetGuard::new(db.clone(), 1.0);
    let (io, mut events, cancel) = io(Approvals::Interactive);
    let (settings, picked, sid) = (settings(false, 1.0), picked(), session());
    let driver = async {
        let mut paused = false;
        while let Some(event) = events.recv().await {
            match event {
                Event::Paused { reason, until: None } => paused = reason == REACHED,
                Event::ApprovalRequested { action, reason, .. } => {
                    cancel.send(true).unwrap();
                    return Some((paused, action, reason));
                }
                _ => {}
            }
        }
        None
    };
    let (result, asked) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(guard.before_model_call(&sid, &picked, &settings, &io), driver)
    })
    .await
    .expect("the guard asks and the ask is answered");
    assert_eq!(result, Err("budget reached; next: ask the user to continue with /budget or end the session".to_string()));
    assert_eq!(asked, Some((true, "continue for another $1.00".to_string(), "budget reached".to_string())));
    assert_eq!(kinds(&db), ["limit", "pause"]);
}

#[test]
fn pause_requested_after_pause_row() {
    let (_dir, db) = fixture(0.2);
    let on = settings(true, 1.0);
    assert_eq!(pause_requested(&db, &on, &session()), None, "no row, spend below the limit");
    ledger(&db, "limit", 1.0, 1);
    ledger(&db, "pause", 1.0, 2);
    assert_eq!(pause_requested(&db, &on, &session()), Some(PauseReason::Budget));
    assert_eq!(pause_requested(&db, &settings(false, 1.0), &session()), None, "the flag is off");
    budget::extend_and_resume(&db, &session(), 1.0).unwrap();
    assert_eq!(pause_requested(&db, &on, &session()), None);
}

#[test]
fn pause_requested_reads_saved_state_pause() {
    let (_dir, db) = fixture(0.2);
    let on = settings(true, 1.0);
    ledger(&db, "limit", 1.0, 1);
    ledger(&db, "pause", 1.0, 2);
    let mut state = KernelState::new("s1", Size::Medium);
    state.pause(PauseReason::ContextTooLong);
    state.save(&db).unwrap();
    assert_eq!(pause_requested(&db, &on, &session()), Some(PauseReason::ContextTooLong), "the saved state comes before the ledger");
}

#[test]
fn extend_and_resume_adds_two_rows() {
    let (_dir, db) = fixture(1.0);
    ledger(&db, "limit", 1.0, 1);
    ledger(&db, "pause", 1.0, 2);
    budget::extend_and_resume(&db, &session(), 0.5).unwrap();
    assert_eq!(
        ledger_rows(&db),
        [("limit".to_string(), 1.0), ("pause".to_string(), 1.0), ("extend".to_string(), 1.5), ("resume".to_string(), 1.5)]
    );
    let state = budget::state(&db, &session(), &settings(true, 1.0)).unwrap();
    assert_eq!((state.limit_usd, state.paused), (Some(1.5), false));
}

// ---------------------------------------------------------------------------------------
// The loop: a reply that crosses the limit still has its call run, then the run ends paused.

struct Ran {
    outcome: Result<AgentOutcome, String>,
    last_role: Option<MsgRole>,
}

fn run_agent<'a, 'b>(t: &'a mut Turn<'b>, _param: &'a ()) -> BoxFuture<'a, Ran> {
    Box::pin(async move {
        let (agent, io) = t.split();
        let outcome = agent.run("go".into(), io).await.map_err(|e| e.to_string());
        let last_role = t.agent().context().history().last().map(|m| m.role);
        Ran { outcome, last_role }
    })
}

#[tokio::test]
async fn run_ends_at_next_boundary_with_paused_stop() {
    let mut crossing = tool_reply("", &[("c1", "echo", json!({"text": "hi"}))]);
    for event in &mut crossing {
        if let StreamEvent::Usage(usage) = event {
            usage.cost_usd = Some(1.5);
        }
    }
    let script = ScriptedProvider::new(vec![crossing, text_reply("never asked")]);
    let (ran, events) = in_turn(true, 1.0, script.clone(), run_agent, ()).await;
    let outcome = ran.outcome.expect("the run returns an outcome");
    assert_eq!(outcome.stop, StopReason::Other("paused: budget".into()), "{outcome:?}");
    assert_eq!((outcome.model_calls, outcome.tool_calls), (1, 1), "the call of the crossing reply ran");
    assert_eq!(ran.last_role, Some(MsgRole::Tool), "the run ends after that call's result");
    assert_eq!(script.requests().len(), 1, "no second model call");
    assert_eq!(script.remaining(), 1);
    assert!(kit::errors(&events).is_empty(), "the guard did not stop the run with an error: {events:?}");
}
