//! The writer lease records who holds it and since when; a resumed session clears the lease of a process that is gone.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use loop_common::{Env, FnHook, finish, run_turn, started};
use serde_json::json;
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::engine::{EngineBuilder, EngineError, Pipeline, Turn};
use teff_core::hooks::{HookEvent, HookKind, HookReply};
use teff_core::kernel::lease::{clear, clear_stale, pid_alive, record};
use teff_core::kernel::milestone::work;
use teff_core::kernel::types::{KernelState, Milestone, Size, WorkDone};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, Step, text_reply, tool_reply};
use teff_provider::ProviderError;
use teff_store::{Db, now_ms};

fn open() -> (tempfile::TempDir, Arc<Db>) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("p").join("teff.db")).unwrap());
    (dir, db)
}

fn settings(kernel: bool) -> Settings {
    let mut workflow = Workflow::default();
    workflow.kernel.enabled = kernel;
    Settings { config: Config::default(), workflow, instructions: Instructions::default(), trust: TrustState::NotNeeded, warnings: Vec::new() }
}

/// The `kernel_lease` rows of `session`: holder, pid and start time.
fn lease_rows(db: &Db, session: &str) -> Vec<(String, i64, i64)> {
    db.flush().unwrap();
    let session = session.to_string();
    db.read(move |c| {
        Ok(c.prepare("SELECT holder, pid, started_ms FROM kernel_lease WHERE session_id = ?1")?
            .query_map([&session], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?
            .collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

/// A row written directly, as an earlier run of the process `pid` would have left it.
fn insert_lease(db: &Db, session: &str, holder: &str, pid: u32) {
    let (session, holder) = (session.to_string(), holder.to_string());
    db.write(move |tx| {
        tx.execute("INSERT INTO kernel_lease (session_id, holder, started_ms, pid) VALUES (?1, ?2, ?3, ?4)", (session, holder, now_ms(), i64::from(pid)))?;
        Ok(())
    })
    .unwrap();
}

/// A saved state of `s1` whose lease is held by `holder`.
fn held_state(db: &Db, holder: &str) {
    let mut state = KernelState::new("s1", Size::Small);
    state.acquire_lease(holder).unwrap();
    state.save(db).unwrap();
}

fn lease_of(db: &Db) -> Option<String> {
    KernelState::load(db, "s1").unwrap().expect("the state row").lease
}

/// The pid of a process that has run and exited.
fn dead_pid() -> u32 {
    let mut child = Command::new("git").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("git runs");
    let pid = child.id();
    child.wait().expect("git exits");
    pid
}

#[test]
fn record_stores_holder_time_and_pid() {
    let (_dir, db) = open();
    let before = now_ms();
    record(&db, "s1", "writer").unwrap();
    let rows = lease_rows(&db, "s1");
    let [(holder, pid, started)] = rows.as_slice() else {
        panic!("one row expected, got {rows:?}");
    };
    assert_eq!(holder, "writer");
    assert_eq!(*pid, i64::from(std::process::id()));
    assert!((started - before).abs() < 5_000 && (now_ms() - started).abs() < 5_000, "started_ms {started} is not within 5 s of now");
    // Recording again replaces the row.
    record(&db, "s1", "writer-2").unwrap();
    assert_eq!(lease_rows(&db, "s1").iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["writer-2"]);
}

#[test]
fn clear_removes_the_row() {
    let (_dir, db) = open();
    record(&db, "s1", "writer").unwrap();
    assert_eq!(lease_rows(&db, "s1").len(), 1, "the row exists before the clear");
    clear(&db, "s1").unwrap();
    assert!(lease_rows(&db, "s1").is_empty());
    clear(&db, "s1").unwrap();
}

// ---------------------------------------------------------------------------------------
// `milestone::work` records the lease around the writer's run.

type WorkJob = for<'a, 'b> fn(&'a mut Turn<'b>, &'a ()) -> BoxFuture<'a, WorkRun>;

struct WorkRun {
    result: Result<WorkDone, String>,
    rows_after: usize,
}

struct RunWork {
    job: WorkJob,
    out: Arc<Mutex<Option<WorkRun>>>,
}

impl Pipeline for RunWork {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let run = (self.job)(t, &()).await;
            *self.out.lock().unwrap() = Some(run);
            Ok(())
        })
    }
}

fn work_job<'a, 'b>(t: &'a mut Turn<'b>, _param: &'a ()) -> BoxFuture<'a, WorkRun> {
    Box::pin(async move {
        let session = t.session().0.clone();
        let mut state = KernelState::new(&session, Size::Small);
        let milestone = Milestone {
            id: "M1".into(),
            title: "Add parser".into(),
            goal: "goal".into(),
            write_set: vec!["a.txt".into()],
            commands: Vec::new(),
            done: false,
        };
        let result = work(t, &mut state, &milestone, None).await;
        let rows_after = lease_rows(t.db(), &session).len();
        WorkRun { result, rows_after }
    })
}

/// Runs `work` in a kernel-mode session over `script`; `seen` gets the number of lease rows at every tool call; `fails` expects a model error.
async fn worked(script: ScriptedProvider, seen: Arc<Mutex<Vec<usize>>>, fails: bool) -> WorkRun {
    let env = Env::new();
    kit::configure(&env.home(), "auto", "", Some(json!({"kernel": {"enabled": true}})));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(RunWork { job: work_job, out: out.clone() });
    let probe = move |b: &mut EngineBuilder| {
        let db: Arc<Db> = b.db().expect("a database").clone();
        b.hook(FnHook::new("lease-probe", &[HookKind::PreTool], move |event| {
            if let HookEvent::PreTool { session, .. } = event {
                seen.lock().unwrap().push(lease_rows(&db, &session.0).len());
            }
            HookReply::default()
        }));
        b.pipeline(pipeline);
    };
    let o = kit::open(&env.home(), &env.root, kit::Fleet::single(script), kit::direct_ask(), Approvals::DenyAll, probe);
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(!kit::errors(&events).is_empty(), fails, "{events:?}");
    out.lock().unwrap().take().expect("the job ran")
}

#[tokio::test]
async fn work_records_and_clears() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let script = ScriptedProvider::new(vec![tool_reply("", &[("c1", "echo", json!({"text": "hi"}))]), text_reply("done")]);
    let run = worked(script, seen.clone(), false).await;
    assert!(run.result.is_ok(), "{:?}", run.result);
    assert_eq!(*seen.lock().unwrap(), [1], "during the model call the lease row exists");
    assert_eq!(run.rows_after, 0, "the row is gone after the run");

    let failing = ScriptedProvider::steps(vec![Step::Fail(ProviderError::BadRequest { message: "the model is down".into() })]);
    let run = worked(failing, Arc::new(Mutex::new(Vec::new())), true).await;
    assert!(run.result.is_err(), "a model failure is an Err of work: {:?}", run.result);
    assert_eq!(run.rows_after, 0, "the row is gone after an error too");
}

// ---------------------------------------------------------------------------------------
// `clear_stale`, called when a session is resumed.

#[test]
fn dead_pid_lease_is_cleared_with_a_line() {
    let (_dir, db) = open();
    let pid = dead_pid();
    assert!(!pid_alive(pid), "the process has exited");
    assert!(pid_alive(std::process::id()), "this process is running");
    held_state(&db, "writer");
    insert_lease(&db, "s1", "writer", pid);
    let line = clear_stale(&db, &settings(true), "s1").expect("a stale lease gives a line");
    assert!(line.contains("stale lease of writer cleared"), "{line}");
    assert!(line.contains(&format!("process {pid}")) && line.contains("is gone"), "{line}");
    let at = line.find("started ").map(|i| &line[i + "started ".len()..]).unwrap_or_else(|| panic!("no start time in: {line}"));
    let clock: Vec<char> = at.chars().take(5).collect();
    assert!(clock[0].is_ascii_digit() && clock[1].is_ascii_digit() && clock[2] == ':' && clock[3].is_ascii_digit() && clock[4].is_ascii_digit(), "HH:MM expected in: {line}");
    assert_eq!(lease_of(&db), None, "the saved state has no lease");
    assert!(lease_rows(&db, "s1").is_empty(), "the row is gone");
}

#[test]
fn live_pid_lease_is_kept() {
    let (_dir, db) = open();
    held_state(&db, "writer");
    insert_lease(&db, "s1", "writer", std::process::id());
    assert_eq!(clear_stale(&db, &settings(true), "s1"), None);
    assert_eq!(lease_of(&db), Some("writer".to_string()), "the lease is still held");
    assert_eq!(lease_rows(&db, "s1").len(), 1, "the row stays");
}

#[test]
fn lease_without_record_is_kept() {
    let (_dir, db) = open();
    held_state(&db, "writer");
    assert_eq!(clear_stale(&db, &settings(true), "s1"), None);
    assert_eq!(lease_of(&db), Some("writer".to_string()), "a lease from before the record is left alone");
    assert!(lease_rows(&db, "s1").is_empty());
}

#[test]
fn kernel_off_is_none() {
    let (_dir, db) = open();
    let pid = dead_pid();
    held_state(&db, "writer");
    insert_lease(&db, "s1", "writer", pid);
    assert_eq!(clear_stale(&db, &settings(false), "s1"), None);
    assert_eq!(lease_of(&db), Some("writer".to_string()), "nothing changes with the flag off");
    assert_eq!(lease_rows(&db, "s1").len(), 1);
}
