//! Headless parity: the screen-free runner drives the same kernel and sees the same events, and no kernel logic lives in a front end.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::BoxFuture;
use loop_common::{finish, next_event, prompt, run_turn, started};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::kernel::driver::{StageCx, Stages, drive};
use teff_core::kernel::resume::exit_code;
use teff_core::kernel::types::{CheckOutcome, CheckpointRecord, KernelState, Milestone, Size, VerifyOutcome, WorkDone};
use teff_core::protocol::{Event, FrontEnd, Op, TextKind};
use teff_core::session::{Approvals, SessionHandle, SessionOptions, open, prepare_in};
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels};
use teff_store::TeffHome;

// ---------------------------------------------------------------------------------------
// A scripted Large run: the notes and the commit are what the real stages emit at the same points.

fn milestones(n: usize) -> Vec<Milestone> {
    (1..=n)
        .map(|i| Milestone {
            id: format!("m{i}"),
            title: format!("step {i}"),
            goal: format!("do step {i}"),
            write_set: vec![format!("src/f{i}.rs")],
            commands: vec!["cargo check".into()],
            done: false,
        })
        .collect()
}

struct Script {
    /// The check calls that fail, counted from 0 over the whole run.
    failing: Vec<usize>,
    /// The first `work` leaves the session's budget ledger paused.
    pause_budget: bool,
    checks: AtomicUsize,
}

impl Script {
    fn new() -> Script {
        Script { failing: Vec::new(), pause_budget: false, checks: AtomicUsize::new(0) }
    }

    fn one_failing_check() -> Script {
        Script { failing: vec![0], ..Script::new() }
    }

    fn pausing_on_budget() -> Script {
        Script { pause_budget: true, ..Script::new() }
    }
}

impl Stages for Script {
    fn plan<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _prompt: &'a str) -> BoxFuture<'a, Result<Vec<Milestone>, String>> {
        Box::pin(async move { Ok(milestones(2)) })
    }

    fn work<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        _milestone: &'a Milestone,
        _feedback: Option<&'a str>,
    ) -> BoxFuture<'a, Result<WorkDone, String>> {
        Box::pin(async move {
            if self.pause_budget {
                let session = cx.st.session.clone();
                cx.t.db()
                    .write(move |tx| {
                        for (kind, at) in [("limit", 1), ("pause", 2)] {
                            tx.execute(
                                "INSERT INTO budget_ledger (id,session_id,kind,amount_usd,spent_usd,created_at) VALUES (lower(hex(randomblob(16))),?1,?2,1.0,0,?3)",
                                (session.clone(), kind, at),
                            )?;
                        }
                        Ok(())
                    })
                    .unwrap();
            }
            Ok(WorkDone { files_written: 1 })
        })
    }

    fn check<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, CheckOutcome> {
        Box::pin(async move {
            let call = self.checks.fetch_add(1, Ordering::SeqCst);
            let failed = self.failing.contains(&call);
            let verdict = if failed { "failed" } else { "passed" };
            cx.t.io().emit(Event::StatusNote { key: "check".into(), text: format!("{} {verdict}", milestone.id) }).await;
            if failed { CheckOutcome::Failed { tail: "exit 1".into() } } else { CheckOutcome::Passed }
        })
    }

    fn verify<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, VerifyOutcome> {
        Box::pin(async move {
            cx.t.io().emit(Event::StatusNote { key: "verify".into(), text: format!("{} approved", milestone.id) }).await;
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
            let sha = format!("sha-{}", milestone.id);
            cx.t.io().emit(Event::Commit { subject: format!("checkpoint {}", milestone.id), branch: "main".into(), sha: sha.clone() }).await;
            cx.t.io().emit(Event::StatusNote { key: "checkpoint".into(), text: format!("{} {sha}", milestone.id) }).await;
            Ok(CheckpointRecord {
                milestone: cx.st.milestone,
                commit: Some(sha),
                evidence_ids: Vec::new(),
                minor: Vec::new(),
                rejected: Vec::new(),
                note: String::new(),
            })
        })
    }
}

