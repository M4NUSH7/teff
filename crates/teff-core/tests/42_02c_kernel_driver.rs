//! The kernel driver: stages in the order the size gives, the state saved at every boundary, one pause event per pause.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use loop_common::{finish, run_turn, started};
use teff_core::engine::{DirectPipeline, EngineError, Pipeline, Turn};
use teff_core::kernel::driver::{StageCx, Stages, drive};
use teff_core::kernel::plan_file;
use teff_core::kernel::types::{
    CheckOutcome, CheckpointRecord, KernelState, Milestone, Outcome, PauseReason, Size, Stage, VerifyOutcome, WorkDone,
};
use teff_core::protocol::Event;
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels, text_reply};
use teff_provider::{Message, Part};
use teff_store::TeffHome;

const MARKER: &str = "marker from the first work";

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

/// A scripted set of stages that records what the driver asked of it.
struct Fake {
    plan: Vec<Milestone>,
    /// Files each `work` call reports; the last value repeats.
    files: Vec<usize>,
    checks: Mutex<VecDeque<CheckOutcome>>,
    verifies: Mutex<VecDeque<VerifyOutcome>>,
    checkpoints: Mutex<VecDeque<Result<(), String>>>,
    /// `work` leaves the session's budget ledger paused.
    pause_budget: bool,
    log: Mutex<Vec<String>>,
    ids: Mutex<Vec<String>>,
    feedback: Mutex<Vec<Option<String>>>,
    /// The stage name, `seq` and stage stored when each stage started.
    seen: Mutex<Vec<(String, i64, Stage)>>,
    marker_kept: Mutex<Vec<bool>>,
    works: AtomicUsize,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            plan: milestones(2),
            files: vec![1],
            checks: Mutex::new(VecDeque::new()),
            verifies: Mutex::new(VecDeque::new()),
            checkpoints: Mutex::new(VecDeque::new()),
            pause_budget: false,
            log: Mutex::new(Vec::new()),
            ids: Mutex::new(Vec::new()),
            feedback: Mutex::new(Vec::new()),
            seen: Mutex::new(Vec::new()),
            marker_kept: Mutex::new(Vec::new()),
            works: AtomicUsize::new(0),
        }
    }

    fn files(mut self, files: &[usize]) -> Fake {
        self.files = files.to_vec();
        self
    }

    fn checks(self, outcomes: Vec<CheckOutcome>) -> Fake {
        *self.checks.lock().unwrap() = outcomes.into();
        self
    }

    fn verifies(self, outcomes: Vec<VerifyOutcome>) -> Fake {
        *self.verifies.lock().unwrap() = outcomes.into();
        self
    }

    fn checkpoints(self, results: Vec<Result<(), String>>) -> Fake {
        *self.checkpoints.lock().unwrap() = results.into();
        self
    }

    fn enter(&self, name: &str, cx: &StageCx<'_, '_>, milestone: Option<&Milestone>) {
        self.log.lock().unwrap().push(name.to_string());
        if let Some(milestone) = milestone {
            self.ids.lock().unwrap().push(milestone.id.clone());
        }
        let stored = KernelState::load(cx.t.db(), &cx.st.session).unwrap().expect("a state is saved before any stage");
        self.seen.lock().unwrap().push((name.to_string(), stored.seq, stored.stage));
    }

    fn calls(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

fn failed(tail: &str) -> CheckOutcome {
    CheckOutcome::Failed { tail: tail.into() }
}

fn approved() -> VerifyOutcome {
    VerifyOutcome::Approved { minor: Vec::new() }
}

fn record(milestone: u32) -> CheckpointRecord {
    CheckpointRecord { milestone, commit: Some("abc123".into()), evidence_ids: Vec::new(), minor: Vec::new(), rejected: Vec::new(), note: "ok".into() }
}

impl Stages for Fake {
    fn plan<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, _prompt: &'a str) -> BoxFuture<'a, Result<Vec<Milestone>, String>> {
        Box::pin(async move {
            self.enter("plan", cx, None);
            Ok(self.plan.clone())
        })
    }

    fn work<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        milestone: &'a Milestone,
        feedback: Option<&'a str>,
    ) -> BoxFuture<'a, Result<WorkDone, String>> {
        Box::pin(async move {
            self.enter("work", cx, Some(milestone));
            self.feedback.lock().unwrap().push(feedback.map(str::to_string));
            let n = self.works.fetch_add(1, Ordering::SeqCst);
            let turn = cx.t.number();
            if n == 0 {
                cx.t.agent().push_message(turn, Message::user(MARKER)).unwrap();
            } else {
                let kept = cx.t.agent().context().history().iter().any(|m| m.parts.iter().any(|p| matches!(p, Part::Text(t) if t == MARKER)));
                self.marker_kept.lock().unwrap().push(kept);
            }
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
            let files = *self.files.get(n).or(self.files.last()).unwrap_or(&1);
            Ok(WorkDone { files_written: files })
        })
    }

    fn check<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, CheckOutcome> {
        Box::pin(async move {
            self.enter("check", cx, Some(milestone));
            self.checks.lock().unwrap().pop_front().unwrap_or(CheckOutcome::Passed)
        })
    }

    fn verify<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, milestone: &'a Milestone) -> BoxFuture<'a, VerifyOutcome> {
        Box::pin(async move {
            self.enter("verify", cx, Some(milestone));
            self.verifies.lock().unwrap().pop_front().unwrap_or_else(approved)
        })
    }

    fn checkpoint<'a>(
        &'a self,
        cx: &'a mut StageCx<'_, '_>,
        milestone: &'a Milestone,
        _verify: &'a VerifyOutcome,
    ) -> BoxFuture<'a, Result<CheckpointRecord, String>> {
        Box::pin(async move {
            self.enter("checkpoint", cx, Some(milestone));
            let next = self.checkpoints.lock().unwrap().pop_front().unwrap_or(Ok(()));
            next.map(|()| record(cx.st.milestone))
        })
    }
}

