//! Planned turns: plan, gate, route each task to the worker or implementor, run, review, record.
//! Also the `/workflow` and `/workflow-global` menus.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, RwLock};

use futures_util::future::BoxFuture;
use serde_json::Value;
use teff_gate::GateResult;
use teff_gate::plan::{Plan, TaskPlan};

use crate::context::{DynamicSection, TurnInfo, TurnPart};
use crate::engine::{EngineBuilder, Turn, WriteCheck};
use crate::protocol::{Role, SessionId};
use crate::session::Prepared;
use crate::tool::{Action, ToolCx};

mod difficulty;
mod direct;
mod menu;
mod pipeline;
mod plan_tool;
mod route;
mod runner;
mod store;
pub mod artifacts;
pub mod files_cmd;
pub mod reload;
pub mod show_cmd;
pub mod stages;
pub mod waves;

pub use difficulty::{DifficultyCx, Signals, confidence, judge_difficulty, static_difficulty};
pub use direct::DirectTurns;
pub use menu::{WorkflowCommand, reachable};
pub use pipeline::WorkflowPipeline;
pub use plan_tool::{Tasks, parse_tasks};
pub use route::route;
pub use runner::DefaultRunner;

/// The refusal a write gets while the gate has not passed the plan.
pub const PLAN_PENDING: &str = "plan not approved by the gate yet: change nothing now; state the plan with the plan tool and end your reply, the gate checks it when you stop";
/// The Gate section line of a turn that is waiting for its plan.
pub const PLAN_REQUIRED: &str =
    "plan required: call the plan tool, then stop; edits are refused until the gate passes";

/// A task with commands and either no write set or no steps has no writer: the harness runs the commands.
pub(crate) fn commands_only(task: &TaskPlan) -> bool {
    !task.commands.is_empty() && (task.write_set.is_empty() || task.steps.is_empty())
}

/// The failed run's own error line, else the end of its output.
pub(crate) fn failure_detail(run: &teff_gate::evidence::CheckRun) -> String {
    let own = run.first_error.as_deref().map(str::trim).filter(|e| !e.is_empty() && *e != crate::gate::runner::NO_DETAIL);
    let tail = run.tail.trim();
    own.or(Some(tail).filter(|t| !t.is_empty())).or(run.first_error.as_deref()).unwrap_or("exited unsuccessfully").to_string()
}

/// A task with the role it was routed to.
#[derive(Clone, Debug)]
pub struct RoutedTask {
    pub task: TaskPlan,
    /// `Worker` or `Implementor`.
    pub role: Role,
    pub difficulty: f32,
    pub confidence: f32,
    pub attempt: u32,
    /// Review issues from the failed attempt.
    pub fix: Option<Vec<String>>,
}

#[derive(Clone, Debug)]
pub struct TaskReport {
    pub ok: bool,
    pub summary: String,
    pub changed: Vec<String>,
    pub review: Option<ReviewVerdict>,
    pub gate: Option<GateResult>,
    /// Verification commands that failed on an approved early task; they run again after the last task.
    pub deferred: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ReviewVerdict {
    pub approved: bool,
    pub issues: Vec<Issue>,
}

#[derive(Clone, Debug)]
pub struct Issue {
    /// `blocker`, `major` or `minor`.
    pub severity: String,
    /// `file:line`.
    pub location: String,
    pub text: String,
}

/// What a wave's reviewer is asked: the wave diff since its base, each task's spec and the gate results.
#[derive(Clone, Debug)]
pub struct WaveBrief {
    pub wave: String,
    pub base_sha: String,
    pub files: Vec<String>,
    pub tasks: Vec<TaskPlan>,
    pub gate: Vec<String>,
}

/// Runs one routed task; `05-workflow/02-subagents` installs its own.
pub trait TaskRunner: Send + Sync {
    fn run<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        plan: &'a Plan,
        task: &'a RoutedTask,
    ) -> BoxFuture<'a, TaskReport>;

    /// Whether `run_shared` may run several tasks of a wave at once.
    fn concurrent(&self) -> bool {
        false
    }