/// A pipeline whose one turn runs the kernel driver over the script.
struct Run {
    script: Arc<Script>,
    size: Size,
}

impl Pipeline for Run {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let start = KernelState::new(&t.session().0, self.size);
            drive(self.script.as_ref(), t, "build it", Some(start)).await;
            Ok(())
        })
    }
}

struct Open {
    front: FrontEnd,
    handle: SessionHandle,
    _temp: tempfile::TempDir,
}

async fn open_run(script: Script, size: Size) -> Open {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let mut prepared = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    prepared.settings.workflow.kernel.enabled = true;
    let pipeline = Arc::new(Run { script: Arc::new(script), size });
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))));
            b.tools(Arc::new(EchoTools));
            b.pipeline(pipeline);
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    started(&mut front).await;
    Open { front, handle, _temp: temp }
}

/// The events of one turn, read straight from the front end.
async fn raw_events(script: Script, size: Size) -> Vec<Event> {
    let mut run = open_run(script, size).await;
    let events = run_turn(&mut run.front, "go").await;
    finish(run.front, run.handle).await;
    events
}

/// What the headless runner keeps of the events it reads: a pause with no end time, a failure and the end of the turn.
#[derive(Default)]
struct Seen {
    events: Vec<Event>,
    paused: Option<String>,
    failed: bool,
    turn_ended: bool,
}

/// The same rules as `run_images` in the binary: track `Paused` and `Resumed`, mark a failure, shut down at the first `TurnEnded`.
async fn consume(mut front: FrontEnd, handle: SessionHandle, text: &str) -> Seen {
    let mut seen = Seen::default();
    prompt(&mut front, text).await;
    loop {
        let event = next_event(&mut front).await;
        match &event {
            Event::Error { .. } | Event::Text { kind: TextKind::Error | TextKind::Question, .. } => seen.failed = true,
            Event::Status { verb, .. } if verb == "stopped:" => seen.failed = true,
            Event::Paused { reason, until: None } => seen.paused = Some(reason.clone()),
            Event::Resumed => seen.paused = None,
            _ => {}
        }
        let ended = matches!(event, Event::TurnEnded { .. });
        let closed = event == Event::SessionEnded;
        seen.events.push(event);
        if ended && !seen.turn_ended {
            seen.turn_ended = true;
            front.ops.send(Op::Shutdown).await.unwrap();
        }
        if closed {
            break;
        }
    }
    handle.wait().await.unwrap();
    seen
}

async fn consumed(script: Script, size: Size) -> Seen {
    let run = open_run(script, size).await;
    consume(run.front, run.handle, "go").await
}

/// The kernel's part of an event list, one short line each.
fn kernel_lines(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Status { verb, target, .. } if verb == "kernel" => Some(format!("kernel {target}")),
            Event::StatusNote { key, text } if matches!(key.as_str(), "check" | "verify" | "checkpoint") => Some(format!("{key} {text}")),
            Event::Commit { subject, sha, .. } => Some(format!("commit {sha} {subject}")),
            Event::Paused { reason, until: None } => Some(format!("paused {reason}")),
            Event::Resumed => Some("resumed".to_string()),
            Event::Error { message } => Some(format!("error {message}")),
            _ => None,
        })
        .collect()
}

/// What a front end sees of a Large run of two milestones whose first check fails once.
const LARGE_RUN: [&str; 20] = [
    "kernel plan",
    "kernel work m1",
    "kernel check m1",
    "check m1 failed",
    "kernel work m1",
    "kernel check m1",
    "check m1 passed",
    "kernel verify m1",
    "verify m1 approved",
    "kernel checkpoint m1",
    "commit sha-m1 checkpoint m1",
    "checkpoint m1 sha-m1",
    "kernel work m2",
    "kernel check m2",
    "check m2 passed",
    "kernel verify m2",
    "verify m2 approved",
    "kernel checkpoint m2",
    "commit sha-m2 checkpoint m2",
    "checkpoint m2 sha-m2",
];

