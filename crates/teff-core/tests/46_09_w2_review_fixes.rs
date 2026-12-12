//! 46-09: a ladder pause saves fresh round counts, and every kernel turn ends the model gate's run.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures_util::future::BoxFuture;
use loop_common::{finish, run_turn, started};
use teff_core::config::ModelRef;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::kernel::driver::{KernelPipeline, StageCx, Stages, drive};
use teff_core::kernel::model_gate::ModelGate;
use teff_core::kernel::types::{
    CheckOutcome, CheckpointRecord, KernelState, Milestone, Outcome, PauseReason, Size, VerifyOutcome, WorkDone,
};
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::Role;
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels, Step, text_reply};
use teff_provider::fallback::ModelKey;
use teff_provider::{Effort, ProviderError, Usage};
use teff_store::TeffHome;

/// The round limit of the rig; more than one, so a count that was not reset is visible.
const ROUNDS: u32 = 2;

fn key(model: &str) -> ModelKey {
    ModelKey { provider: "other".into(), model: model.into() }
}

/// Models that log every applied choice and, once, queue a choice from inside the run.
struct Watched {
    base: StaticModels,
    effort: Mutex<Option<Effort>>,
    gate: OnceLock<Arc<ModelGate>>,
    queued: AtomicBool,
    applied: Mutex<Vec<(Role, ModelKey)>>,
}

impl Watched {
    fn new(script: &ScriptedProvider) -> Arc<Watched> {
        Arc::new(Watched {
            base: StaticModels::new(Arc::new(script.clone())),
            effort: Mutex::new(Some(Effort::Low)),
            gate: OnceLock::new(),
            queued: AtomicBool::new(false),
            applied: Mutex::new(Vec::new()),
        })
    }

    fn applied(&self) -> Vec<(Role, ModelKey)> {
        self.applied.lock().unwrap().clone()
    }
}

impl Models for Watched {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        // `set_pending` only succeeds while a run is active.
        if let Some(gate) = self.gate.get()
            && !self.queued.load(Ordering::SeqCst)
            && gate.set_pending(Role::Reviewer, key("during")).is_ok()
        {
            self.queued.store(true, Ordering::SeqCst);
        }
        self.base.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.base.report(key, err);
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.base.price(key, usage)
    }

    fn set_override(&self, role: Role, key: Option<ModelKey>) -> Result<(), String> {
        if let Some(key) = key {
            self.applied.lock().unwrap().push((role, key));
        }
        Ok(())
    }

    fn current(&self, _role: Role) -> Option<ModelKey> {
        Some(StaticModels::key())
    }

    fn set_effort(&self, _role: Role, effort: Option<Effort>) -> Result<(), String> {
        *self.effort.lock().unwrap() = effort;
        Ok(())
    }

    fn effort(&self, _role: Role) -> Option<Effort> {
        *self.effort.lock().unwrap()
    }
}

/// One turn of a kernel-on session with the ladder on, run through `pipeline`.
async fn one_turn(models: Arc<Watched>, pipeline: Arc<dyn Pipeline>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let mut prepared = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    let workflow = &mut prepared.settings.workflow;
    workflow.kernel.enabled = true;
    workflow.kernel.check_rounds = ROUNDS;
    workflow.kernel.verify_rounds = ROUNDS;
    workflow.kernel.escalate = "on".into();
    workflow.roles.implementor = vec![
        ModelRef { provider: "scripted".into(), model: "scripted-1".into() },
        ModelRef { provider: "other".into(), model: "two".into() },
    ];
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            b.models(models);
            b.tools(Arc::new(EchoTools));
            b.pipeline(pipeline);
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
}

// ---------------------------------------------------------------------------------------
// The driver over fake stages that stay red until the ladder pauses.

/// The stage that stays red.
#[derive(Clone, Copy, PartialEq)]
enum Red {
    Check,
    Verify,
}

impl Stages for Red {
    fn plan<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _prompt: &'a str) -> BoxFuture<'a, Result<Vec<Milestone>, String>> {
        Box::pin(async {
            let one = Milestone {
                id: "m1".into(),
                title: "fix".into(),
                goal: "fix".into(),
                write_set: Vec::new(),
                commands: Vec::new(),
                done: false,
            };
            Ok(vec![one])
        })
    }

    fn work<'a>(
        &'a self,
        _cx: &'a mut StageCx<'_, '_>,
        _milestone: &'a Milestone,
        _feedback: Option<&'a str>,
    ) -> BoxFuture<'a, Result<WorkDone, String>> {
        Box::pin(async { Ok(WorkDone { files_written: 1 }) })
    }

    fn check<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _milestone: &'a Milestone) -> BoxFuture<'a, CheckOutcome> {
        Box::pin(async move {
            match self {
                Red::Check => CheckOutcome::Failed { tail: "check failed: cargo check (exit 101)".into() },
                Red::Verify => CheckOutcome::Passed,
            }
        })
    }

    fn verify<'a>(&'a self, cx: &'a mut StageCx<'_, '_>, _milestone: &'a Milestone) -> BoxFuture<'a, VerifyOutcome> {
        Box::pin(async move {
            // As the real stage does at its limit: the count is at the maximum when it asks to pause.
            cx.st.verify_round = ROUNDS;
            VerifyOutcome::Pause { reason: PauseReason::VerifyRounds, open: Vec::new() }
        })
    }

    fn checkpoint<'a>(
        &'a self,
        _cx: &'a mut StageCx<'_, '_>,
        _milestone: &'a Milestone,
        _verify: &'a VerifyOutcome,
    ) -> BoxFuture<'a, Result<CheckpointRecord, String>> {
        Box::pin(async { Err("a red run makes no checkpoint".to_string()) })
    }
}