    /// `run` over a shared turn, for tasks side by side; only a runner that is `concurrent` has it.
    fn run_shared<'a>(&'a self, _t: &'a Turn<'_>, _plan: &'a Plan, _task: &'a RoutedTask) -> BoxFuture<'a, TaskReport> {
        Box::pin(async {
            TaskReport { ok: false, summary: "this runner cannot run tasks side by side".into(), changed: Vec::new(), review: None, gate: None, deferred: Vec::new() }
        })
    }

    /// The issues one reviewer finds in a wave; `None` when the runner has no reviewer.
    fn review_wave<'a>(&'a self, _t: &'a Turn<'_>, _brief: &'a WaveBrief) -> BoxFuture<'a, Option<Result<Vec<Issue>, String>>> {
        Box::pin(async { None })
    }
}

/// Branch, commit and push around the plan; `05-workflow/03-git` installs one.
pub trait GitFlow: Send + Sync {
    /// `Err` stops the plan.
    fn plan_start<'a>(&'a self, t: &'a mut Turn<'_>, plan: &'a Plan) -> BoxFuture<'a, Result<(), String>>;
    fn task_done<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        plan: &'a Plan,
        task: &'a RoutedTask,
        r: &'a TaskReport,
    ) -> BoxFuture<'a, ()>;
    fn plan_done<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        plan: &'a Plan,
        reports: &'a [TaskReport],
    ) -> BoxFuture<'a, ()>;
}

/// Where the plan's understanding goes; `06-memory-skills/01-memory` installs one.
pub trait Understanding: Send + Sync {
    fn set(&self, session: &SessionId, text: &str);
}

pub struct UnderstandingSlot(pub Arc<dyn Understanding>);

/// The runner, the git flow and the turns whose plan the gate has not passed yet.
#[derive(Default)]
pub struct WorkflowState {
    runner: RwLock<Option<Arc<dyn TaskRunner>>>,
    git: RwLock<Option<Arc<dyn GitFlow>>>,
    pending: Mutex<HashSet<(SessionId, u32)>>,
}

impl WorkflowState {
    pub fn set_runner(&self, r: Arc<dyn TaskRunner>) {
        *self.runner.write().unwrap_or_else(|p| p.into_inner()) = Some(r);
    }

    pub fn set_git(&self, g: Arc<dyn GitFlow>) {
        *self.git.write().unwrap_or_else(|p| p.into_inner()) = Some(g);
    }

    pub(crate) fn runner(&self) -> Option<Arc<dyn TaskRunner>> {
        self.runner.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub(crate) fn git(&self) -> Option<Arc<dyn GitFlow>> {
        self.git.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub(crate) fn set_pending(&self, session: &SessionId, turn: u32, on: bool) {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        if on {
            pending.insert((session.clone(), turn));
        } else {
            pending.remove(&(session.clone(), turn));
        }
    }

    /// True while the turn waits for a plan the gate passes.
    pub fn is_pending(&self, session: &SessionId, turn: u32) -> bool {
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(&(session.clone(), turn))
    }
}

impl WriteCheck for WorkflowState {
    fn check<'a>(
        &'a self,
        _tool: &'a str,
        _input: &'a Value,
        _actions: &'a [Action],
        cx: &'a ToolCx,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if cx.agent.is_none() && self.is_pending(&cx.session, cx.turn) {
                return Err(PLAN_PENDING.into());
            }
            Ok(())
        })
    }
}

impl TurnPart for WorkflowState {
    fn section(&self) -> DynamicSection {
        DynamicSection::Gate
    }

    fn render<'a>(&'a self, t: &'a TurnInfo) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            (!t.write_set && self.is_pending(&t.session, t.turn)).then(|| PLAN_REQUIRED.to_string())
        })
    }
}

/// Wiring: the task list on the `plan` tool, the pending-plan check, the pipeline and the
/// `/workflow` commands.
pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let state = Arc::new(WorkflowState::default());
    if let Some(gate) = b.get::<crate::plan_gate::PlanGate>() {
        gate.set_tasks_ext(Arc::new(Tasks));
    }
    b.write_check(state.clone());
    b.turn_part(state.clone());
    b.pipeline(Arc::new(WorkflowPipeline));
    b.put(Arc::new(waves::view::WaveBoard::default()));
    b.put(Arc::new(reload::ReloadState::new(p.home.clone(), p.project.clone())));
    if let Some(registry) = b.get::<crate::commands::Registry>() {
        registry.register(Arc::new(WorkflowCommand::project(p.home.clone(), p.launch.clone())));
        registry.register(Arc::new(WorkflowCommand::global(p.home.clone(), p.launch.clone())));
    }
    b.put(state);
}
