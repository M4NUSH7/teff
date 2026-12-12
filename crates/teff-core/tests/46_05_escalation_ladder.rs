//! 46-05: a failing milestone climbs four rungs in order; only the consult talks to the lead, and the state survives a resume.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::sync::{Arc, Mutex};

use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use loop_common::{finish, run_turn, started};
use teff_core::config::ModelRef;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::kernel::driver::{StageCx, Stages, drive};
use teff_core::kernel::escalate::{Action, Ctx, Ladder, SwitchQueue};
use teff_core::kernel::model_gate::ModelGate;
use teff_core::kernel::types::{CheckOutcome, CheckpointRecord, KernelState, Milestone, Outcome, PauseReason, Size, VerifyOutcome, WorkDone};
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{Event, Role};
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels, text_reply};
use teff_provider::fallback::ModelKey;
use teff_provider::{Effort, ProviderError, Usage};
use teff_store::TeffHome;

fn key(model: &str) -> ModelKey {
    ModelKey { provider: "other".into(), model: model.into() }
}

/// Where the Switch rung queues a model, recording what it was given.
#[derive(Default)]
struct Queue {
    queued: Mutex<Vec<(Role, ModelKey)>>,
}

impl Queue {
    fn queued(&self) -> Vec<(Role, ModelKey)> {
        self.queued.lock().unwrap().clone()
    }
}

impl SwitchQueue for Queue {
    fn queue(&self, role: Role, key: &ModelKey) -> Result<(), String> {
        self.queued.lock().unwrap().push((role, key.clone()));
        Ok(())
    }
}

/// The implementor failing: its effort, and its models first to last (it runs on the first).
fn ctx<'a>(queue: &'a Queue, effort: Option<Effort>, models: &'a [ModelKey]) -> Ctx<'a> {
    Ctx { role: Role::Implementor, effort, current: models.first().cloned(), models, queue }
}

fn two() -> Vec<ModelKey> {
    vec![key("a"), key("b")]
}

#[test]
fn rungs_come_in_order() {
    let (queue, models) = (Queue::default(), two());
    let cx = ctx(&queue, Some(Effort::Low), &models);
    let mut ladder = Ladder::new();
    let got: Vec<Action> = (0..4).map(|_| ladder.next(&cx)).collect();
    assert_eq!(got[0], Action::Raise(Effort::Medium));
    assert_eq!(got[1], Action::Consult);
    assert_eq!(got[2], Action::Switch(key("b")));
    assert!(matches!(got[3], Action::Pause(_)), "{got:?}");
}

#[test]
fn effort_rung_skipped_at_high() {
    let (queue, models) = (Queue::default(), two());
    let cx = ctx(&queue, Some(Effort::High), &models);
    let mut ladder = Ladder::new();
    assert_eq!(ladder.next(&cx), Action::Consult);
    assert_eq!(ladder.next(&cx), Action::Switch(key("b")));
    assert!(matches!(ladder.next(&cx), Action::Pause(_)));
}

#[test]
fn switch_skipped_without_second_model() {
    let (queue, models) = (Queue::default(), vec![key("a")]);
    let cx = ctx(&queue, Some(Effort::Low), &models);
    let mut ladder = Ladder::new();
    assert_eq!(ladder.next(&cx), Action::Raise(Effort::Medium));
    assert_eq!(ladder.next(&cx), Action::Consult);
    assert!(matches!(ladder.next(&cx), Action::Pause(_)), "a role with one model goes from consult to pause");
    assert!(queue.queued().is_empty(), "nothing was queued");
}

#[test]
fn switch_names_the_next_model() {
    let (queue, models) = (Queue::default(), two());
    let cx = ctx(&queue, Some(Effort::Low), &models);
    let mut ladder = Ladder::new();
    ladder.next(&cx);
    ladder.next(&cx);
    assert!(queue.queued().is_empty(), "the first two rungs queue nothing");
    assert_eq!(ladder.next(&cx), Action::Switch(key("b")));
    assert_eq!(queue.queued(), vec![(Role::Implementor, key("b"))]);
}

#[test]
fn ladder_resets_on_pass() {
    let (queue, models) = (Queue::default(), two());
    let cx = ctx(&queue, Some(Effort::Low), &models);
    let mut ladder = Ladder::new();
    assert_eq!(ladder.next(&cx), Action::Raise(Effort::Medium));
    assert_eq!(ladder.next(&cx), Action::Consult);
    ladder.passed();
    assert_eq!(ladder.next(&cx), Action::Raise(Effort::Medium), "the next failure starts at the Effort rung");
}

