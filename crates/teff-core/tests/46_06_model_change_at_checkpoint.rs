//! 46-06: a model chosen during a kernel run waits for the next checkpoint; effort and every other call pass straight through.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use teff_core::config::cache::CachePolicy;
use teff_core::config::{Config, Instructions, Role as ConfigRole, Settings, TrustState, Workflow};
use teff_core::kernel::model_gate::{Applied, ModelGate};
use teff_core::models::{AgentModels, ModelChoice, Models, PickError, Picked};
use teff_core::protocol::Role;
use teff_core::testing::{ScriptedProvider, StaticModels};
use teff_provider::fallback::ModelKey;
use teff_provider::{Effort, ModelEntry, ProviderError, Usage};

/// Models that keep session overrides and efforts and log the calls the gate must forward.
struct Fake {
    base: StaticModels,
    overrides: Mutex<HashMap<Role, ModelKey>>,
    efforts: Mutex<HashMap<Role, Effort>>,
    log: Mutex<Vec<String>>,
}

impl Fake {
    fn new() -> Fake {
        Fake {
            base: StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))),
            overrides: Mutex::new(HashMap::new()),
            efforts: Mutex::new(HashMap::new()),
            log: Mutex::new(Vec::new()),
        }
    }

    fn note(&self, call: &str) {
        self.log.lock().unwrap().push(call.to_string());
    }

    fn calls(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }
}

impl Models for Fake {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        let mut picked = self.base.pick(role)?;
        if let Some(key) = self.overrides.lock().unwrap().get(&role) {
            picked.key = key.clone();
        }
        Ok(picked)
    }

    fn report(&self, _key: &ModelKey, _err: &ProviderError) {
        self.note("report");
    }

    fn key_in_use(&self, _key: &ModelKey) -> Option<String> {
        self.note("key_in_use");
        Some("k1".into())
    }

    fn report_used(&self, _key: &ModelKey, _used: Option<&str>, _err: &ProviderError) {
        self.note("report_used");
    }

    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        self.note("price");
        Some(1.5)
    }

    fn set_override(&self, role: Role, key: Option<ModelKey>) -> Result<(), String> {
        let mut list = self.overrides.lock().unwrap();
        match key {
            Some(key) => list.insert(role, key),
            None => list.remove(&role),
        };
        Ok(())
    }

    fn current(&self, role: Role) -> Option<ModelKey> {
        Some(self.overrides.lock().unwrap().get(&role).cloned().unwrap_or_else(StaticModels::key))
    }

    fn current_for(&self, _role: Role, _agent: &AgentModels) -> Option<ModelKey> {
        self.note("current_for");
        Some(other("for-agent"))
    }

    fn pick_avoiding(&self, role: Role, _avoid: &ModelKey) -> Result<Picked, PickError> {
        self.note("pick_avoiding");
        self.pick(role)
    }

    fn reload(&self, _settings: Arc<Settings>) {
        self.note("reload");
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
        self.efforts.lock().unwrap().get(&role).copied()
    }

    fn choices(&self) -> Vec<ModelChoice> {
        self.note("choices");
        self.base.choices()
    }

    fn picker_choices(&self) -> Vec<ModelChoice> {
        self.note("picker_choices");
        Vec::new()
    }

    fn take_picker_notices(&self) -> Vec<String> {
        self.note("take_picker_notices");
        vec!["picker".into()]
    }

    fn take_notices(&self) -> Vec<String> {
        self.note("take_notices");
        vec!["notice".into()]
    }

    fn cache_policy(&self, role: Role) -> CachePolicy {
        self.note("cache_policy");
        CachePolicy { min_prefix_tokens: Some(7), ..CachePolicy::builtin(config_role(role)) }
    }

    fn cache_mode(&self, _key: &ModelKey, entry: &ModelEntry) -> teff_provider::cache::CacheMode {
        self.note("cache_mode");
        teff_provider::cache::mode_for(entry, false)
    }

    fn is_fallback(&self, _role: Role, _key: &ModelKey) -> bool {
        self.note("is_fallback");
        true
    }
}

fn config_role(role: Role) -> ConfigRole {
    match role {
        Role::Orchestrator => ConfigRole::Orchestrator,
        Role::Implementor => ConfigRole::Implementor,
        Role::Worker => ConfigRole::Worker,
        Role::Reviewer => ConfigRole::Reviewer,
        Role::Utility => ConfigRole::Utility,
    }
}

fn other(model: &str) -> ModelKey {
    ModelKey { provider: "other".into(), model: model.into() }
}

fn gate() -> (ModelGate, Arc<Fake>) {
    let fake = Arc::new(Fake::new());
    (ModelGate::new(fake.clone()), fake)
}

/// The key `pick` answers for the role through the gate.
fn picked(gate: &ModelGate, role: Role) -> ModelKey {
    gate.pick(role).unwrap().key
}

