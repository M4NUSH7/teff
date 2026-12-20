//! A per-turn plan before the first change, with deterministic depth and optional local advice.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Settings;
use crate::engine::EngineBuilder;
use crate::facts::Facts;
use crate::index::CodeIndex;
use crate::protocol::{AgentId, Role, SessionId, ToolStatus};
use crate::session::Prepared;
use crate::tool::{Action, ToolCx, ToolDef};

mod check;
mod depth;
mod mutating;
mod rule;
mod tool;

pub use mutating::read_only_command;
pub use rule::{RuleCx, named_paths, rule_depth, rule_score};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Depth {
    Line,
    Steps,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Need {
    Question,
    SmallEdit,
    Feature,
    Fix,
}

impl Need {
    pub fn depth(self) -> Depth {
        match self {
            Self::Question | Self::SmallEdit => Depth::Line,
            Self::Feature | Self::Fix => Depth::Steps,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Question => "question",
            Self::SmallEdit => "small edit",
            Self::Feature => "feature",
            Self::Fix => "fix",
        }
    }
}

#[derive(Clone, Debug)]
pub struct DepthAnswer {
    pub need: Option<Need>,
    pub p: Option<f32>,
    pub checkpoint: String,
    pub cached: bool,
}
pub trait DepthOracle: Send + Sync {
    fn classify(&self, card: &str) -> DepthAnswer;
    fn ready(&self) -> bool {
        true
    }
    fn warm(&self) {}
}
pub trait McpReadOnly: Send + Sync {
    fn read_only(&self, server: &str, tool: &str) -> Option<bool>;
}
pub trait TasksExt: Send + Sync {
    fn schema(&self) -> Value;
    fn validate(&self, tasks: &Value) -> Result<u32, String>;
}

pub const NEEDS_PLAN_QUESTION: &str = "What does this request ask for?";
pub const NEEDS_PLAN_OPTIONS: [&str; 4] = [
    "question: asks for information or an explanation, no file changes",
    "small edit: one small change to one or two files",
    "feature: adds new behaviour across several steps or files",
    "fix: corrects a bug or a failing check",
];
// [SOT:judge:request-type-min-p] Below this probability the request-type answer is ignored and the rule score decides.
pub const REQUEST_TYPE_MIN_P: f32 = 0.65;

pub fn needs_plan_card(prompt: &str, named: &[String]) -> String {
    let mut text: String = prompt.chars().take(1600).collect();
    if prompt.chars().count() > 1600 {
        if let Some(at) = text.rfind(char::is_whitespace) {
            text.truncate(at);
        } else {
            text.clear();
        }
        text.push('…');
    }
    let mut card = format!("prompt: {text}");
    if !named.is_empty() {
        card.push_str(&format!(
            "\nfiles: {}",
            named
                .iter()
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    card
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DepthSource {
    Judge,
    Rule,
}
#[derive(Clone, Debug)]
pub struct RuleScore {
    pub score: f32,
    pub files: f32,
    pub lines: f32,
    pub importers: f32,
    pub new_dependency: f32,
    pub risk_path: f32,
    pub prior_failure: f32,
    pub named: Vec<String>,
}
#[derive(Clone, Debug)]
pub struct DepthDecision {
    pub depth: Depth,
    pub source: DepthSource,
    pub rule: RuleScore,
    pub judge: Option<DepthAnswer>,
    pub waited_ms: u64,
}
#[derive(Clone, Debug)]
pub struct StatedPlan {
    pub summary: String,
    pub steps: Vec<String>,
    pub tasks: Option<Value>,
    pub task_count: u32,
    pub revision: u32,
}
impl StatedPlan {
    pub fn depth(&self) -> Depth {
        if self.steps.len() >= 2 || self.task_count >= 1 {
            Depth::Steps
        } else {
            Depth::Line
        }
    }
}

type TurnKey = (SessionId, u32);
type PlanKey = (SessionId, u32, Option<AgentId>);
#[derive(Default)]
struct State {
    decisions: HashMap<TurnKey, DepthDecision>,
    plans: HashMap<PlanKey, StatedPlan>,
    plan_calls: HashMap<PlanKey, u8>,
    changed: HashSet<PlanKey>,
    revise: HashSet<PlanKey>,
    gate_rounds: HashSet<TurnKey>,
}

pub struct PlanGate {
    settings: Arc<Settings>,
    facts: Arc<Facts>,
    db: Arc<teff_store::Db>,
    index: Option<Arc<CodeIndex>>,
    root: PathBuf,
    home: PathBuf,
    oracle: RwLock<Option<Arc<dyn DepthOracle>>>,
    mcp: RwLock<Option<Arc<dyn McpReadOnly>>>,
    tasks: RwLock<Option<Arc<dyn TasksExt>>>,
    state: Mutex<State>,
    deciding: tokio::sync::Mutex<()>,
}

impl PlanGate {
    // [SOT:plan:gate-round] Track turns whose plans are awaiting the gate.
    pub(crate) fn set_gate_round(&self, session: &SessionId, turn: u32, on: bool) {
        let key = (session.clone(), turn);
        let mut state = self.state();
        if on {
            state.gate_rounds.insert(key);
        } else {
            state.gate_rounds.remove(&key);
        }
    }

    pub(crate) fn in_gate_round(&self, session: &SessionId, turn: u32) -> bool {
        self.state().gate_rounds.contains(&(session.clone(), turn))
    }

    pub(crate) fn after_call(&self, tool: &ToolDef, actions: &[Action], cx: &ToolCx, status: ToolStatus) {
        if self.is_mutating(tool, actions) {
            let key = (cx.session.clone(), cx.turn, cx.agent.clone());
            let mut state = self.state();
            state.plan_calls.remove(&key);
            if status == ToolStatus::Ok {
                state.changed.insert(key);
            }
        }
    }
    pub fn set_depth_oracle(&self, o: Arc<dyn DepthOracle>) {
        o.warm();
        *self.oracle.write().unwrap_or_else(|p| p.into_inner()) = Some(o);
    }
    pub fn set_mcp_read_only(&self, m: Arc<dyn McpReadOnly>) {
        *self.mcp.write().unwrap_or_else(|p| p.into_inner()) = Some(m);
    }
    pub fn set_tasks_ext(&self, t: Arc<dyn TasksExt>) {
        *self.tasks.write().unwrap_or_else(|p| p.into_inner()) = Some(t);
    }
    /// Lets the agent's next `plan` call through the repeat limits (fill rounds and re-plans).
    pub fn allow_revision(&self, session: &SessionId, turn: u32, agent: Option<AgentId>) {
        self.state().revise.insert((session.clone(), turn, agent));
    }
    pub fn enforced(&self, role: Role) -> bool {
        let p = &self.settings.config.plan;
        p.enforce
            && match role {
                Role::Orchestrator => p.roles.orchestrator,
                Role::Implementor => p.roles.implementor,
                Role::Worker => p.roles.worker,
                Role::Reviewer => p.roles.reviewer,
                Role::Utility => p.roles.utility,
            }
    }
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
    pub fn decision(&self, session: &SessionId, turn: u32) -> Option<DepthDecision> {
        self.state()
            .decisions
            .get(&(session.clone(), turn))
            .cloned()
    }
    pub fn current(
        &self,
        session: &SessionId,
        turn: u32,
        agent: Option<&AgentId>,
    ) -> Option<StatedPlan> {
        self.state()
            .plans
            .get(&(session.clone(), turn, agent.cloned()))
            .cloned()
    }
}

pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let (Some(db), Some(facts)) = (b.db().cloned(), b.facts().cloned()) else {
        return;
    };
    let gate = Arc::new(PlanGate {
        settings: Arc::new(p.settings.clone()),
        facts,
        db,
        index: b.index().cloned(),
        root: p.project.root.clone(),
        home: p.home.root().to_path_buf(),
        oracle: RwLock::new(None),
        mcp: RwLock::new(None),
        tasks: RwLock::new(None),
        state: Mutex::new(State::default()),
        deciding: tokio::sync::Mutex::new(()),
    });
    b.write_check(gate.clone());
    b.turn_part(gate.clone());
    b.tools(Arc::new(tool::PlanTools(gate.clone())));
    b.put(gate);
}
