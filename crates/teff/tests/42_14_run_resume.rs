//! `teff run --resume`: the latest unfinished kernel run made runnable, and the exit code of a run.

mod common;

use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::kernel::driver::{StageCx, Stages, drive};
use teff_core::kernel::milestone::work;
use teff_core::kernel::resume::{RESUME_PROMPT, exit_code, latest, prepare};
use teff_core::kernel::types::{
    CheckOutcome, CheckpointRecord, KernelState, Milestone, Outcome, PauseReason, Size, Stage, VerifyOutcome, WorkDone,
};
use teff_core::protocol::{Event, FrontEnd, Op};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with, test_home, text_reply};
use teff_provider::StreamEvent;
use teff_store::Db;

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

// ---------------------------------------------------------------------------------------
// The binary: the flag, its usage errors and its two early exits.

fn teff(args: &[&str], home: &Path, project: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    cmd.args(args)
        .env("TEFF_HOME", home)
        .env("HOME", home.join("user"))
        .env("USERPROFILE", home.join("user"))
        .env_remove("NO_COLOR")
        .current_dir(project)
        .stdin(Stdio::null())
        .output()
        .expect("run teff")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Everything the binary printed.
fn printed(out: &Output) -> String {
    format!("{}\n{}", text(&out.stdout), text(&out.stderr))
}

/// A global directory (`kernel_on` writes the flag into its `workflow.json`) and an empty project.
fn fresh(kernel_on: bool) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let (home, project) = (dir.path().join("home"), dir.path().join("project"));
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    if kernel_on {
        std::fs::write(home.join("workflow.json"), r#"{"kernel":{"enabled":true}}"#).unwrap();
    }
    (dir, home, project)
}

#[test]
fn help_lists_resume_flag() {
    let (_dir, home, project) = fresh(false);
    let out = teff(&["run", "--help"], &home, &project);
    assert!(out.status.success(), "{}", printed(&out));
    assert!(text(&out.stdout).contains("--resume"), "{}", text(&out.stdout));
}

#[test]
fn resume_with_prompt_is_usage_error() {
    let (_dir, home, project) = fresh(true);
    let out = teff(&["run", "--resume", "x"], &home, &project);
    assert_eq!(out.status.code(), Some(2), "{}", printed(&out));
    assert!(printed(&out).contains("takes no prompt"), "{}", printed(&out));
}

#[test]
fn run_without_prompt_still_names_prompt() {
    let (_dir, home, project) = fresh(true);
    let out = teff(&["run"], &home, &project);
    assert!(!out.status.success(), "{}", printed(&out));
    assert!(text(&out.stderr).contains("<PROMPT>"), "{}", text(&out.stderr));
}

#[test]
fn resume_with_nothing_saved_exits_2() {
    let (_dir, home, project) = fresh(true);
    let out = teff(&["run", "--resume"], &home, &project);
    assert_eq!(out.status.code(), Some(2), "{}", printed(&out));
    assert!(printed(&out).contains("nothing to resume"), "{}", printed(&out));
    assert!(!printed(&out).contains("kernel is off"), "the flag is on: {}", printed(&out));
}

#[test]
fn resume_with_kernel_off_exits_2() {
    let (_dir, home, project) = fresh(false);
    let out = teff(&["run", "--resume"], &home, &project);
    assert_eq!(out.status.code(), Some(2), "{}", printed(&out));
    assert!(printed(&out).contains("kernel is off"), "{}", printed(&out));
    assert!(printed(&out).contains("nothing to resume"), "{}", printed(&out));
}

// ---------------------------------------------------------------------------------------
// The library: the exit code, `prepare` and `latest`.

#[test]
fn exit_code_mapping() {
    assert_eq!(exit_code(None, false, false), 0);
    assert_eq!(exit_code(Some("x"), false, false), 3);
    assert_eq!(exit_code(Some("x"), true, false), 1);
    assert_eq!(exit_code(None, true, false), 1);
}

fn settings(limit: f64) -> Settings {
    let mut workflow = Workflow::default();
    workflow.kernel.enabled = true;
    workflow.budget.session_usd = limit;
    Settings { config: Config::default(), workflow, instructions: Instructions::default(), trust: TrustState::NotNeeded, warnings: Vec::new() }
}

/// A database with the sessions `s1` and `s2`.
fn fixture() -> (tempfile::TempDir, Arc<Db>) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    db.write(|tx| {
        for id in ["s1", "s2"] {
            tx.execute(
                "INSERT INTO sessions (id,parent_id,role,mode,output_style,created_at,updated_at) VALUES (?1,NULL,'orchestrator','manual','efficient',0,0)",
                [id],
            )?;
        }
        Ok(())
    })
    .unwrap();
    (dir, db)
}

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