#[test]
fn pause_text_lists_what_was_tried() {
    let (queue, models) = (Queue::default(), two());
    let cx = ctx(&queue, Some(Effort::Low), &models);
    let mut ladder = Ladder::new();
    let got: Vec<Action> = (0..4).map(|_| ladder.next(&cx)).collect();
    let Some(Action::Pause(text)) = got.last() else { panic!("the fourth rung pauses: {got:?}") };
    let text = text.to_lowercase();
    for tried in ["medium", "consult", "switch", "other/b"] {
        assert!(text.contains(tried), "the pause text names {tried}: {text}");
    }
}

#[test]
fn state_survives_resume() {
    let (queue, models) = (Queue::default(), two());
    let cx = ctx(&queue, Some(Effort::Low), &models);
    let mut ladder = Ladder::new();
    ladder.next(&cx);
    ladder.next(&cx);
    let facts = ladder.facts(3);
    assert!(facts.get("escalate").is_some(), "the facts are keyed `escalate`: {facts}");
    let stored: serde_json::Value = serde_json::from_str(&facts.to_string()).unwrap();
    let mut rebuilt = Ladder::from_facts(&stored, 3);
    assert_eq!(rebuilt.next(&cx), Action::Switch(key("b")), "the third rung comes next");
    let mut fresh = Ladder::from_facts(&stored, 4);
    assert_eq!(fresh.next(&cx), Action::Raise(Effort::Medium), "another milestone starts at the Effort rung");
}

// ---------------------------------------------------------------------------------------
// The driver over fake stages: a check that stays red, one round per pause.

/// Stages whose check never passes; `log` records the order they ran in.
#[derive(Default)]
struct Red {
    log: Mutex<Vec<&'static str>>,
}

impl Red {
    fn calls(&self) -> Vec<&'static str> {
        self.log.lock().unwrap().clone()
    }
}

impl Stages for Red {
    fn plan<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _prompt: &'a str) -> BoxFuture<'a, Result<Vec<Milestone>, String>> {
        Box::pin(async { Err("a medium run plans nothing".to_string()) })
    }

    fn work<'a>(
        &'a self,
        _cx: &'a mut StageCx<'_, '_>,
        _milestone: &'a Milestone,
        _feedback: Option<&'a str>,
    ) -> BoxFuture<'a, Result<WorkDone, String>> {
        Box::pin(async move {
            self.log.lock().unwrap().push("work");
            Ok(WorkDone { files_written: 1 })
        })
    }

    fn check<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _milestone: &'a Milestone) -> BoxFuture<'a, CheckOutcome> {
        Box::pin(async move {
            self.log.lock().unwrap().push("check");
            CheckOutcome::Failed { tail: "check failed: cargo check (exit 101)\nerror: boom".into() }
        })
    }

    fn verify<'a>(&'a self, _cx: &'a mut StageCx<'_, '_>, _milestone: &'a Milestone) -> BoxFuture<'a, VerifyOutcome> {
        Box::pin(async { VerifyOutcome::Approved { minor: Vec::new() } })
    }

    fn checkpoint<'a>(
        &'a self,
        _cx: &'a mut StageCx<'_, '_>,
        _milestone: &'a Milestone,
        _verify: &'a VerifyOutcome,
    ) -> BoxFuture<'a, Result<CheckpointRecord, String>> {
        Box::pin(async { Err("the check never passes".to_string()) })
    }
}

/// Models that keep efforts (every role at low until set) and count the picks of each role.
struct Recorder {
    base: StaticModels,
    efforts: Mutex<HashMap<Role, Effort>>,
    picks: Mutex<Vec<Role>>,
}

impl Models for Recorder {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.picks.lock().unwrap().push(role);
        self.base.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.base.report(key, err);
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.base.price(key, usage)
    }

    fn set_override(&self, _role: Role, _key: Option<ModelKey>) -> Result<(), String> {
        Ok(())
    }

    fn current(&self, _role: Role) -> Option<ModelKey> {
        Some(StaticModels::key())
    }

    fn set_effort(&self, role: Role, effort: Option<Effort>) -> Result<(), String> {
        let mut list = self.efforts.lock().unwrap();
        match effort {
            Some(effort) => list.insert(role, effort),
            None => list.remove(&role),
        };
        Ok(())
    }

    fn effort(&self, role: Role) -> Option<Effort> {
        Some(self.efforts.lock().unwrap().get(&role).copied().unwrap_or(Effort::Low))
    }
}

type Caught = std::thread::Result<Outcome>;