#[tokio::test]
async fn large_run_event_list_is_exact() {
    let events = raw_events(Script::one_failing_check(), Size::Large).await;
    assert_eq!(kernel_lines(&events), LARGE_RUN, "{events:?}");
}

#[tokio::test]
async fn headless_consumer_sees_the_same_events() {
    let raw = raw_events(Script::one_failing_check(), Size::Large).await;
    let seen = consumed(Script::one_failing_check(), Size::Large).await;
    assert_eq!(kernel_lines(&seen.events), kernel_lines(&raw), "nothing added or dropped on the headless path");
    assert!(seen.turn_ended, "{:?}", seen.events);
    assert!(!seen.failed, "{:?}", seen.events);
    assert_eq!(seen.paused, None, "a finished run has no pause");
    assert_eq!(exit_code(seen.paused.as_deref(), seen.failed, false), 0);
}

#[tokio::test]
async fn budget_pause_is_one_paused_event_no_error() {
    let seen = consumed(Script::pausing_on_budget(), Size::Large).await;
    let pauses = seen.events.iter().filter(|e| matches!(e, Event::Paused { until: None, .. })).count();
    assert_eq!(pauses, 1, "{:?}", seen.events);
    assert!(!seen.events.iter().any(|e| matches!(e, Event::Error { .. })), "{:?}", seen.events);
    assert!(seen.turn_ended, "the pause ends the turn: {:?}", seen.events);
    let reason = seen.paused.clone().expect("the consumer saw the pause");
    assert_eq!(reason, "budget");
    assert!(!seen.failed);
    assert_eq!(exit_code(Some(&reason), seen.failed, false), 3);
}

// ---------------------------------------------------------------------------------------
// Source scans: they only read.

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn crate_src(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(name).join("src")
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

#[test]
fn tui_has_no_kernel_logic() {
    let mut files = Vec::new();
    rust_files(&crate_src("teff").join("tui"), &mut files);
    assert!(!files.is_empty(), "the screen sources were found");
    let hits: Vec<String> = files
        .iter()
        .filter(|path| {
            let text = read(path);
            text.contains("kernel::") || text.contains("KernelState")
        })
        .map(|path| path.display().to_string())
        .collect();
    assert!(hits.is_empty(), "kernel names in the screen: {hits:?}");
}

#[test]
fn headless_mentions_kernel_only_for_exit_mapping() {
    let text = read(&crate_src("teff").join("headless.rs"));
    assert!(text.contains("kernel::resume::exit_code"), "the exit mapping is the kernel's");
    let rest = text.replace("kernel::resume::exit_code", "").replace("RESUME_PROMPT", "");
    for name in ["kernel::", "KernelState", "kernel_state"] {
        assert!(!rest.contains(name), "headless.rs holds kernel logic: {name}");
    }
}

/// The text between the braces of each `Event::Paused {` in `source`.
fn paused_bodies(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find("Event::Paused {") {
        let open = at + "Event::Paused ".len();
        let mut depth = 0usize;
        let mut end = None;
        for (i, c) in rest[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { break };
        out.push(rest[open + 1..end].to_string());
        rest = &rest[end..];
    }
    out
}

#[test]
fn every_pause_has_a_reason() {
    let core = crate_src("teff-core");
    let mut files = Vec::new();
    rust_files(&core.join("kernel"), &mut files);
    files.push(core.join("lifecycle").join("budget.rs"));
    let mut found = 0;
    for path in &files {
        for body in paused_bodies(&read(path)) {
            if body.contains("..") {
                continue;
            }
            found += 1;
            let reason = body.split_once("reason:").map(|(_, value)| value.trim_start()).unwrap_or_default();
            let silent = reason.is_empty() || reason.starts_with("\"\"") || reason.starts_with("String::new()");
            assert!(!silent, "{}: a pause with no reason: Event::Paused {{{body}}}", path.display());
        }
    }
    assert!(found >= 3, "the scan found the driver, recovery and budget pauses, not {found}");
}