// ---------------------------------------------------------------------------------------
// A real session whose one turn runs `drive` over the fake.

/// How the driver is started: the size, the saved milestone, and whether a plan file exists.
struct Case {
    fake: Arc<Fake>,
    size: Size,
    milestone: u32,
    with_plan_file: bool,
}

impl Case {
    fn new(fake: Fake, size: Size) -> Case {
        Case { fake: Arc::new(fake), size, milestone: 0, with_plan_file: false }
    }
}

struct Driven {
    outcome: Outcome,
    state: Option<KernelState>,
}

fn drive_job<'a, 'b>(t: &'a mut Turn<'b>, case: &'a Case) -> BoxFuture<'a, Driven> {
    Box::pin(async move {
        let session = t.session().0.clone();
        let mut start = KernelState::new(&session, case.size);
        if case.with_plan_file {
            let root = t.shared().root.clone();
            let path = plan_file::write(&root, &session, &milestones(2)).unwrap();
            start.plan_path = Some(format!(".teff/plans/{}", path.file_name().unwrap().to_string_lossy()));
            start.milestones = 2;
            start.begin_milestone(case.milestone);
        }
        let outcome = drive(case.fake.as_ref(), t, "fix the bug", Some(start)).await;
        let db = t.db().clone();
        db.flush().unwrap();
        let state = KernelState::load(&db, &session).unwrap();
        Driven { outcome, state }
    })
}

type Caught = std::thread::Result<Driven>;

struct Run {
    case: Case,
    out: Arc<Mutex<Option<Caught>>>,
}

impl Pipeline for Run {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let caught = AssertUnwindSafe(drive_job(t, &self.case)).catch_unwind().await;
            *self.out.lock().unwrap() = Some(caught);
            Ok(())
        })
    }
}

fn project(kernel: bool) -> (tempfile::TempDir, teff_core::session::Prepared) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let mut prepared = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    prepared.settings.workflow.kernel.enabled = kernel;
    prepared.settings.workflow.kernel.escalate = "off".into();
    (temp, prepared)
}

