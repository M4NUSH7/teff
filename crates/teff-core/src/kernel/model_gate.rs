//! A model chosen during a run waits for the next checkpoint; every other call goes to the models underneath.

use std::sync::Arc;

use teff_provider::cache::CacheMode;
use teff_provider::fallback::ModelKey;
use teff_provider::{Effort, ModelEntry, ProviderError, Usage};

use crate::config::Settings;
use crate::config::cache::CachePolicy;
use crate::engine::{Shared, TurnIo};
use crate::models::{AgentModels, ModelChoice, Models, PickError, Picked};
use crate::protocol::Role;

/// One model change a checkpoint applied or a `force` made at once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Applied {
    pub role: Role,
    /// The model in force before the change; `None` when the role had none.
    pub from: Option<ModelKey>,
    pub to: ModelKey,
}

// [SOT:kernel:model-gate] `ModelGate` wraps the session's models: a choice made during a run waits for a checkpoint.
pub struct ModelGate {
    inner: Arc<dyn Models>,
}

impl ModelGate {
    pub fn new(inner: Arc<dyn Models>) -> ModelGate {
        ModelGate { inner }
    }

    /// Marks a kernel run as active: `set_override` now waits for `apply_pending`.
    pub fn begin_run(&self) {}

    /// Marks the run as over and applies what waited.
    pub fn end_run(&self) {}

    /// Queues a choice for the next checkpoint; `Err` when no run is active.
    pub fn set_pending(&self, _role: Role, _key: ModelKey) -> Result<(), String> {
        unimplemented!("46-06: ModelGate::set_pending")
    }

    /// Applies a choice at once, for a model the run cannot continue without.
    pub fn force(&self, _role: Role, _key: ModelKey) -> Result<Applied, String> {
        unimplemented!("46-06: ModelGate::force")
    }

    /// Sets every queued choice on the models underneath, one `Applied` each.
    pub fn apply_pending(&self) -> Vec<Applied> {
        Vec::new()
    }

    /// The model waiting for the next checkpoint, if any.
    pub fn pending(&self, _role: Role) -> Option<ModelKey> {
        unimplemented!("46-06: ModelGate::pending")
    }
}

/// The boundary's call at a checkpoint: true when a waiting choice changed a model there.
pub async fn apply_pending(shared: &Shared, _io: &TurnIo) -> bool {
    shared.get::<ModelGate>().is_some_and(|gate| !gate.apply_pending().is_empty())
}

impl Models for ModelGate {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.inner.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err)
    }

    fn key_in_use(&self, key: &ModelKey) -> Option<String> {
        self.inner.key_in_use(key)
    }

    fn report_used(&self, key: &ModelKey, used: Option<&str>, err: &ProviderError) {
        self.inner.report_used(key, used, err)
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }

    fn set_override(&self, role: Role, key: Option<ModelKey>) -> Result<(), String> {
        self.inner.set_override(role, key)
    }

    fn current(&self, role: Role) -> Option<ModelKey> {
        self.inner.current(role)
    }

    fn current_for(&self, role: Role, agent: &AgentModels) -> Option<ModelKey> {
        self.inner.current_for(role, agent)
    }

    fn pick_avoiding(&self, role: Role, avoid: &ModelKey) -> Result<Picked, PickError> {
        self.inner.pick_avoiding(role, avoid)
    }

    fn reload(&self, settings: Arc<Settings>) {
        self.inner.reload(settings)
    }

    fn set_effort(&self, role: Role, effort: Option<Effort>) -> Result<(), String> {
        self.inner.set_effort(role, effort)
    }

    fn effort(&self, role: Role) -> Option<Effort> {
        self.inner.effort(role)
    }

    fn choices(&self) -> Vec<ModelChoice> {
        self.inner.choices()
    }

    fn picker_choices(&self) -> Vec<ModelChoice> {
        self.inner.picker_choices()
    }

    fn take_picker_notices(&self) -> Vec<String> {
        self.inner.take_picker_notices()
    }

    fn take_notices(&self) -> Vec<String> {
        self.inner.take_notices()
    }

    fn cache_policy(&self, role: Role) -> CachePolicy {
        self.inner.cache_policy(role)
    }

    fn cache_mode(&self, key: &ModelKey, entry: &ModelEntry) -> CacheMode {
        self.inner.cache_mode(key, entry)
    }

    fn is_fallback(&self, role: Role, key: &ModelKey) -> bool {
        self.inner.is_fallback(role, key)
    }
}