fn settings() -> Settings {
    Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

#[test]
fn outside_a_run_override_is_immediate() {
    let (gate, _) = gate();
    gate.set_override(Role::Worker, Some(other("two"))).unwrap();
    assert_eq!(picked(&gate, Role::Worker), other("two"));
    assert_eq!(gate.current(Role::Worker), Some(other("two")));
}

#[test]
fn during_a_run_override_waits() {
    let (gate, _) = gate();
    gate.begin_run();
    assert_eq!(gate.set_override(Role::Worker, Some(other("two"))), Ok(()));
    assert_eq!(picked(&gate, Role::Worker), StaticModels::key(), "the model does not change mid-run");
    assert_eq!(gate.current(Role::Worker), Some(StaticModels::key()));
    assert_eq!(gate.pending(Role::Worker), Some(other("two")));
}

#[test]
fn apply_pending_switches_and_reports() {
    let (gate, _) = gate();
    gate.begin_run();
    gate.set_override(Role::Worker, Some(other("two"))).unwrap();
    let applied = gate.apply_pending();
    assert_eq!(applied, vec![Applied { role: Role::Worker, from: Some(StaticModels::key()), to: other("two") }]);
    assert_eq!(picked(&gate, Role::Worker), other("two"));
    assert!(gate.apply_pending().is_empty(), "nothing waits after it was applied");
}

#[test]
fn last_choice_wins() {
    let (gate, _) = gate();
    gate.begin_run();
    gate.set_override(Role::Worker, Some(other("two"))).unwrap();
    gate.set_override(Role::Worker, Some(other("three"))).unwrap();
    assert_eq!(gate.pending(Role::Worker), Some(other("three")));
    let applied = gate.apply_pending();
    assert_eq!(applied.len(), 1, "one change for one role: {applied:?}");
    assert_eq!(applied[0].to, other("three"));
}

#[test]
fn force_is_immediate() {
    let (gate, _) = gate();
    gate.begin_run();
    let applied = gate.force(Role::Worker, other("two")).unwrap();
    assert_eq!(applied, Applied { role: Role::Worker, from: Some(StaticModels::key()), to: other("two") });
    assert_eq!(picked(&gate, Role::Worker), other("two"), "an exhausted model is replaced at once");
    assert_eq!(gate.pending(Role::Worker), None);
}

#[test]
fn effort_is_never_delayed() {
    let (gate, fake) = gate();
    gate.begin_run();
    gate.set_effort(Role::Worker, Some(Effort::High)).unwrap();
    assert_eq!(gate.effort(Role::Worker), Some(Effort::High));
    assert_eq!(fake.effort(Role::Worker), Some(Effort::High), "the models underneath hold it already");
}

#[test]
fn end_run_applies_pending() {
    let (gate, _) = gate();
    gate.begin_run();
    gate.set_override(Role::Worker, Some(other("two"))).unwrap();
    assert_eq!(picked(&gate, Role::Worker), StaticModels::key(), "still the old model during the run");
    gate.end_run();
    assert_eq!(picked(&gate, Role::Worker), other("two"), "in force once the run is over");
    assert_eq!(gate.pending(Role::Worker), None);
}

#[test]
fn set_pending_outside_run_fails() {
    let (gate, _) = gate();
    let err = gate.set_pending(Role::Worker, other("two")).unwrap_err();
    assert!(err.contains("no run is active"), "{err}");
    gate.begin_run();
    assert_eq!(gate.set_pending(Role::Worker, other("two")), Ok(()));
    assert_eq!(gate.pending(Role::Worker), Some(other("two")));
}

#[test]
fn every_trait_method_is_forwarded() {
    let (gate, fake) = gate();
    let key = StaticModels::key();
    let entry = gate.pick(Role::Worker).unwrap().entry;
    gate.report(&key, &ProviderError::RateLimited { reset: None });
    assert_eq!(gate.key_in_use(&key), Some("k1".to_string()));
    gate.report_used(&key, Some("k1"), &ProviderError::RateLimited { reset: None });
    assert_eq!(gate.price(&key, &Usage::default()), Some(1.5));
    let agent = AgentModels { agent: "a".into(), models: Vec::new(), effort: None };
    assert_eq!(gate.current_for(Role::Worker, &agent), Some(other("for-agent")));
    assert_eq!(picked_avoiding(&gate), StaticModels::key());
    gate.reload(Arc::new(settings()));
    assert_eq!(gate.choices().len(), 1);
    assert!(gate.picker_choices().is_empty());
    assert_eq!(gate.take_picker_notices(), ["picker"]);
    assert_eq!(gate.take_notices(), ["notice"]);
    assert_eq!(gate.cache_policy(Role::Worker).min_prefix_tokens, Some(7));
    let _ = gate.cache_mode(&key, &entry);
    assert!(gate.is_fallback(Role::Worker, &key));
    let want = [
        "key_in_use",
        "report",
        "report_used",
        "price",
        "current_for",
        "pick_avoiding",
        "reload",
        "choices",
        "picker_choices",
        "take_picker_notices",
        "take_notices",
        "cache_policy",
        "cache_mode",
        "is_fallback",
    ];
    let mut calls = fake.calls();
    calls.sort();
    let mut want: Vec<String> = want.iter().map(ToString::to_string).collect();
    want.sort();
    assert_eq!(calls, want, "every method reaches the models underneath, once");
}

fn picked_avoiding(gate: &ModelGate) -> ModelKey {
    gate.pick_avoiding(Role::Worker, &other("none")).unwrap().key
}
