//! Shared setup for the `workflow_*` tests: a scripted judge, role-recording models, plan calls.

#![allow(dead_code)]

use std::path::Path;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use teff_core::engine::EngineBuilder;
use teff_core::gate::{DecisionSink, GateBridge};
use teff_core::models::{ModelChoice, Models, PickError, Picked};
use teff_core::protocol::{Event, FrontEnd, Role};
use teff_core::session::{Approvals, SessionHandle, SessionOptions, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Answer, Card, Decoded, Question};
use teff_provider::fallback::ModelKey;
use teff_provider::{ProviderError, StreamEvent, Usage};

/// `StaticModels` that remembers which role asked for a model.
pub struct Rec {
    inner: StaticModels,
    pub picks: Mutex<Vec<Role>>,
    pub choices: Vec<ModelChoice>,
}

impl Rec {
    pub fn new(provider: ScriptedProvider, choices: Vec<ModelChoice>) -> Arc<Self> {
        Arc::new(Rec { inner: StaticModels::new(Arc::new(provider)), picks: Mutex::new(Vec::new()), choices })
    }

    pub fn roles(&self) -> Vec<Role> {
        self.picks.lock().unwrap().clone()
    }
}

impl Models for Rec {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.picks.lock().unwrap().push(role);
        self.inner.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err);
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }

    fn choices(&self) -> Vec<ModelChoice> {
        self.choices.clone()
    }
}

pub fn noul(p: f32, yes: bool) -> Answer {
    Answer { probabilities: vec![p], decoded: Decoded::Noul(yes), checkpoint: "fixture".into(), cached: false }
}

pub fn choice(i: usize) -> Answer {
    Answer { probabilities: vec![0.9], decoded: Decoded::Choice(i), checkpoint: "fixture".into(), cached: false }
}

pub fn score(level: usize) -> Answer {
    Answer { probabilities: vec![0.9], decoded: Decoded::Score(level), checkpoint: "fixture".into(), cached: false }
}

pub fn unsure() -> Answer {
    teff_gate::ask::unknown(0)
}

pub type Ask = Arc<dyn Fn(Use, &Card, &[Question]) -> Answer + Send + Sync>;

/// Every question of a use gets the one answer `f` gives.
pub fn asker(f: Ask) -> impl FnOnce(Arc<DecisionSink>) -> Asker {
    move |sink| {
        Asker::scripted(Arc::new(move |use_, card, qs| qs.iter().map(|_| f(use_, card, qs)).collect())).with_sink(sink)
    }
}

/// The project's `config.toml` (judge off, auto mode) and optional `workflow.json`.
pub fn configure(home: &Path, enforce: bool, config_extra: &str, workflow: Option<Value>) {
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        format!("[plan]\nenforce={enforce}\n[permissions]\nmode='auto'\nask=[]\n{config_extra}"),
    )
    .unwrap();
    if let Some(w) = workflow {
        std::fs::write(home.join("workflow.json"), w.to_string()).unwrap();
    }
}

pub struct Opened {
    pub front: FrontEnd,
    pub handle: SessionHandle,
    pub models: Arc<Rec>,
}

/// Opens a session whose gate asks `ask` and whose models record the roles picked.
pub fn open(
    home: &Path,
    root: &Path,
    script: ScriptedProvider,
    ask: Ask,
    choices: Vec<ModelChoice>,
    approvals: Approvals,
    extra: impl FnOnce(&mut EngineBuilder) + Send + 'static,
) -> Opened {
    let prepared = prepare_in(teff_store::TeffHome::at(home), root).unwrap();
    let models = Rec::new(script, choices);
    let (settings, root, folder) =
        (Arc::new(prepared.settings.clone()), prepared.project.root.clone(), prepared.folder.clone());
    let m = models.clone();
    let options = SessionOptions {
        approvals,
        builder: Some(Box::new(move |b: &mut EngineBuilder| {
            let db = b.db().unwrap().clone();
            let sink = Arc::new(DecisionSink::new(db.clone()));
            let gate = GateBridge::new(
                Arc::new(asker(ask)(sink.clone())),
                db,
                b.index().cloned(),
                b.get(),
                settings,
                root,
                folder,
                sink,
                b.facts().unwrap().clone(),
            );
            b.put(Arc::new(gate));
            b.models(m);
            // These tests are about the default runner; the subagent runner has its own tests.
            if let Some(state) = b.get::<teff_core::workflow::WorkflowState>() {
                state.set_runner(Arc::new(teff_core::workflow::DefaultRunner::default()));
            }
            extra(b);
        })),
        ..Default::default()
    };
    let (front, handle) = teff_core::session::open(prepared, options).unwrap();
    Opened { front, handle, models }
}

/// A task as the `plan` tool takes it.
pub fn task(id: &str, write_set: &[&str]) -> Value {
    json!({
        "id": id, "title": format!("task {id}"), "steps": ["make the change"],
        "write_set": write_set, "verification": ["echo verify"],
        "requirements": ["it works"], "files": [], "est_lines": 20
    })
}

/// The model response that calls `plan` with these tasks.
pub fn plan_call(call: &str, summary: &str, tasks: Vec<Value>) -> Vec<StreamEvent> {
    tool_reply("", &[(call, "plan", json!({"summary": summary, "tasks": tasks}))])
}

pub fn done(text: &str) -> Vec<StreamEvent> {
    text_reply(text)
}

/// Gate answers by use: needs-plan choice, plan coverage/scope and review requirement
/// probabilities. Everything else is unsure.
pub fn standard(need: usize, p: f32) -> Ask {
    Arc::new(move |use_, _, _| match use_ {
        Use::NeedsPlan => choice(need),
        Use::Coverage | Use::Scope | Use::Requirement => noul(p, true),
        _ => unsure(),
    })
}

pub fn errors(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Error { message } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

pub fn texts(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

pub fn routed(events: &[Event]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Status { verb, target, task: Some(t), .. } if verb == "routed" => Some((t.0.clone(), target.clone())),
            _ => None,
        })
        .collect()
}

/// Writes one global agent file.
pub fn write_agent(home: &Path, file: &str, text: &str) {
    let dir = home.join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file), text).unwrap();
}