/// One turn that runs the driver over `Red`, as the kernel pipeline does, with the gate's run begun.
struct Job {
    stages: Arc<Red>,
    out: Arc<Mutex<Option<Caught>>>,
}

impl Pipeline for Job {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            if let Some(gate) = t.get::<ModelGate>() {
                gate.begin_run();
            }
            let start = KernelState::new(&t.session().0, Size::Medium);
            let caught = AssertUnwindSafe(drive(self.stages.as_ref(), t, "fix the bug", Some(start))).catch_unwind().await;
            *self.out.lock().unwrap() = Some(caught);
            Ok(())
        })
    }
}

/// What a run of the driver over a red check left behind.
struct Ran {
    outcome: Outcome,
    events: Vec<Event>,
    calls: Vec<&'static str>,
    /// Requests the provider received.
    requests: usize,
    /// Picks the models saw for the orchestrator role.
    lead_picks: usize,
}

/// Runs the driver until it ends with a red check after one round each, the ladder `escalate` ("on" or "off"), two implementor models.
async fn run_red(escalate: &str) -> Ran {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let mut prepared = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    let workflow = &mut prepared.settings.workflow;
    workflow.kernel.enabled = true;
    workflow.kernel.check_rounds = 1;
    workflow.kernel.escalate = escalate.to_string();
    workflow.roles.implementor = vec![
        ModelRef { provider: "scripted".into(), model: "scripted-1".into() },
        ModelRef { provider: "other".into(), model: "two".into() },
    ];
    let script = ScriptedProvider::new(vec![text_reply("try the other approach")]);
    let models = Arc::new(Recorder {
        base: StaticModels::new(Arc::new(script.clone())),
        efforts: Mutex::new(HashMap::new()),
        picks: Mutex::new(Vec::new()),
    });
    let stages = Arc::new(Red::default());
    let out = Arc::new(Mutex::new(None));
    let job = Arc::new(Job { stages: stages.clone(), out: out.clone() });
    let seen = models.clone();
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            b.models(seen);
            b.tools(Arc::new(EchoTools));
            b.pipeline(job);
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let outcome = match out.lock().unwrap().take().expect("the job ran") {
        Ok(outcome) => outcome,
        Err(panic) => std::panic::resume_unwind(panic),
    };
    let lead_picks = models.picks.lock().unwrap().iter().filter(|r| **r == Role::Orchestrator).count();
    Ran { outcome, events, calls: stages.calls(), requests: script.requests().len(), lead_picks }
}

/// The text of every `escalate` status note, in order.
fn notes(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::StatusNote { key, text } if key == "escalate" => Some(text.to_lowercase()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn consult_is_the_only_lead_call() {
    let ran = run_red("on").await;
    assert_eq!(ran.requests, 1, "one request across the whole ladder");
    assert_eq!(ran.lead_picks, 1, "one pick of the orchestrator role across the whole ladder");
    assert_eq!(ran.calls, ["work", "check", "work", "check", "work", "check", "work", "check"], "each rung sent the work back");
    assert_eq!(ran.outcome, Outcome::Paused(PauseReason::Failure), "the fourth rung pauses and asks");
}

#[test]
fn bounded_questions_avoid_the_lead_scan() {
    let read = |name: &str| std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/kernel").join(name)).unwrap();
    for name in ["loop_guard.rs", "verify.rs"] {
        assert!(!read(name).contains("Role::Orchestrator"), "{name} names the lead");
    }
    let text = read("escalate.rs");
    let start = text.find("fn consult").expect("a consult function");
    let end = text[start..].find("\n}\n").map_or(text.len(), |at| start + at + 3);
    let outside = format!("{}{}", &text[..start], &text[end..]);
    assert!(!outside.contains("Role::Orchestrator"), "escalate.rs names the lead outside `consult`");
}

#[tokio::test]
async fn off_gives_the_old_pause() {
    let ran = run_red("off").await;
    assert_eq!(ran.outcome, Outcome::Paused(PauseReason::CheckFailed), "the round limit pauses as before");
    assert_eq!(ran.calls, ["work", "check"], "no other action sent the work back");
    assert_eq!(ran.requests, 0);
    assert!(notes(&ran.events).is_empty(), "{:?}", ran.events);
}

#[tokio::test]
async fn status_note_per_action() {
    let ran = run_red("on").await;
    let said = notes(&ran.events);
    assert_eq!(said.len(), 4, "one note per action: {said:?}");
    for (text, rung) in said.iter().zip(["effort", "consult", "switch", "pause"]) {
        assert!(text.contains(rung), "the note names the {rung} rung: {text}");
    }
}
