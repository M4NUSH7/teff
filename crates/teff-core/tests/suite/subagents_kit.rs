//! Shared setup for the `subagents_*` tests: returns, a gated provider, role-keyed models and
//! an engine with the echo tool, the gate and a scripted judge.

#![allow(dead_code)]

use std::path::Path;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use teff_core::engine::EngineBuilder;
use teff_core::gate::{DecisionSink, GateBridge};
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{Event, FrontEnd, Role};
use teff_core::session::{Approvals, SessionHandle, SessionOptions, prepare_in};
use teff_core::testing::{EchoTools, ScriptedProvider, tool_reply};
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Answer, Card, Decoded, Question};
use teff_provider::fallback::ModelKey;
use teff_provider::{
    Capabilities, ChatRequest, EventStream, ModelEntry, Part, Provider, ProviderError, StreamEvent, Usage, WireFormat,
};
use tokio::sync::Semaphore;

pub type Ask = Arc<dyn Fn(Use, &Card, &[Question]) -> Answer + Send + Sync>;

pub fn explore_ret(summary: &str) -> String {
    json!({"files": ["a.rs"], "snippets": [{"location": "a.rs:1", "text": "fn a()"}], "summary": summary}).to_string()
}

pub fn worker_ret(files: &[&str], summary: &str) -> String {
    json!({"files_changed": files, "check_output": "ok", "summary": summary}).to_string()
}

pub fn reviewer_ret(approved: bool, issues: &[(&str, &str, &str)]) -> String {
    let issues: Vec<Value> = issues
        .iter()
        .map(|(severity, location, text)| json!({"severity": severity, "location": location, "text": text}))
        .collect();
    json!({"approved": approved, "issues": issues}).to_string()
}

/// The orchestrator's response that calls `spawn`.
pub fn spawn_call(call: &str, agents: Vec<Value>) -> Vec<StreamEvent> {
    tool_reply("", &[(call, "spawn", json!({"agents": agents}))])
}

pub fn agent(role: &str, goal: &str) -> Value {
    json!({"role": role, "goal": goal, "context": []})
}

pub fn writer(role: &str, goal: &str, write_set: &[&str]) -> Value {
    json!({"role": role, "goal": goal, "context": [], "write_set": write_set})
}

pub fn has_tool(req: &ChatRequest, name: &str) -> bool {
    req.tools.iter().any(|t| t.name == name)
}

