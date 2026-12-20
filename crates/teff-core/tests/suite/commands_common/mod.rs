//! Shared setup for the `commands_*` tests: a scripted session, commands driven through the
//! engine, and helpers that read the events a command produced.

#![allow(dead_code)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use teff_core::config::Settings;
use teff_core::models::{ModelChoice, Models, PickError, Picked};
use teff_core::protocol::{Event, FrontEnd, MenuRow, Op, Role, RowMark, SessionId, TextKind};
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

    /// The store paths a session of this project uses.
    pub fn paths(&self) -> teff_store::StorePaths {
        teff_core::session::prepare_in(self.teff_home(), &self.root).unwrap().paths
    }

    /// The project's memory store.
    pub fn db(&self) -> teff_store::Db {
        teff_store::Db::open(&self.paths().memory_db()).unwrap()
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

/// The menu `/settings` opens, for the groups and for a search.
pub const SETTINGS_MENU: &str = "settings";

/// `/settings {text}`: a group word opens that group, any other text the search for it.
pub async fn open_setting(front: &mut FrontEnd, text: &str) -> Vec<Event> {
    command(front, "settings", text).await
}

/// The settings screen with an empty search typed into it.
pub async fn open_advanced(front: &mut FrontEnd) -> Vec<Event> {
    command(front, "settings", "").await;
    menu_action(front, SETTINGS_MENU, None, "search", Some("")).await
}

/// The row of a settings menu for a config key: its row key or its hint is the key.
pub fn find_setting<'a>(menu: &'a Event, key: &str) -> Option<&'a MenuRow> {
    let Event::Menu { rows, .. } = menu else { panic!("not a menu: {menu:?}") };
    rows.iter().find(|r| r.key == key || r.hint.as_deref() == Some(key))
}

pub fn setting_row<'a>(menu: &'a Event, key: &str) -> &'a MenuRow {
    find_setting(menu, key).unwrap_or_else(|| panic!("no row for {key}: {menu:?}"))
}

/// Where the row of a config key sits in a settings menu.
pub fn setting_pos(menu: &Event, key: &str) -> Option<usize> {
    let Event::Menu { rows, .. } = menu else { panic!("not a menu: {menu:?}") };
    rows.iter().position(|r| r.key == key || r.hint.as_deref() == Some(key))
}

/// The row whose plain name (the first cell) is `name`.
pub fn named_row<'a>(menu: &'a Event, name: &str) -> &'a MenuRow {
    let Event::Menu { rows, .. } = menu else { panic!("not a menu: {menu:?}") };
    rows.iter()
        .find(|r| r.cells.first().is_some_and(|c| c.trim() == name))
        .unwrap_or_else(|| panic!("no row named {name}: {rows:?}"))
}

/// What a row shows as text: its cells and the label of the stop in use.
pub fn row_words(row: &MenuRow) -> Vec<String> {
    let mut out: Vec<String> = row.cells.iter().map(|c| c.trim().to_string()).collect();
    let stop = row.control.as_ref().and_then(|c| c.current.and_then(|i| c.stops.get(i)));
    if let Some(stop) = stop {
        out.push(stop.label.clone());
    }
    out
}

/// A cell or the label of the stop in use reads `text` (part of a word counts).
pub fn row_shows(row: &MenuRow, text: &str) -> bool {
    row_words(row).iter().any(|w| w.contains(text))
}

/// Sends `value` for `key` to the settings screen among `events`: on the row's control, else as the answer of its editor.
pub async fn save_setting_in(front: &mut FrontEnd, events: &[Event], key: &str, value: &str) -> Vec<Event> {
    let menu = menu_event(events, SETTINGS_MENU).unwrap_or_else(|| panic!("no settings screen in {events:?}"));
    let row = setting_row(menu, key);
    let action = row.control.as_ref().map_or_else(|| "enter".to_string(), |c| c.key.clone());
    menu_action(front, SETTINGS_MENU, Some(row.key.as_str()), &action, Some(value)).await
}

/// Opens the search for `key` and saves `value` on its row; what the save printed.
pub async fn save_setting(front: &mut FrontEnd, key: &str, value: &str) -> Vec<Event> {
    let opened = open_setting(front, key).await;
    save_setting_in(front, &opened, key, value).await
}

/// `/model {role}`, then Enter (`session` false: the scope follows) or `s` on the model's row.
pub async fn pick_model(front: &mut FrontEnd, role: &str, model: &str, session: bool, scope: &str) -> Vec<Event> {
    command(front, "model", role).await;
    let key = if session { "s" } else { "enter" };
    let picked = menu_action(front, "models", Some(model), key, None).await;
    if session {
        return picked;
    }
    menu_action(front, "models.scope", Some(scope), "enter", None).await
}

/// The key of the row marked `On` in the menu `id` among `events`.
pub fn marked_row(events: &[Event], id: &str) -> Option<String> {
    let Some(Event::Menu { rows, .. }) = menu_event(events, id) else { return None };
    rows.iter().find(|r| r.mark == RowMark::On).map(|r| r.key.clone())
}

/// The selected row of the menu `id` among `events`.
pub fn selected_row(events: &[Event], id: &str) -> Option<String> {
    let Some(Event::Menu { selected, .. }) = menu_event(events, id) else { return None };
    selected.clone()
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

/// The lines of the findings among `events`: one command answer may hold several.
pub fn said_lines(events: &[Event]) -> Vec<String> {
    findings(events).iter().flat_map(|t| t.split('\n')).map(str::to_string).collect()
}

/// Finding lines under the section title before them; lines before any title go under "".
pub fn grouped(events: &[Event]) -> Vec<(String, Vec<String>)> {
    grouped_by(events, |_| false)
}

/// [`grouped`], where a finding line that `is_title` also starts a group: a grouped answer is one finding.
pub fn grouped_by(events: &[Event], is_title: impl Fn(&str) -> bool) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::new();
    for e in events {
        let Event::Text { kind: kind @ (TextKind::Section | TextKind::Finding), text, done: true } = e else {
            continue;
        };
        for line in text.split('\n') {
            if *kind == TextKind::Section || is_title(line) {
                out.push((line.to_string(), Vec::new()));
            } else if let Some((_, lines)) = out.last_mut() {
                lines.push(line.to_string());
            } else {
                out.push((String::new(), vec![line.to_string()]));
            }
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
