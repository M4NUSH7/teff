//! Shared setup for the `commands_*` tests: a scripted session, commands driven through the
//! engine, and helpers that read the events a command produced.

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use teff_core::commands::settings_first::FIRST_MENU;
use teff_core::config::Settings;
use teff_core::models::{ModelChoice, Models, PickError, Picked};
use teff_core::protocol::{Event, FrontEnd, Op, Role, SessionId, TextKind};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with};
use teff_provider::fallback::ModelKey;
use teff_provider::{Effort, Price, ProviderError, Usage};

pub struct Env {
    pub tmp: tempfile::TempDir,
    pub root: PathBuf,
}

impl Env {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        Env { tmp, root }
    }

    pub fn home(&self) -> PathBuf {
        teff_core::testing::test_home(&self.root)
    }

    pub fn teff_home(&self) -> teff_store::TeffHome {
        teff_store::TeffHome::at(self.home())
    }

    pub fn project(&self) -> teff_store::ProjectRef {
        teff_store::project::discover(&self.root).unwrap()
    }

    pub fn library(&self) -> teff_store::Library {
        teff_store::Library::open(&self.teff_home()).unwrap()
    }

    /// The project's `teff.db`.
    pub fn db(&self) -> teff_store::Db {
        let path = self
            .home()
            .join("library")
            .join(self.project().folder_name())
            .join("teff.db");
        teff_store::Db::open(&path).unwrap()
    }
}

const WAIT: Duration = Duration::from_secs(20);
const SENTINEL: &str = "zz-sentinel";

pub async fn next(front: &mut FrontEnd) -> Event {
    tokio::time::timeout(WAIT, front.events.recv())
        .await
        .expect("timed out waiting for an event")
        .expect("the event channel closed")
}

/// Reads up to the first event `stop` accepts, inclusive.
pub async fn until(front: &mut FrontEnd, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut out = Vec::new();
    loop {
        let e = next(front).await;
        let done = stop(&e);
        out.push(e);
        if done {
            return out;
        }
    }
}

/// `SessionStarted` and the `CommandList` after it.
pub async fn start(front: &mut FrontEnd) -> (SessionId, Vec<Event>) {
    let events = until(front, |e| matches!(e, Event::CommandList { .. })).await;
    // The session-start memory check sends its StatusNote from a background task, unordered.
    let session = match events.iter().find(|e| matches!(e, Event::SessionStarted { .. })) {
        Some(Event::SessionStarted { session, .. }) => session.clone(),
        _ => panic!("expected SessionStarted, got {events:?}"),
    };
    (session, events)
}

/// Marks the end of a command's output: commands run one at a time, so the error for an
/// unknown command arrives after everything the earlier one produced.
pub async fn fence(front: &mut FrontEnd) -> Vec<Event> {
    front
        .ops
        .send(Op::SlashCommand {
            name: SENTINEL.into(),
            args: String::new(),
        })
        .await
        .unwrap();
    let mut events =
        until(front, |e| matches!(e, Event::Error { message } if message.contains(SENTINEL))).await;
    events.pop();
    events
}

/// Runs `/name args` and returns what it emitted.
pub async fn command(front: &mut FrontEnd, name: &str, args: &str) -> Vec<Event> {
    front
        .ops
        .send(Op::SlashCommand {
            name: name.into(),
            args: args.into(),
        })
        .await
        .unwrap();
    fence(front).await
}

pub async fn menu_action(
    front: &mut FrontEnd,
    menu: &str,
    row: Option<&str>,
    key: &str,
    input: Option<&str>,
) -> Vec<Event> {
    front
        .ops
        .send(Op::MenuAction {
            menu: menu.into(),
            row: row.map(str::to_owned),
            key: key.into(),
            input: input.map(str::to_owned),
        })
        .await
        .unwrap();
    fence(front).await
}

/// `/settings`, then its `a` key when the first view opens: the advanced view with an empty query.
pub async fn open_advanced(front: &mut FrontEnd) -> Vec<Event> {
    let opened = command(front, "config", "").await;
    if menu_event(&opened, FIRST_MENU).is_none() {
        return opened;
    }
    menu_action(front, FIRST_MENU, None, "a", None).await
}

/// The findings (`Text` blocks) among `events`.
pub fn findings(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text {
                kind: TextKind::Finding,
                text,
                done: true,
            } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The section titles (`TextKind::Section`) among `events`.
pub fn sections(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text {
                kind: TextKind::Section,
                text,
                done: true,
            } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// Findings under the section title before them; findings before any title go under "".
pub fn grouped(events: &[Event]) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for e in events {
        match e {
            Event::Text { kind: TextKind::Section, text, done: true } => out.push((text.clone(), Vec::new())),
            Event::Text { kind: TextKind::Finding, text, done: true } => match out.last_mut() {
                Some((_, lines)) => lines.push(text.clone()),
                None => out.push((String::new(), vec![text.clone()])),
            },
            _ => {}
        }
    }
    out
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

/// The `Menu` event with this id, if any.
pub fn menu_event<'a>(events: &'a [Event], id: &str) -> Option<&'a Event> {
    events
        .iter()
        .find(|e| matches!(e, Event::Menu { menu, .. } if menu == id))
}