/// Runs `drive` once inside a turn of a kernel-on session; a panic in it is raised again here.
async fn run_case(case: Case) -> (Driven, Vec<Event>) {
    let (_temp, prepared) = project(true);
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Run { case, out: out.clone() });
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
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let caught = out.lock().unwrap().take().expect("the job ran");
    match caught {
        Ok(driven) => (driven, events),
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

fn paused_events(events: &[Event]) -> Vec<&Event> {
    events.iter().filter(|e| matches!(e, Event::Paused { until: None, .. })).collect()
}

fn kernel_statuses(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Status { verb, target, .. } if verb == "kernel" => Some(target.clone()),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// The order of the stages by size.

#[tokio::test]
async fn small_runs_work_then_check_only() {
    let case = Case::new(Fake::new(), Size::Small);
    let fake = case.fake.clone();
    let (driven, events) = run_case(case).await;
    assert_eq!(fake.calls(), ["work", "check"]);
    assert_eq!(driven.outcome, Outcome::Finished);
    assert!(paused_events(&events).is_empty(), "{events:?}");
}

#[tokio::test]
async fn medium_after_second_file_adds_checkpoint() {
    let case = Case::new(Fake::new().files(&[2]), Size::Small);
    let fake = case.fake.clone();
    let (driven, _) = run_case(case).await;
    assert_eq!(fake.calls(), ["work", "check", "checkpoint"]);
    assert_eq!(driven.outcome, Outcome::Finished);
    assert_eq!(driven.state.expect("a saved state").size, Size::Medium, "the promotion is saved");
}

#[tokio::test]
async fn large_runs_stages_in_order_per_milestone() {
    let case = Case::new(Fake::new(), Size::Large);
    let fake = case.fake.clone();
    let (driven, events) = run_case(case).await;
    assert_eq!(
        fake.calls(),
        ["plan", "work", "check", "verify", "checkpoint", "work", "check", "verify", "checkpoint"]
    );
    assert_eq!(fake.ids.lock().unwrap().clone(), ["m1", "m1", "m1", "m1", "m2", "m2", "m2", "m2"]);
    assert_eq!(driven.outcome, Outcome::Finished);
    assert_eq!(driven.state.expect("a saved state").milestone, 2, "each checkpoint advances the milestone");
    let statuses = kernel_statuses(&events);
    assert_eq!(statuses.first().map(String::as_str), Some("plan"), "{statuses:?}");
    assert!(statuses.iter().any(|s| s == "work m1") && statuses.iter().any(|s| s == "checkpoint m2"), "{statuses:?}");
}

// ---------------------------------------------------------------------------------------
// Feedback and pauses.

#[tokio::test]
async fn check_failure_feeds_tail_back_in_same_context() {
    let case = Case::new(Fake::new().checks(vec![failed("error[E0432]: unresolved import at line 7")]), Size::Small);
    let fake = case.fake.clone();
    let (driven, _) = run_case(case).await;
    assert_eq!(fake.calls(), ["work", "check", "work", "check"]);
    assert_eq!(driven.outcome, Outcome::Finished);
    let feedback = fake.feedback.lock().unwrap().clone();
    assert_eq!(feedback.len(), 2);
    assert_eq!(feedback[0], None, "the first work has no feedback");
    assert!(feedback[1].as_deref().is_some_and(|f| f.contains("unresolved import at line 7")), "{feedback:?}");
    assert_eq!(fake.marker_kept.lock().unwrap().clone(), [true], "the second work sees the first work's history: no new start");
}

fn check_failed_case() -> Case {
    Case::new(Fake::new().checks(vec![failed("one"), failed("two"), failed("three")]), Size::Small)
}

#[tokio::test]
async fn third_check_failure_pauses_with_state_saved() {
    let case = check_failed_case();
    let fake = case.fake.clone();
    let (driven, _) = run_case(case).await;
    assert_eq!(driven.outcome, Outcome::Paused(PauseReason::CheckFailed));
    assert_eq!(fake.calls(), ["work", "check", "work", "check", "work", "check"]);
    let state = driven.state.expect("a saved state");
    assert_eq!(state.paused, Some(PauseReason::CheckFailed));
    assert_eq!((state.stage, state.check_round), (Stage::Check, 3));
    assert!(!fake.calls().iter().any(|c| c == "checkpoint"), "no checkpoint ran");
}

fn verify_rounds_case() -> Case {
    let finding = teff_core::kernel::types::Finding {
        severity: teff_core::kernel::types::Severity::Major,
        file: "src/f1.rs".into(),
        line: 3,
        claim: "the loop never ends".into(),
        evidence: "no exit condition".into(),
    };
    let verifies = vec![
        VerifyOutcome::Findings(vec![finding.clone()]),
        VerifyOutcome::Findings(vec![finding.clone()]),
        VerifyOutcome::Pause { reason: PauseReason::VerifyRounds, open: vec![finding] },
    ];
    Case::new(Fake::new().verifies(verifies), Size::Large)
}

#[tokio::test]
async fn verify_findings_go_back_then_fourth_round_pauses() {
    let case = verify_rounds_case();
    let fake = case.fake.clone();
    let (driven, _) = run_case(case).await;
    assert_eq!(driven.outcome, Outcome::Paused(PauseReason::VerifyRounds));
    assert_eq!(
        fake.calls(),
        ["plan", "work", "check", "verify", "work", "check", "verify", "work", "check", "verify"],
        "findings go back to work, then check and verify run again"
    );
    let feedback = fake.feedback.lock().unwrap().clone();
    assert!(feedback[1].as_deref().is_some_and(|f| f.contains("the loop never ends")), "{feedback:?}");
    assert_eq!(driven.state.expect("a saved state").paused, Some(PauseReason::VerifyRounds));
}

fn refused_checkpoint_case() -> Case {
    let refusal = "checkpoint refused: no passing evidence for cargo check".to_string();
    Case::new(Fake::new().checkpoints(vec![Err(refusal)]), Size::Medium)
}

#[tokio::test]
async fn refused_checkpoint_pauses_with_failure() {
    let case = refused_checkpoint_case();
    let fake = case.fake.clone();
    let (driven, _) = run_case(case).await;
    assert_eq!(fake.calls(), ["work", "check", "checkpoint"]);
    assert_eq!(driven.outcome, Outcome::Paused(PauseReason::Failure));
    let state = driven.state.expect("a saved state");
    assert_eq!(state.paused, Some(PauseReason::Failure));
    assert_eq!((state.milestone, state.last_checkpoint), (0, None), "the state is not advanced");
}

#[tokio::test]
async fn state_saved_at_every_boundary() {
    let case = Case::new(Fake::new(), Size::Medium);
    let fake = case.fake.clone();
    let (driven, _) = run_case(case).await;
    assert_eq!(driven.outcome, Outcome::Finished);
    let seen = fake.seen.lock().unwrap().clone();
    assert_eq!(seen.iter().map(|(name, _, _)| name.as_str()).collect::<Vec<_>>(), ["work", "check", "checkpoint"]);
    for pair in seen.windows(2) {
        let ((before, seq_before, _), (name, seq, stored)) = (&pair[0], &pair[1]);
        assert!(seq > seq_before, "the saved seq rises after {before}: {seq_before} then {seq} at {name}");
        assert_eq!(stored.as_str(), before, "when {name} starts the stored stage is the one that just ran");
    }
}

#[tokio::test]
async fn resume_continues_at_saved_milestone() {
    let mut case = Case::new(Fake::new(), Size::Large);
    case.milestone = 1;
    case.with_plan_file = true;
    let fake = case.fake.clone();
    let (driven, _) = run_case(case).await;
    assert_eq!(fake.calls(), ["work", "check", "verify", "checkpoint"], "no plan and no stage of milestone 0");
    assert!(fake.ids.lock().unwrap().iter().all(|id| id == "m2"), "{:?}", fake.ids.lock().unwrap());
    assert_eq!(driven.outcome, Outcome::Finished);
}

#[tokio::test]
async fn budget_pause_between_stages_stops_run() {
    let mut fake = Fake::new();
    fake.pause_budget = true;
    let case = Case::new(fake, Size::Small);
    let fake = case.fake.clone();
    let (driven, _) = run_case(case).await;
    assert_eq!(driven.outcome, Outcome::Paused(PauseReason::Budget));
    assert_eq!(fake.calls(), ["work"], "check is not called");
    assert_eq!(driven.state.expect("a saved state").paused, Some(PauseReason::Budget));
}

#[tokio::test]
async fn every_pause_emits_one_paused_event() {
    let mut budget = Fake::new();
    budget.pause_budget = true;
    let cases = [
        ("check failed", check_failed_case()),
        ("verify rounds", verify_rounds_case()),
        ("refused checkpoint", refused_checkpoint_case()),
        ("budget", Case::new(budget, Size::Small)),
    ];
    for (name, case) in cases {
        let (driven, events) = run_case(case).await;
        assert!(matches!(driven.outcome, Outcome::Paused(_)), "{name}: {:?}", driven.outcome);
        assert_eq!(paused_events(&events).len(), 1, "{name}: {events:?}");
    }
}

// ---------------------------------------------------------------------------------------
// The flag: which pipeline a session runs.

fn kind(event: &Event) -> String {
    format!("{event:?}").split(|c: char| !c.is_alphanumeric()).next().unwrap_or("").to_string()
}

/// One scripted turn of a real session; `direct` installs `DirectPipeline` by hand.
async fn scripted_run(kernel: bool, direct: bool) -> Vec<Event> {
    let (_temp, prepared) = project(kernel);
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![text_reply("all done")])))));
            b.tools(Arc::new(EchoTools));
            if direct {
                b.pipeline(Arc::new(DirectPipeline));
            }
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    started(&mut front).await;
    let events = run_turn(&mut front, "say hello").await;
    finish(front, handle).await;
    events
}

#[tokio::test]
async fn disabled_flag_keeps_direct_pipeline() {
    let off = scripted_run(false, false).await;
    let baseline = scripted_run(false, true).await;
    assert!(kernel_statuses(&off).is_empty(), "{off:?}");
    assert_eq!(off.iter().map(kind).collect::<Vec<_>>(), baseline.iter().map(kind).collect::<Vec<_>>());
}

#[tokio::test]
async fn enabled_flag_uses_kernel_pipeline() {
    let on = scripted_run(true, false).await;
    let statuses = kernel_statuses(&on);
    assert!(statuses.iter().any(|s| s.starts_with("work")), "a kernel status for the work stage: {statuses:?}");
}