type Saved = Arc<Mutex<Option<(Outcome, KernelState)>>>;

/// Runs `drive` over `Red` and keeps the outcome and the state row it saved.
struct Job {
    red: Red,
    out: Saved,
}

impl Pipeline for Job {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let size = if self.red == Red::Verify { Size::Large } else { Size::Medium };
            let start = KernelState::new(&t.session().0, size);
            let outcome = drive(&self.red, t, "fix the bug", Some(start)).await;
            let saved = KernelState::load(t.db(), &t.session().0).map_err(EngineError::Internal)?;
            *self.out.lock().unwrap() = saved.map(|state| (outcome, state));
            Ok(())
        })
    }
}

async fn run_red(red: Red) -> (Outcome, KernelState) {
    let script = ScriptedProvider::new(vec![text_reply("try the other approach")]);
    let out = Saved::default();
    one_turn(Watched::new(&script), Arc::new(Job { red, out: out.clone() })).await;
    let ran = out.lock().unwrap().take();
    ran.expect("the run saved its state")
}

#[tokio::test]
async fn a_ladder_pause_saves_the_rounds_at_zero() {
    let (outcome, state) = run_red(Red::Check).await;
    assert_eq!(outcome, Outcome::Paused(PauseReason::Failure), "the ladder reached its pause rung");
    assert_eq!(state.check_round, 0, "the answer gets every check round: {state:?}");

    let (outcome, state) = run_red(Red::Verify).await;
    assert_eq!(outcome, Outcome::Paused(PauseReason::Failure), "the ladder reached its pause rung");
    assert_eq!(state.verify_round, 0, "the answer gets every verify round: {state:?}");
}

// ---------------------------------------------------------------------------------------
// The kernel pipeline and the model gate's run.

/// Starts a `KernelPipeline` turn and drops it once the provider, which never answers, was asked.
struct Abandon {
    script: ScriptedProvider,
    models: Arc<Watched>,
    dropped: Arc<AtomicBool>,
}

impl Pipeline for Abandon {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let gate = t.get::<ModelGate>().expect("a kernel session has a model gate");
            let _ = self.models.gate.set(gate);
            let asked = async {
                while self.script.requests().is_empty() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            };
            let dropped = tokio::select! {
                biased;
                _ = KernelPipeline.turn(t, prompt) => false,
                () = asked => true,
            };
            self.dropped.store(dropped, Ordering::SeqCst);
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_dropped_run_ends_the_gate_run() {
    let script = ScriptedProvider::steps(vec![Step::Hang(Vec::new())]);
    let models = Watched::new(&script);
    let dropped = Arc::new(AtomicBool::new(false));
    let pipeline = Arc::new(Abandon { script, models: models.clone(), dropped: dropped.clone() });
    one_turn(models.clone(), pipeline).await;

    assert!(dropped.load(Ordering::SeqCst), "the turn future was dropped mid-run");
    assert!(models.queued.load(Ordering::SeqCst), "the run had begun when it was dropped");
    assert_eq!(models.applied(), [(Role::Reviewer, key("during"))], "the drop applied what waited");
    let gate = models.gate.get().expect("the pipeline kept the gate");
    gate.set_override(Role::Worker, Some(key("after"))).unwrap();
    assert_eq!(gate.pending(Role::Worker), None, "a later choice is not queued");
    assert_eq!(models.applied().last(), Some(&(Role::Worker, key("after"))), "it applies at once");
}

/// Runs a `KernelPipeline` turn to its normal return.
struct Whole {
    models: Arc<Watched>,
}

impl Pipeline for Whole {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let gate = t.get::<ModelGate>().expect("a kernel session has a model gate");
            let _ = self.models.gate.set(gate);
            KernelPipeline.turn(t, prompt).await
        })
    }
}

#[tokio::test]
async fn end_run_runs_once_on_a_normal_return() {
    let script = ScriptedProvider::new(vec![text_reply("done"), text_reply("done")]);
    let models = Watched::new(&script);
    one_turn(models.clone(), Arc::new(Whole { models: models.clone() })).await;

    assert!(models.queued.load(Ordering::SeqCst), "the run was active while it asked for a model");
    assert_eq!(models.applied(), [(Role::Reviewer, key("during"))], "what waited applied exactly once");
    let gate = models.gate.get().expect("the pipeline kept the gate");
    assert!(gate.set_pending(Role::Worker, key("after")).is_err(), "the run is over");
}