pub fn menu_rows(event: &Event) -> Vec<(String, Vec<String>)> {
    match event {
        Event::Menu { rows, .. } => rows.iter().map(|r| (r.key.clone(), r.cells.clone())).collect(),
        other => panic!("not a menu: {other:?}"),
    }
}

pub async fn finish(mut front: FrontEnd, handle: teff_core::session::SessionHandle) {
    front.ops.send(Op::Shutdown).await.unwrap();
    until(&mut front, |e| matches!(e, Event::SessionEnded)).await;
    handle.wait().await.unwrap();
}

/// `StaticModels` that also keeps `/model` overrides and efforts, and offers two choices:
/// `scripted/scripted-1` (reasoning, keyed) and `other/free-model:free` (no key, free).
pub struct OverrideModels {
    inner: StaticModels,
    overrides: Mutex<Vec<(Role, ModelKey)>>,
    efforts: Mutex<Vec<(Role, Effort)>>,
    /// How many times `reload` ran.
    pub reloads: Mutex<usize>,
}

impl OverrideModels {
    pub fn new(inner: StaticModels) -> Self {
        OverrideModels {
            inner,
            overrides: Mutex::new(Vec::new()),
            efforts: Mutex::new(Vec::new()),
            reloads: Mutex::new(0),
        }
    }
}

pub fn free_key() -> ModelKey {
    ModelKey {
        provider: "other".into(),
        model: "free-model:free".into(),
    }
}

impl Models for OverrideModels {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.inner.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err);
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }

    fn set_override(&self, role: Role, key: Option<ModelKey>) -> Result<(), String> {
        let mut list = self.overrides.lock().unwrap();
        list.retain(|(r, _)| *r != role);
        if let Some(key) = key {
            list.push((role, key));
        }
        Ok(())
    }

    fn reload(&self, _settings: Arc<Settings>) {
        *self.reloads.lock().unwrap() += 1;
    }

    fn set_effort(&self, role: Role, effort: Option<Effort>) -> Result<(), String> {
        let mut list = self.efforts.lock().unwrap();
        list.retain(|(r, _)| *r != role);
        if let Some(e) = effort {
            list.push((role, e));
        }
        Ok(())
    }

    fn effort(&self, role: Role) -> Option<Effort> {
        self.efforts.lock().unwrap().iter().find(|(r, _)| *r == role).map(|(_, e)| *e)
    }

    fn choices(&self) -> Vec<ModelChoice> {
        vec![
            ModelChoice {
                image_input: false,
                key: free_key(),
                variant: Some("free".into()),
                context: 131_072,
                tools: true,
                reasoning: false,
                price: Some(Price {
                    input: 0.0,
                    output: 0.0,
                    cache_read: None,
                    cache_write: None,
                }),
                has_key: false,
            },
            ModelChoice {
                image_input: true,
                key: StaticModels::key(),
                variant: None,
                context: 200_000,
                tools: true,
                reasoning: true,
                price: Some(Price {
                    input: 3.0,
                    output: 15.0,
                    cache_read: None,
                    cache_write: None,
                }),
                has_key: true,
            },
        ]
    }

    fn current(&self, role: Role) -> Option<ModelKey> {
        let list = self.overrides.lock().unwrap();
        match list.iter().find(|(r, _)| *r == role) {
            Some((_, key)) => Some(key.clone()),
            None if role == Role::Orchestrator => Some(StaticModels::key()),
            None => None,
        }
    }
}

pub fn shared<T>(v: T) -> Arc<T> {
    Arc::new(v)
}

pub fn override_session(env: &Env) -> (FrontEnd, SessionHandle, Arc<OverrideModels>) {
    let models = Arc::new(OverrideModels::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![])))));
    let shared = models.clone();
    let (front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(shared);
    });
    (front, handle, models)
}

pub fn workflow_file(path: &std::path::Path) -> serde_json::Value {
    let text = std::fs::read_to_string(path).unwrap();
    match path.extension().and_then(|e| e.to_str()) {
        Some("toml") => serde_json::to_value(toml::from_str::<toml::Table>(&text).unwrap()).unwrap(),
        _ => serde_json::from_str(&text).unwrap(),
    }
}

pub fn answers(events: &[Event]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.as_str()),
            Event::Usage { model, .. } => Some(model.as_str()),
            _ => None,
        })
        .collect()
}

pub fn session(env: &Env, script: ScriptedProvider) -> (FrontEnd, SessionHandle) {
    engine_with(&env.root, script, Approvals::Interactive, |_| {})
}

pub async fn turn(front: &mut FrontEnd, text: &str) -> Vec<Event> {
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: text.into() }).await.unwrap();
    until(front, |e| matches!(e, Event::TurnEnded { .. })).await
}
