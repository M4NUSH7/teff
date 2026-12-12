//! The escalation ladder: effort first, then one consult with the lead, a model switch at the next checkpoint, then a pause.

use serde_json::Value;
use teff_provider::Effort;
use teff_provider::fallback::ModelKey;

use super::driver::StageCx;
use super::model_gate::ModelGate;
use super::types::Finding;
use crate::engine::Turn;
use crate::protocol::Role;

/// The four rungs, in the order a milestone climbs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rung {
    Effort,
    Consult,
    Switch,
    Pause,
}

/// What one failed round asks of the run; `Pause` carries what was tried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Raise(Effort),
    Consult,
    Switch(ModelKey),
    Pause(String),
}

/// What failed: the tail of a red check, or the findings a verify left open.
#[derive(Clone, Copy, Debug)]
pub enum Failed<'a> {
    Check(&'a str),
    Verify(&'a [Finding]),
}

/// Where the Switch rung queues the next model for the next checkpoint; `ModelGate` is the real one.
pub trait SwitchQueue {
    fn queue(&self, role: Role, key: &ModelKey) -> Result<(), String>;
}

impl SwitchQueue for ModelGate {
    fn queue(&self, role: Role, key: &ModelKey) -> Result<(), String> {
        self.set_pending(role, key.clone())
    }
}

/// What the ladder reads at one failed round: the failing role, its effort and models, and where a switch is queued.
pub struct Ctx<'a> {
    pub role: Role,
    pub effort: Option<Effort>,
    /// The model the role runs on now.
    pub current: Option<ModelKey>,
    /// The role's models, first to last.
    pub models: &'a [ModelKey],
    pub queue: &'a dyn SwitchQueue,
}

// [SOT:kernel:escalate] `Ladder`, `Rung` and `Action`: the rung each failed round of a milestone reaches.
/// The rungs one milestone has climbed; it starts again when the milestone passes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ladder {
    pub tried: Vec<Rung>,
}

impl Ladder {
    pub fn new() -> Ladder {
        Ladder::default()
    }

    /// The next rung's action for a failed round; the Switch rung queues its model on `cx.queue`. Arithmetic only: no model call.
    pub fn next(&mut self, _cx: &Ctx<'_>) -> Action {
        unimplemented!("46-05: Ladder::next")
    }

    /// The milestone passed: the next failure starts at the Effort rung.
    pub fn passed(&mut self) {
        unimplemented!("46-05: Ladder::passed")
    }

    /// The state as the kernel turn facts keep it: `{"escalate": {"rung": .., "milestone": ..}}`.
    pub fn facts(&self, _milestone: u32) -> Value {
        unimplemented!("46-05: Ladder::facts")
    }

    /// The ladder `facts` described; a fresh one when the facts are absent or belong to another milestone.
    pub fn from_facts(_facts: &Value, _milestone: u32) -> Ladder {
        unimplemented!("46-05: Ladder::from_facts")
    }
}

/// One request to the lead: the plan step, the failing evidence tail and the last turns; at most 15 lines come back.
pub async fn consult(_t: &mut Turn<'_>, _question: &str) -> Result<String, String> {
    unimplemented!("46-05: consult")
}

/// Called where a round limit pauses the run; `None` keeps that pause, `Some` is what the ladder did instead.
pub async fn on_round_failed(_cx: &mut StageCx<'_, '_>, _failed: Failed<'_>) -> Option<Action> {
    None
}