/// The text of every message of a request, one string.
pub fn request_text(req: &ChatRequest) -> String {
    req.messages
        .iter()
        .flat_map(|m| &m.parts)
        .map(|p| match p {
            Part::Text(t) => t.clone(),
            Part::ToolResult { content, .. } => content.clone(),
            Part::ToolCall { args, .. } => args.to_string(),
            _ => String::new(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Holds the requests `hold` selects until a permit is added; the rest go straight through.
#[derive(Clone)]
pub struct Gated {
    pub inner: ScriptedProvider,
    pub gate: Arc<Semaphore>,
    hold: Arc<dyn Fn(&ChatRequest) -> bool + Send + Sync>,
}

impl Gated {
    pub fn new(inner: ScriptedProvider, hold: impl Fn(&ChatRequest) -> bool + Send + Sync + 'static) -> Self {
        Gated { inner, gate: Arc::new(Semaphore::new(0)), hold: Arc::new(hold) }
    }

    /// Holds every request that comes from a subagent: its tool list has no `spawn`.
    pub fn subagents(inner: ScriptedProvider) -> Self {
        Self::new(inner, |req| !has_tool(req, "spawn"))
    }

    pub fn release(&self, n: usize) {
        self.gate.add_permits(n);
    }
}

impl Provider for Gated {
    fn id(&self) -> &str {
        "gated"
    }

    fn stream<'a>(&'a self, req: &'a ChatRequest) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            // The script answers in arrival order; the answer is held, not the arrival.
            let answer = self.inner.stream(req).await;
            if (self.hold)(req) {
                self.gate.acquire().await.expect("the gate stays open").forget();
            }
            answer
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        Box::pin(async { Ok(vec!["gated".to_string()]) })
    }
}

fn entry(id: &str) -> ModelEntry {
    ModelEntry {
        id: id.into(),
        format: WireFormat::ChatCompletions,
        base_url: None,
        context: 100_000,
        max_output: 4096,
        price: None,
        caps: Capabilities { image_input: false, tools: true, parallel_tools: true, reasoning: false, cache_breakpoints: false },
    }
}

/// Models by role: each role has an ordered list; `pick` takes the first, `pick_avoiding` the
/// first that is not the one to avoid. Records every pick.
type RoleLists<K> = Vec<(Role, Vec<(K, Arc<dyn Provider>)>)>;

pub struct Fleet {
    lists: RoleLists<ModelKey>,
    pub picks: Mutex<Vec<(Role, String, bool)>>,
}

pub fn key(model: &str) -> ModelKey {
    ModelKey { provider: "fleet".into(), model: model.into() }
}

impl Fleet {
    /// Every role answers with `provider` as model `m`.
    pub fn single(provider: impl Provider + 'static) -> Arc<Self> {
        let p: Arc<dyn Provider> = Arc::new(provider);
        let lists = [Role::Orchestrator, Role::Implementor, Role::Worker, Role::Reviewer, Role::Utility]
            .into_iter()
            .map(|r| (r, vec![(key("m"), p.clone())]))
            .collect();
        Arc::new(Fleet { lists, picks: Mutex::new(Vec::new()) })
    }

    pub fn with(lists: RoleLists<&str>) -> Arc<Self> {
        let lists = lists
            .into_iter()
            .map(|(r, v)| (r, v.into_iter().map(|(m, p)| (key(m), p)).collect()))
            .collect();
        Arc::new(Fleet { lists, picks: Mutex::new(Vec::new()) })
    }

    fn list(&self, role: Role) -> &[(ModelKey, Arc<dyn Provider>)] {
        self.lists.iter().find(|(r, _)| *r == role).map_or(&[], |(_, v)| v.as_slice())
    }

    fn picked(&self, role: Role, k: &ModelKey, p: &Arc<dyn Provider>, avoided: bool) -> Picked {
        self.picks.lock().unwrap().push((role, k.model.clone(), avoided));
        Picked { provider: p.clone(), key: k.clone(), entry: entry(&k.model), effort: None }
    }

    pub fn models_used(&self, role: Role) -> Vec<String> {
        self.picks.lock().unwrap().iter().filter(|(r, _, _)| *r == role).map(|(_, m, _)| m.clone()).collect()
    }
}

impl Models for Fleet {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        match self.list(role).first() {
            Some((k, p)) => Ok(self.picked(role, k, p, false)),
            None => Err(PickError::NoModel { role, hint: format!("no model for {role:?}") }),
        }
    }

    fn pick_avoiding(&self, role: Role, avoid: &ModelKey) -> Result<Picked, PickError> {
        let list = self.list(role);
        match list.iter().find(|(k, _)| k != avoid).or(list.first()) {
            Some((k, p)) => Ok(self.picked(role, k, p, true)),
            None => Err(PickError::NoModel { role, hint: format!("no model for {role:?}") }),
        }
    }

    fn report(&self, _key: &ModelKey, _err: &ProviderError) {}

    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        None
    }

    fn current(&self, role: Role) -> Option<ModelKey> {
        self.list(role).first().map(|(k, _)| k.clone())
    }
}

pub fn noul(yes: bool) -> Answer {
    Answer { probabilities: vec![0.9], decoded: Decoded::Noul(yes), checkpoint: "fixture".into(), cached: false }
}

pub fn choice(i: usize) -> Answer {
    Answer { probabilities: vec![0.9], decoded: Decoded::Choice(i), checkpoint: "fixture".into(), cached: false }
}

/// A gate that calls every prompt a question, so the turn runs direct, and knows nothing else.
pub fn direct_ask() -> Ask {
    Arc::new(|use_, _, _| if use_ == Use::NeedsPlan { choice(0) } else { unsure() })
}

pub fn unsure() -> Answer {
    teff_gate::ask::unknown(0)
}

/// The project config (judge off, no plan enforcement, permission `mode`) plus `extra`.
pub fn configure(home: &Path, mode: &str, extra: &str, workflow: Option<Value>) {
    std::fs::create_dir_all(home).unwrap();
    std::fs::write(
        home.join("config.toml"),
        format!("[plan]\nenforce=false\n[permissions]\nmode='{mode}'\nask=[]
allow=['spawn(*)','read(*)','search(*)','echo(*)']\n{extra}"),
    )
    .unwrap();
    if let Some(w) = workflow {
        std::fs::write(home.join("workflow.json"), w.to_string()).unwrap();
    }
}

pub struct Opened {
    pub front: FrontEnd,
    pub handle: SessionHandle,
}

/// Opens a session over `models` with the echo tool, and a gate whose scripted judge answers `ask`.
pub fn open(
    home: &Path,
    root: &Path,
    models: Arc<dyn Models>,
    ask: Ask,
    approvals: Approvals,
    extra: impl FnOnce(&mut EngineBuilder) + Send + 'static,
) -> Opened {
    open_with(home, root, models, ask, approvals, |_| {}, extra)
}

/// [`open`] with `tweak` run on the loaded settings before the session starts.
pub fn open_with(
    home: &Path,
    root: &Path,
    models: Arc<dyn Models>,
    ask: Ask,
    approvals: Approvals,
    tweak: impl FnOnce(&mut teff_core::config::Settings),
    extra: impl FnOnce(&mut EngineBuilder) + Send + 'static,
) -> Opened {
    let mut prepared = prepare_in(teff_store::TeffHome::at(home), root).unwrap();
    tweak(&mut prepared.settings);
    let (settings, root, folder) =
        (Arc::new(prepared.settings.clone()), prepared.project.root.clone(), prepared.folder.clone());
    let options = SessionOptions {
        approvals,
        builder: Some(Box::new(move |b: &mut EngineBuilder| {
            let db = b.db().unwrap().clone();
            let sink = Arc::new(DecisionSink::new(db.clone()));
            let asker = Asker::scripted(Arc::new(move |u, c, qs| qs.iter().map(|_| ask(u, c, qs)).collect()))
                .with_sink(sink.clone());
            let gate = GateBridge::new(
                Arc::new(asker),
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
            b.models(models);
            b.tools(Arc::new(EchoTools));
            extra(b);
        })),
        ..Default::default()
    };
    let (front, handle) = teff_core::session::open(prepared, options).unwrap();
    Opened { front, handle }
}

/// Every lifecycle event of the list as `kind agent`, in order.
pub fn lifecycle(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::SubagentQueued { agent, .. } => Some(format!("queued {}", agent.0)),
            Event::SubagentStarted { agent, .. } => Some(format!("started {}", agent.0)),
            Event::SubagentStopped { agent, .. } => Some(format!("stopped {}", agent.0)),
            _ => None,
        })
        .collect()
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

/// Rows of a query as strings (`NULL` for null).
pub fn rows(db: &teff_store::Db, sql: &'static str) -> Vec<Vec<String>> {
    use rusqlite::types::ValueRef;
    db.read(|c| {
        let mut query = c.prepare(sql)?;
        let n = query.column_count();
        let cells = |r: &rusqlite::Row<'_>| {
            (0..n)
                .map(|i| {
                    Ok(match r.get_ref(i)? {
                        ValueRef::Null => "NULL".to_string(),
                        ValueRef::Integer(v) => v.to_string(),
                        ValueRef::Real(v) => v.to_string(),
                        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
                        ValueRef::Blob(_) => "blob".to_string(),
                    })
                })
                .collect::<Result<Vec<_>, rusqlite::Error>>()
        };
        Ok(query.query_map([], cells)?.collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

/// The requests whose first message is a brief, that is, a subagent's.
pub fn agent_requests(script: &ScriptedProvider) -> Vec<ChatRequest> {
    script
        .requests()
        .into_iter()
        .filter(|r| r.messages.first().is_some_and(is_brief))
        .collect()
}

fn is_brief(m: &teff_provider::Message) -> bool {
    m.parts.iter().any(|p| matches!(p, Part::Text(t) if t.starts_with("scope: ")))
}

/// The requests of the orchestrator: its tool list has `spawn`.
pub fn orchestrator_requests(script: &ScriptedProvider) -> Vec<ChatRequest> {
    script.requests().into_iter().filter(|r| has_tool(r, "spawn")).collect()
}

/// Writes one global agent file.
pub fn write_agent(home: &Path, file: &str, text: &str) {
    let dir = home.join("agents");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file), text).unwrap();
}