fn ledger_kinds(db: &Db) -> Vec<String> {
    db.flush().unwrap();
    db.read(|c| {
        Ok(c.prepare("SELECT kind FROM budget_ledger ORDER BY rowid")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

#[test]
fn prepare_budget_pause_adds_extend_row() {
    let (_dir, db) = fixture();
    ledger(&db, "limit", 1.0, 1);
    ledger(&db, "pause", 1.0, 2);
    let mut state = KernelState::new("s1", Size::Medium);
    state.pause(PauseReason::Budget);
    let state = state.save(&db).unwrap();
    let prepared = prepare(&db, &settings(1.0), state).unwrap();
    assert_eq!(prepared.paused, None);
    assert_eq!(ledger_kinds(&db), ["limit", "pause", "extend", "resume"]);
    assert_eq!(KernelState::load(&db, "s1").unwrap().expect("saved").paused, None, "the resume is saved");
}

#[test]
fn prepare_check_pause_resets_round() {
    let (_dir, db) = fixture();
    let mut state = KernelState::new("s1", Size::Large);
    state.stage = Stage::Check;
    state.check_round = 3;
    state.verify_round = 2;
    state.pause(PauseReason::CheckFailed);
    let state = state.save(&db).unwrap();
    let prepared = prepare(&db, &settings(0.0), state).unwrap();
    assert_eq!((prepared.check_round, prepared.paused), (0, None));
    assert_eq!(prepared.verify_round, 2, "only the counter that caused the pause is reset");
    assert_eq!(prepared.stage, Stage::Check, "the position is the saved one");
    let loaded = KernelState::load(&db, "s1").unwrap().expect("saved");
    assert_eq!((loaded.check_round, loaded.paused), (0, None));
    assert!(ledger_kinds(&db).is_empty(), "a check pause touches no budget row");
}

#[test]
fn prepare_unpaused_state_is_unchanged() {
    let (_dir, db) = fixture();
    let mut state = KernelState::new("s1", Size::Large);
    state.stage = Stage::Work;
    state.milestone = 1;
    state.milestones = 3;
    state.check_round = 1;
    let state = state.save(&db).unwrap();
    let prepared = prepare(&db, &settings(1.0), state.clone()).unwrap();
    assert_eq!(prepared, state, "a crashed run is returned as it was");
    assert_eq!(KernelState::load(&db, "s1").unwrap().expect("row"), state);
    assert!(ledger_kinds(&db).is_empty());
}

#[test]
fn latest_picks_newest_unfinished() {
    let (_dir, db) = fixture();
    assert_eq!(latest(&db), Ok(None), "no row, nothing to resume");
    let mut older = KernelState::new("s1", Size::Medium);
    older.stage = Stage::Check;
    older.save(&db).unwrap();
    let mut newer = KernelState::new("s2", Size::Medium);
    newer.stage = Stage::Done;
    newer.save(&db).unwrap();
    // Order by `updated_at` directly, so no clock tick decides it.
    db.write(|tx| {
        tx.execute("UPDATE kernel_state SET updated_at = 100 WHERE session_id = 's1'", [])?;
        tx.execute("UPDATE kernel_state SET updated_at = 200 WHERE session_id = 's2'", [])?;
        Ok(())
    })
    .unwrap();
    let found = latest(&db).unwrap().expect("the unfinished row");
    assert_eq!((found.session.as_str(), found.stage), ("s1", Stage::Check), "the newer row is Done and is skipped");
}

// ---------------------------------------------------------------------------------------
// A scripted run that pauses on budget, is prepared and finishes.

/// The five stages as fakes, except that `work` runs the real writer on the scripted model.
struct Fake {
    log: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn note(&self, line: String) {
        self.log.lock().unwrap().push(line);
    }
}

fn milestone(id: &str) -> Milestone {
    Milestone { id: id.into(), title: format!("title {id}"), goal: "goal".into(), write_set: vec![format!("{id}.txt")], commands: Vec::new(), done: false }
}

impl Stages for Fake {
    fn plan<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _prompt: &'a str) -> BoxFuture<'a, Result<Vec<Milestone>, String>> {
        Box::pin(async move {
            self.note("plan".into());
            Ok(vec![milestone("M0"), milestone("M1")])
        })
    }

    fn work<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        milestone: &'a Milestone,
        feedback: Option<&'a str>,
    ) -> BoxFuture<'a, Result<WorkDone, String>> {
        Box::pin(async move {
            self.note(format!("work {}", milestone.id));
            work(&mut *cx.t, &mut *cx.st, milestone, feedback).await
        })
    }

    fn check<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, CheckOutcome> {
        Box::pin(async move {
            self.note(format!("check {}", milestone.id));
            CheckOutcome::Passed
        })
    }

    fn verify<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, VerifyOutcome> {
        Box::pin(async move {
            self.note(format!("verify {}", milestone.id));
            VerifyOutcome::Approved { minor: Vec::new() }
        })
    }

    fn checkpoint<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        milestone: &'a Milestone,
        _verify: &'a VerifyOutcome,
    ) -> BoxFuture<'a, Result<CheckpointRecord, String>> {
        Box::pin(async move {
            self.note(format!("checkpoint {}", milestone.id));
            Ok(CheckpointRecord { milestone: cx.st.milestone, commit: None, evidence_ids: Vec::new(), minor: Vec::new(), rejected: Vec::new(), note: String::new() })
        })
    }
}

