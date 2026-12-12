//! A model chosen during a run waits for the next checkpoint; every other call goes to the models underneath.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use teff_provider::cache::CacheMode;
use teff_provider::fallback::ModelKey;
use teff_provider::{Effort, ModelEntry, ProviderError, Usage};

use crate::config::Settings;
use crate::config::cache::CachePolicy;
use crate::engine::{Shared, TurnIo};
use crate::models::{AgentModels, ModelChoice, Models, PickError, Picked};
use crate::protocol::{Event, Role};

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
    state: Mutex<State>,
}

/// Whether a run is active and the choices waiting for its next checkpoint.
#[derive(Default)]
struct State {
    running: bool,
    pending: HashMap<Role, ModelKey>,
}

impl ModelGate {
    pub fn new(inner: Arc<dyn Models>) -> ModelGate {
        ModelGate { inner, state: Mutex::default() }
    }

    /// Marks a kernel run as active: `set_override` now waits for `apply_pending`.
    pub fn begin_run(&self) {
        self.state().running = true;
    }

    /// Marks the run as over and applies what waited.
    pub fn end_run(&self) {
        let mut state = self.state();
        state.running = false;
        self.drain(&mut state);
    }

    /// Queues a choice for the next checkpoint; `Err` when no run is active.
    pub fn set_pending(&self, role: Role, key: ModelKey) -> Result<(), String> {
        let mut state = self.state();
        if !state.running {
            return Err("no run is active".into());
        }
        state.pending.insert(role, key);
        Ok(())
    }

    /// Applies a choice at once, for a model the run cannot continue without.
    pub fn force(&self, role: Role, key: ModelKey) -> Result<Applied, String> {
        let mut state = self.state();
        let applied = self.switch(role, key)?;
        state.pending.remove(&role);
        Ok(applied)
    }

    /// Sets every queued choice on the models underneath, one `Applied` each.
    pub fn apply_pending(&self) -> Vec<Applied> {
        self.drain(&mut self.state())
    }

    /// The model waiting for the next checkpoint, if any.
    pub fn pending(&self, role: Role) -> Option<ModelKey> {
        self.state().pending.get(&role).cloned()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn switch(&self, role: Role, key: ModelKey) -> Result<Applied, String> {
        let from = self.inner.current(role);
        self.inner.set_override(role, Some(key.clone()))?;
        Ok(Applied { role, from, to: key })
    }

    /// A choice the models underneath refuse is dropped.
    fn drain(&self, state: &mut State) -> Vec<Applied> {
        std::mem::take(&mut state.pending).into_iter().filter_map(|(role, key)| self.switch(role, key).ok()).collect()
    }
}

/// The boundary's call at a checkpoint: true when a waiting choice changed a model there.
pub async fn apply_pending(shared: &Shared, io: &TurnIo) -> bool {
    let Some(gate) = shared.get::<ModelGate>() else {
        return false;
    };
    let applied = gate.apply_pending();
    for Applied { role, from, to } in &applied {
        let was = from.as_ref().map_or_else(|| "none".to_string(), ToString::to_string);
        let text = format!("model for {role:?} changes to {to} (was {was})");
        io.emit(Event::StatusNote { key: "model".into(), text }).await;
    }
    !applied.is_empty()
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
        let mut state = self.state();
        match key {
            Some(key) if state.running => {
                state.pending.insert(role, key);
                Ok(())
            }
            key => {
                state.pending.remove(&role);
                self.inner.set_override(role, key)
            }
        }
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