struct First {
    outcome: Outcome,
    saved: Option<KernelState>,
}

struct Second {
    found: Option<KernelState>,
    prepared: KernelState,
    kinds_after_prepare: Vec<String>,
    outcome: Outcome,
    last: Option<KernelState>,
    /// Where the second turn's lines begin in the log.
    log_from: usize,
}

/// Turn one drives a new large run; turn two resumes whatever `latest` finds.
struct TwoTurns {
    stages: Fake,
    turns: Mutex<u32>,
    first: Arc<Mutex<Option<First>>>,
    second: Arc<Mutex<Option<Second>>>,
}

impl Pipeline for TwoTurns {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let number = {
                let mut turns = self.turns.lock().unwrap();
                *turns += 1;
                *turns
            };
            let session = t.session().0.clone();
            if number == 1 {
                let start = KernelState::new(&session, Size::Large);
                let outcome = drive(&self.stages, t, &prompt, Some(start)).await;
                t.db().flush().unwrap();
                let saved = KernelState::load(t.db(), &session).unwrap();
                *self.first.lock().unwrap() = Some(First { outcome, saved });
            } else {
                let log_from = self.stages.log.lock().unwrap().len();
                let found = latest(t.db()).unwrap();
                let prepared = prepare(t.db(), t.settings(), found.clone().expect("a state to resume")).unwrap();
                let kinds_after_prepare = ledger_kinds(t.db());
                let outcome = drive(&self.stages, t, RESUME_PROMPT, Some(prepared.clone())).await;
                t.db().flush().unwrap();
                let last = KernelState::load(t.db(), &session).unwrap();
                *self.second.lock().unwrap() = Some(Second { found, prepared, kinds_after_prepare, outcome, last, log_from });
            }
            Ok(())
        })
    }
}

fn costly(mut reply: Vec<StreamEvent>, usd: f64) -> Vec<StreamEvent> {
    for event in &mut reply {
        if let StreamEvent::Usage(usage) = event {
            usage.cost_usd = Some(usd);
        }
    }
    reply
}

async fn next_event(front: &mut FrontEnd) -> Event {
    tokio::time::timeout(std::time::Duration::from_secs(if cfg!(windows) { 120 } else { 30 }), front.events.recv())
        .await
        .expect("timed out waiting for an event")
        .expect("the event channel closed")
}

/// Events up to and including `TurnEnded`.
async fn turn(front: &mut FrontEnd, prompt: &str) -> Vec<Event> {
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: prompt.into() }).await.unwrap();
    let mut out = Vec::new();
    loop {
        let event = next_event(front).await;
        let done = matches!(event, Event::TurnEnded { .. });
        out.push(event);
        if done {
            return out;
        }
    }
}

async fn finish(mut front: FrontEnd, handle: SessionHandle) {
    front.ops.send(Op::Shutdown).await.unwrap();
    while !matches!(next_event(&mut front).await, Event::SessionEnded) {}
    handle.wait().await.unwrap();
}

fn errors(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Error { message } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn scripted_pause_then_resume_finishes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let home = test_home(&root);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[judge]\nmode = 'off'\n[plan]\nenforce = false\n").unwrap();
    std::fs::write(home.join("workflow.json"), r#"{"kernel":{"enabled":true},"budget":{"session_usd":1.0}}"#).unwrap();

    // The writer of M0 is cheap; the writer of M1 spends past the limit; two more replies are spare.
    let script = ScriptedProvider::new(vec![text_reply("m0 done"), costly(text_reply("m1 done"), 1.5), text_reply("spare"), text_reply("spare")]);
    let log = Arc::new(Mutex::new(Vec::new()));
    let (first, second) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(None)));
    let pipeline = Arc::new(TwoTurns { stages: Fake { log: log.clone() }, turns: Mutex::new(0), first: first.clone(), second: second.clone() });
    let (mut front, handle) = engine_with(&root, script, Approvals::DenyAll, move |b| {
        b.pipeline(pipeline);
    });
    assert!(matches!(next_event(&mut front).await, Event::SessionStarted { .. }));
    let first_events = turn(&mut front, "build it").await;
    let second_events = turn(&mut front, RESUME_PROMPT).await;
    finish(front, handle).await;

    let first = first.lock().unwrap().take().expect("turn one ran");
    assert_eq!(first.outcome, Outcome::Paused(PauseReason::Budget), "{:?}", log.lock().unwrap());
    let saved = first.saved.expect("the state is saved at the pause");
    assert_eq!((saved.paused, saved.milestone), (Some(PauseReason::Budget), 1), "paused in the second milestone");

    let second = second.lock().unwrap().take().expect("turn two ran");
    let found = second.found.expect("latest finds the paused run");
    assert_eq!((found.paused, found.milestone), (Some(PauseReason::Budget), 1));
    assert_eq!(second.prepared.paused, None);
    assert!(second.kinds_after_prepare.iter().any(|k| k == "extend") && second.kinds_after_prepare.iter().any(|k| k == "resume"), "{:?}", second.kinds_after_prepare);
    assert_eq!(second.outcome, Outcome::Finished, "{:?}", log.lock().unwrap());
    let lines = log.lock().unwrap().clone();
    let resumed = &lines[second.log_from..];
    assert!(!resumed.is_empty(), "the second turn ran stages");
    assert!(!resumed.iter().any(|line| line == "plan" || line.ends_with("M0")), "the run continued at the saved milestone: {resumed:?}");
    let last = second.last.expect("the state row");
    assert_eq!((last.stage, last.paused), (Stage::Done, None));
    assert!(last.milestone >= 1, "{last:?}");
    assert!(errors(&first_events).is_empty(), "a budget pause is not an error: {first_events:?}");
    assert!(errors(&second_events).is_empty(), "{second_events:?}");
}
