//! The layout rules of the full screen as functions over a drawn frame, and the screens, sizes and profiles they run over.

use std::collections::HashSet;
use std::fmt;
use std::panic::{self, AssertUnwindSafe};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::{Rect, Size as Dims};
use ratatui::style::Color;
use teff_core::config::schema::Registry;
use teff_core::protocol::{
    AgentId, Event, FrontEnd, MenuRow, Op, OutputStyle, PermissionMode, RequestId, Role, SessionId, TextKind, ToolStatus,
};
use teff_core::testing::{ScriptedProvider, engine_pair};

use super::vt::info;
use super::{finished, plain_key, row as menu_row, text as said, tool, turn_started, usage};
use crate::tui::app::App;
use crate::tui::block::{Block, FooterState, NoteTone, UserState};
use crate::tui::cmdpalette::{self, PaletteState};
use crate::tui::frame::{self, FrameParts};
use crate::tui::full::FullState;
use crate::tui::menu::MAX_MENU;
use crate::tui::space::{self, Size};
use crate::tui::theme::{self, Token};
use crate::tui::{complete, dialog, home};
use crate::transcript::Line;

// ---- what is drawn ----

/// The sizes every screen is drawn at.
pub(super) const SIZES: [(u16, u16); 8] = [(60, 15), (60, 24), (80, 20), (80, 24), (100, 30), (120, 36), (188, 50), (300, 20)];

/// The profiles a screen is drawn in; `inline` is judged by rule 8 only.
pub(super) const PROFILES: [&str; 6] = ["default", "unknown window", "long model names", "long path", "no branch", "inline"];

/// The profiles a unit test cannot draw: the colour depth and the plain marks are fixed for the process.
pub(super) const NOT_DRAWN: [&str; 2] = ["no colour", "plain marks"];

/// The views of the break test that are not drawn: they need the keychain, a health check or the activity panel.
pub(super) const SKIPPED: [&str; 4] = ["/providers", "/mcp", "/help health", "/agents"];

/// The 42 commands of the break test.
const COMMANDS: [&str; 42] = [
    "/settings", "/settings models", "/settings work", "/settings git", "/settings context", "/settings screen",
    "/settings changed", "/settings harness", "/settings output", "/settings workflow", "/settings cache",
    "/settings hooks", "/model", "/model worker", "/providers", "/agents", "/agents list", "/context",
    "/context usage", "/context budget", "/context stats", "/permissions", "/permissions rules", "/memory",
    "/memory sot", "/skills", "/skills browse", "/mcp", "/workflow", "/workflow waves", "/workflow gate",
    "/workflow git", "/workflow branches", "/workflow roles", "/help", "/help keys", "/help health",
    "/help settings", "/session", "/resume", "/rename x", "/nonsense",
];

/// The 49 views of the break test: the first screen, the `/` list, the palette, the activity panel, the commands.
pub(super) fn views() -> Vec<String> {
    let mut all: Vec<String> = ["home", "slash", "slash set", "palette", "act1", "act2", "act3"].iter().map(|s| (*s).to_owned()).collect();
    all.extend(COMMANDS.iter().map(|c| (*c).to_owned()));
    all
}

const SENTINEL: &str = "zz-sentinel";
const TARGET: &str = "src/http/retry.rs";
const NAME: &str = "Read";
const RESULT: &str = "64 lines";
const ANSWER: &str = "The retry client waits one fixed second and always tries three times.\n\n- It never backs off, so a slow server gets the same load again and again until the third try has failed\n- The delay is not read from the config\n\n| setting | value |\n|---|---|\n| attempts | 3 |\n| delay | 1s |\n\n```rust\nlet delay = Duration::from_secs(1);\n```\n";
const SHELL: &str = "! git status\nexit 0\nOn branch main\n  modified:   src/http/retry.rs\n  modified:   src/http/error.rs\n";
const FAILED: &str = "exit 101\nerror[E0425]: cannot find value `delay` in this scope\n  --> src/http/retry.rs:12:9\n   |\n12 |     delay\n   |     ^^^^^ not found in this scope";
const LONG_COMMAND: &str = "cargo test --workspace --no-fail-fast --features integration,slow -- --test-threads=4 --nocapture && cargo clippy --workspace --all-targets -- -D warnings && cargo doc --workspace --no-deps";

/// The notes of the state table that stand in the conversation: name, tone, what, why, next.
const NOTES: [(&str, NoteTone, &str, &str, &str); 20] = [
    ("refused by a rule", NoteTone::Warn, "Not run: git push --force", "Your rule \"git push --force*\" never allows this.", "/permissions shows the rule"),
    ("refused no plan", NoteTone::Warn, "Not changed: src/http/retry.rs", "teff asks for a plan before it changes a file.", "nothing to do; the model was told to write the plan first"),
    ("denied by you", NoteTone::Warn, "Not run: rm -rf target", "You said no.", "tell teff what to do in its place"),
    ("stopped by you", NoteTone::Warn, "You stopped this answer", "", "send a message to go on"),
    ("timed out", NoteTone::Err, "Stopped after 2 minutes: cargo test --workspace", "A command may run for 2 minutes.", "end the command with & to run it in the background"),
    ("paused by a limit", NoteTone::Wait, "Paused until 14:32", "Provider-x allows no more requests before then. teff goes on by itself.", "wait, or /model to use another model"),
    ("budget reached", NoteTone::Wait, "Paused: this run has used its budget", "$5.00 of $5.00 is spent.", "/settings budget to raise it, then send a message"),
    ("empty answer", NoteTone::Warn, "The model sent an empty answer", "It ended without text and without a tool.", "send the message again, or /model to use another one"),
    ("lost connection", NoteTone::Err, "The connection broke while the answer came in", "The text above is what arrived. teff tried 3 times.", "check the network, then send \"go on\""),
    ("wrong key", NoteTone::Err, "Provider-x refused the key", "The key that ends in 4f2a is not valid (401).", "/providers to enter a new one"),
    ("server fault", NoteTone::Err, "Provider-x has a problem", "Its server answered 500. teff tried 3 times.", "try again in a minute, or /model to use another model"),
    ("request refused", NoteTone::Err, "Provider-x refused the request", "It said: \"the prompt is not allowed\"", "/model to use another model"),
    ("used up", NoteTone::Err, "Your Provider-x allowance is used up", "It said: \"quota exceeded\"", "/model to use another model"),
    ("context full", NoteTone::Err, "The conversation is too long for this model", "It holds 212k tokens and the model takes 200k.", "/compact to shrink it, or /new to start again"),
    ("compacted", NoteTone::Ok, "The context is smaller", "It was 72% full and is now 22% full.", ""),
    ("handed over", NoteTone::Ok, "The notes for the next session are written", "~/.teff/handoff/2026-12-17-notes-for-the-next-session-about-the-retry-client.md", "/new, then ask teff to read this file"),
    ("handoff failed", NoteTone::Err, "The handoff was not written", "The folder is read-only. This session goes on as before.", "/handoff to try again"),
    ("background ended", NoteTone::Ok, "Background command ended: cargo test --workspace", "exit 0 after 2m 4s", "ctrl+t shows its output"),
    ("new full screen", NoteTone::Info, "There is a new full screen", "You use the older inline screen, set in config.toml.", "/settings screen switches"),
    ("every part long", NoteTone::Err, "The connection to the provider broke while a very long answer about the retry client came in over a slow link", "The text above is what arrived, and teff tried three times, waiting a little longer each time, before it stopped.", "check the network and the proxy settings of this machine, then send \"go on\" to ask for the rest of the answer"),
];

/// What a frame shows.
#[derive(Clone, Copy)]
enum Scene {
    Home,
    Typed(&'static str),
    Palette,
    Activity(usize),
    Engine(&'static str),
    LongNames,
    Conversation,
    ToolRunning,
    ToolEnded,
    Ask(bool),
    Helper,
    Thinking,
    Writing,
    Queued,
    Shell,
    Note(usize),
}

impl Scene {
    fn name(self) -> String {
        match self {
            Scene::Home => "home".to_owned(),
            Scene::Typed("/") => "slash".to_owned(),
            Scene::Typed(_) => "slash set".to_owned(),
            Scene::Palette => "palette".to_owned(),
            Scene::Activity(n) => format!("act{}", n + 1),
            Scene::Engine(line) => line.to_owned(),
            Scene::LongNames => "menu long names".to_owned(),
            Scene::Conversation => "conversation".to_owned(),
            Scene::ToolRunning => "tool running".to_owned(),
            Scene::ToolEnded => "tool ended".to_owned(),
            Scene::Ask(false) => "ask".to_owned(),
            Scene::Ask(true) => "ask long".to_owned(),
            Scene::Helper => "helper asks".to_owned(),
            Scene::Thinking => "thinking".to_owned(),
            Scene::Writing => "writing".to_owned(),
            Scene::Queued => "queued".to_owned(),
            Scene::Shell => "shell".to_owned(),
            Scene::Note(i) => format!("note {}", NOTES[i].0),
        }
    }
}

/// The screens that need nothing from the engine.
fn plain_scenes() -> Vec<Scene> {
    let mut all = vec![
        Scene::Home,
        Scene::LongNames,
        Scene::Conversation,
        Scene::ToolRunning,
        Scene::ToolEnded,
        Scene::Ask(false),
        Scene::Ask(true),
        Scene::Helper,
        Scene::Thinking,
        Scene::Writing,
        Scene::Queued,
        Scene::Shell,
    ];
    all.extend((0..NOTES.len()).map(Scene::Note));
    all
}

/// The screens that need the command list or the screens the engine opens.
fn engine_scenes() -> Vec<Scene> {
    let mut all = vec![Scene::Typed("/"), Scene::Typed("/set"), Scene::Palette, Scene::Activity(0), Scene::Activity(1), Scene::Activity(2)];
    all.extend(COMMANDS.iter().copied().filter(|c| !SKIPPED.contains(c)).map(Scene::Engine));
    all
}

/// Which screens a profile draws: the default one draws all of them.
fn in_profile(scene: Scene, profile: &str) -> bool {
    match profile {
        "default" => true,
        "unknown window" => matches!(scene, Scene::Home | Scene::Conversation | Scene::Thinking | Scene::Engine("/context")),
        "long model names" => matches!(scene, Scene::Home | Scene::Conversation | Scene::Ask(true) | Scene::LongNames),
        "long path" => matches!(scene, Scene::Home | Scene::Conversation | Scene::Ask(true)),
        "no branch" => matches!(scene, Scene::Home | Scene::Conversation),
        _ => false,
    }
}

/// How a session starts: the project, the branch, the model and the context window.
struct Profile {
    name: &'static str,
    project: String,
    branch: Option<String>,
    model: Option<String>,
    window: f32,
    used: String,
}

impl Profile {
    fn events(&self) -> Vec<Event> {
        vec![
            Event::SessionStarted {
                session: SessionId::from("s1"),
                project: self.project.clone(),
                branch: self.branch.clone(),
                mode: PermissionMode::Manual,
                output_style: OutputStyle::Efficient,
                model: self.model.clone(),
                effort: self.model.as_ref().map(|_| "high".to_owned()),
            },
            usage(38_000, 62_000, 0.18, self.window, &self.used),
        ]
    }
}

fn profiles() -> Vec<Profile> {
    let make = |name: &'static str| Profile {
        name,
        project: "shop-api".to_owned(),
        branch: Some("main".to_owned()),
        model: None,
        window: 0.41,
        used: "provider/model-x".to_owned(),
    };
    let mut long_path = String::from("~");
    while long_path.len() < 140 {
        long_path.push_str("/clients/acme-corp");
    }
    let long_model = format!("{:-<57}abc", "tokenrouter/deepseek/deepseek-v4-long");
    vec![
        make("default"),
        Profile { window: -1.0, ..make("unknown window") },
        Profile { model: Some(long_model.clone()), used: long_model, ..make("long model names") },
        Profile { project: long_path, ..make("long path") },
        Profile { branch: None, ..make("no branch") },
    ]
}

// ---- the engine ----

/// What the real engine sends: the command list and, for each command of the break test, its events.
struct Engine {
    commands: Option<Event>,
    views: Vec<(String, Vec<Event>)>,
}

impl Engine {
    fn none() -> Engine {
        Engine { commands: None, views: Vec::new() }
    }
}

async fn next_event(front: &mut FrontEnd) -> Option<Event> {
    tokio::time::timeout(Duration::from_secs(6), front.events.recv()).await.ok().flatten()
}

/// Everything a command sent, up to the answer to an unknown command sent after it.
async fn fence(front: &mut FrontEnd) -> Vec<Event> {
    if front.ops.send(Op::SlashCommand { name: SENTINEL.into(), args: String::new() }).await.is_err() {
        return Vec::new();
    }
    let mut events = Vec::new();
    while let Some(ev) = next_event(front).await {
        if matches!(&ev, Event::Error { message } if message.contains(SENTINEL)) {
            break;
        }
        events.push(ev);
    }
    events
}

async fn ask_engine() -> Engine {
    let mut out = Engine::none();
    let Ok(tmp) = tempfile::tempdir() else { return out };
    let root = tmp.path().join("proj");
    if std::fs::create_dir_all(&root).is_err() {
        return out;
    }
    let (mut front, handle) = engine_pair(&root, ScriptedProvider::new(vec![]));
    while let Some(ev) = next_event(&mut front).await {
        if matches!(ev, Event::CommandList { .. }) {
            out.commands = Some(ev);
            break;
        }
    }
    // the full screen asks for panels right after the start; without it the engine answers with the inline form
    if front.ops.send(Op::Screens { on: true }).await.is_err() {
        return out;
    }
    for line in COMMANDS {
        if SKIPPED.contains(&line) || out.commands.is_none() {
            continue;
        }
        let bare = line.trim_start_matches('/');
        let (name, args) = match bare.split_once(' ') {
            Some(pair) => pair,
            None => (bare, ""),
        };
        if front.ops.send(Op::SlashCommand { name: name.into(), args: args.into() }).await.is_err() {
            break;
        }
        let events = fence(&mut front).await;
        out.views.push((line.to_owned(), events));
    }
    let _ = front.ops.send(Op::Shutdown).await;
    while let Some(ev) = next_event(&mut front).await {
        if matches!(ev, Event::SessionEnded) {
            break;
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(5), handle.wait()).await;
    out
}

fn collect_engine() -> Engine {
    let Ok(runtime) = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build() else {
        return Engine::none();
    };
    let engine = runtime.block_on(ask_engine());
    runtime.shutdown_timeout(Duration::from_secs(2));
    engine
}

// ---- drawing a screen ----

fn feed(state: &mut FullState, app: &mut App, events: &[Event]) {
    for ev in events {
        state.event(app, ev, &mut Vec::new());
    }
}

fn press(state: &mut FullState, app: &mut App, code: KeyCode, mods: KeyModifiers, dims: Dims, now: Instant) {
    state.key(app, KeyEvent::new(code, mods), dims, now);
}

fn notice(from: usize) -> Block {
    let (_, tone, what, why, next) = NOTES[from];
    Block::Note { tone, what: what.into(), why: why.into(), next: next.into(), count: 1 }
}

fn long_names() -> Event {
    let names: Vec<String> = ["abc", "abd", "xyz"].iter().map(|tag| format!("{:-<57}{tag}", "tokenrouter/deepseek/deepseek-v4-long")).collect();
    let mut rows: Vec<MenuRow> = names
        .iter()
        .enumerate()
        .map(|(i, n)| MenuRow {
            hint: Some("128k  $$".into()),
            group: Some("Models".into()),
            ..menu_row(&format!("m{i}"), &[n.as_str()])
        })
        .collect();
    rows.push(MenuRow {
        group: Some("Values".into()),
        ..menu_row("cmd", &["Test command", "cargo test --workspace --no-fail-fast --features integration,slow -- --test-threads=4"])
    });
    Event::Menu {
        menu: "models".into(),
        title: "Long names".into(),
        columns: Vec::new(),
        rows,
        keys: vec![plain_key("enter", "choose")],
        footer: None,
        selected: None,
        search: None,
        empty: None,
        tabs: Vec::new(),
        tab: 0,
    }
}

fn asking(command: &str) -> Event {
    Event::ApprovalRequested { request: RequestId::from("q1"), call: None, action: command.into(), reason: "runs a command that can change your files".into() }
}

/// The app and the screen state of one scene.
fn stage(scene: Scene, profile: &Profile, engine: &Engine, dims: Dims, now: Instant) -> Option<(App, FullState)> {
    let mut app = App::new(&info());
    app.full = true;
    app.builder.enable_sink();
    app.set_width(dims.width);
    let mut state = FullState::new();
    feed(&mut state, &mut app, &profile.events());
    if let Some(list) = &engine.commands {
        feed(&mut state, &mut app, std::slice::from_ref(list));
    }
    match scene {
        Scene::Home => {}
        Scene::Typed(typed) => {
            for c in typed.chars() {
                press(&mut state, &mut app, KeyCode::Char(c), KeyModifiers::NONE, dims, now);
            }
        }
        Scene::Palette => state.dialogs.push(cmdpalette::open(&app.commands)),
        Scene::Activity(tab) => {
            press(&mut state, &mut app, KeyCode::Char('t'), KeyModifiers::CONTROL, dims, now);
            for _ in 0..tab {
                press(&mut state, &mut app, KeyCode::Right, KeyModifiers::NONE, dims, now);
            }
        }
        Scene::Engine(line) => {
            let (_, events) = engine.views.iter().find(|(l, _)| l.as_str() == line)?;
            feed(&mut state, &mut app, events);
        }
        Scene::LongNames => feed(&mut state, &mut app, &[long_names()]),
        Scene::Conversation => {
            state.store.push(Block::User { text: "Run the tests and fix what fails in the retry client".into(), agent: None, state: UserState::Sent });
            let events = [
                tool("c1", Role::Worker, None, "read", TARGET),
                finished("c1", ToolStatus::Ok, Some(RESULT)),
                tool("c2", Role::Worker, None, "edit", TARGET),
                finished("c2", ToolStatus::Ok, None),
                said(TextKind::Finding, ANSWER, true),
                tool("c3", Role::Worker, None, "shell", "cargo test --workspace"),
                finished("c3", ToolStatus::Failed, Some(FAILED)),
            ];
            feed(&mut state, &mut app, &events);
            state.store.push(Block::Shell { text: SHELL.into(), hidden: false });
            state.store.push(notice(0));
            state.store.push(Block::User { text: "and then run the lints too".into(), agent: None, state: UserState::Queued });
        }
        Scene::ToolRunning => feed(&mut state, &mut app, &[turn_started(), tool("c1", Role::Worker, None, "read", TARGET)]),
        Scene::ToolEnded => feed(
            &mut state,
            &mut app,
            &[turn_started(), tool("c1", Role::Worker, None, "read", TARGET), finished("c1", ToolStatus::Ok, Some(RESULT))],
        ),
        Scene::Ask(long) => feed(&mut state, &mut app, &[asking(if long { LONG_COMMAND } else { "cargo test" })]),
        Scene::Helper => feed(
            &mut state,
            &mut app,
            &[Event::Agent {
                agent: AgentId::from("worker-1"),
                event: Box::new(Event::ApprovalRequested {
                    request: RequestId::from("h1"),
                    call: None,
                    action: "cargo test".into(),
                    reason: "runs the tests".into(),
                }),
            }],
        ),
        Scene::Thinking => feed(&mut state, &mut app, &[turn_started()]),
        Scene::Writing => feed(&mut state, &mut app, &[turn_started(), said(TextKind::Finding, "The client waits one fixed second", false)]),
        Scene::Queued => {
            feed(&mut state, &mut app, &[turn_started()]);
            state.store.push(Block::User { text: "and then run the lints too".into(), agent: None, state: UserState::Queued });
        }
        Scene::Shell => state.store.push(Block::Shell { text: SHELL.into(), hidden: false }),
        Scene::Note(i) => state.store.push(notice(i)),
    }
    Some((app, state))
}

/// What one frame shows, laid out for `area` the way the full screen does it.
fn parts_of(app: &App, state: &mut FullState, area: Rect, now: Instant) -> FrameParts {
    let mut parts = FrameParts {
        tail: Vec::new(),
        following: true,
        scrolled: false,
        below: 0,
        home: false,
        activity: state.activity.clone(),
        footer: FooterState::Keys,
    };
    let Some(geometry) = frame::geometry(area) else {
        return parts;
    };
    let body = geometry.body;
    let bottom = frame::bottom_height(app, &state.activity, body.width, area.height);
    let (_, laid) = frame::arrange(app, body, bottom, false, now);
    let (first, following) = state.scroll.window(&mut state.store, body.width, laid.transcript.height);
    let (laid, first, following, scrolled) = if following {
        (laid, first, following, false)
    } else {
        let (_, again) = frame::arrange(app, body, bottom, true, now);
        let (first, following) = state.scroll.window(&mut state.store, body.width, again.transcript.height);
        (again, first, following, true)
    };
    parts.tail = state.scroll.visible(&mut state.store, body.width, laid.transcript.height);
    parts.following = following;
    parts.scrolled = scrolled;
    parts.below = state.store.count(body.width).saturating_sub(first + usize::from(laid.transcript.height));
    parts.home = home::shows(app, &state.store);
    parts
}

fn draw(app: &App, state: &mut FullState, dims: Dims, now: Instant) -> Option<Buffer> {
    let area = Rect::new(0, 0, dims.width, dims.height);
    let body = frame::geometry(area).map(|g| g.body);
    let parts = parts_of(app, state, area, now);
    let mut terminal = Terminal::new(TestBackend::new(dims.width, dims.height)).ok()?;
    let drawn = terminal.draw(|f| {
        frame::draw(f, app, &parts, now);
        if let Some(body) = body {
            dialog::draw(f, body, &state.dialogs);
        }
    });
    if drawn.is_err() {
        return None;
    }
    Some(terminal.backend().buffer().clone())
}

/// The labels of the list a screen opens: the rows of a menu, a stats screen, the palette or the `/` list.
fn list_of(app: &App, state: &FullState, cols: u16) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if let Some(menu) = &app.menu {
        for r in &menu.rows {
            if let Some(group) = &r.group
                && !out.contains(group)
            {
                out.push(group.clone());
            }
            if let Some(first) = r.cells.first()
                && !first.trim().is_empty()
            {
                out.push(first.trim().to_owned());
            }
        }
    } else if let Some(stats) = &app.stats {
        // a row is drawn with a capital first letter, and the parts of the bar are rows of the legend
        for label in stats.lines.iter().map(|l| l.label.trim()).chain(stats.bar.iter().map(|p| p.label.trim())).filter(|l| !l.is_empty()) {
            let mut chars = label.chars();
            let capital: String = chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default();
            out.push(label.to_owned());
            if capital != label {
                out.push(capital);
            }
        }
    } else if !state.dialogs.is_empty() {
        let palette = PaletteState::new(&app.commands);
        out.extend(palette.shown.iter().filter_map(|&i| palette.rows.get(i)).map(|item| item.label.clone()));
    } else {
        let typed = app.input.text();
        if typed.starts_with('/') {
            for line in complete::lines_full(&app.commands, &typed, app.complete_sel, cols.max(120), 200) {
                let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
                let cells = cells_of(&text.chars().collect::<Vec<char>>());
                if let Some((_, first)) = cells.first()
                    && first.starts_with('/')
                {
                    out.push(first.clone());
                }
            }
        }
    }
    out
}

fn make(scene: Scene, profile: &Profile, engine: &Engine, dims: Dims) -> Option<Shot> {
    let now = Instant::now();
    let (app, mut state) = stage(scene, profile, engine, dims, now)?;
    let buf = draw(&app, &mut state, dims, now)?;
    let mut shot = Shot::of(&scene.name(), profile.name, &buf);
    shot.list = list_of(&app, &state, dims.width);
    shot.home = home::shows(&app, &state.store);
    shot.overlay = app.menu.is_some() || app.stats.is_some() || !state.dialogs.is_empty() || !shot.list.is_empty();
    Some(shot)
}

/// Every screen of `scenes` in every profile at every size, one thread per size.
fn run_phase(scenes: &[Scene], engine: &Engine, profiles: &[Profile]) -> Vec<Shot> {
    std::thread::scope(|scope| {
        let workers: Vec<_> = SIZES
            .iter()
            .map(|&(cols, rows)| {
                scope.spawn(move || {
                    let dims = Dims::new(cols, rows);
                    let mut out = Vec::new();
                    for profile in profiles {
                        for scene in scenes {
                            if !in_profile(*scene, profile.name) {
                                continue;
                            }
                            let made = panic::catch_unwind(AssertUnwindSafe(|| make(*scene, profile, engine, dims)));
                            if let Ok(Some(shot)) = made {
                                out.push(shot);
                            }
                        }
                    }
                    out
                })
            })
            .collect();
        workers.into_iter().flat_map(|w| w.join().unwrap_or_default()).collect()
    })
}

/// The text of every command as the inline screen prints it, at each width.
fn inline_shots(engine: &Engine, profile: &Profile) -> Vec<Shot> {
    let mut out = Vec::new();
    for &(cols, _) in &SIZES {
        for (line, events) in &engine.views {
            let made = panic::catch_unwind(AssertUnwindSafe(|| {
                let mut app = App::new(&info());
                app.set_width(cols);
                let mut text: Vec<String> = Vec::new();
                for ev in profile.events().iter().chain(engine.commands.iter()).chain(events.iter()) {
                    text.extend(app.on_event(ev).iter().map(Line::text));
                }
                if let Some(menu) = &app.menu {
                    text.extend(
                        menu.lines(usize::from(cols), usize::from(MAX_MENU))
                            .iter()
                            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>()),
                    );
                }
                Shot::from_rows(line, "inline", usize::from(cols), &text)
            }));
            if let Ok(shot) = made {
                out.push(shot);
            }
        }
    }
    out
}

fn build() -> Vec<Shot> {
    let engine_thread = std::thread::spawn(collect_engine);
    let profiles = profiles();
    let mut all = run_phase(&plain_scenes(), &Engine::none(), &profiles);
    let engine = engine_thread.join().unwrap_or_else(|_| Engine::none());
    all.extend(run_phase(&engine_scenes(), &engine, &profiles));
    all.extend(inline_shots(&engine, &profiles[0]));
    all
}

static SHOTS: LazyLock<Vec<Shot>> = LazyLock::new(build);

/// Every screen at every size in every profile, drawn once and shared.
pub(super) fn shots() -> &'static [Shot] {
    SHOTS.as_slice()
}

/// The names of the screens that were drawn.
pub(super) fn screens() -> Vec<String> {
    let mut names: Vec<String> = shots().iter().map(|s| s.screen.clone()).collect();
    names.sort();
    names.dedup();
    names
}

/// The running and the ended tool row of the default profile, per size.
pub(super) fn tool_pairs() -> Vec<(&'static Shot, &'static Shot)> {
    let mut out = Vec::new();
    for running in shots().iter().filter(|s| s.screen == "tool running" && s.profile == "default") {
        let ended = shots().iter().find(|s| s.screen == "tool ended" && s.profile == "default" && s.cols == running.cols && s.rows == running.rows);
        if let Some(ended) = ended {
            out.push((running, ended));
        }
    }
    out
}

// ---- a drawn frame ----

const BAR: char = '\u{2503}';
const BARS: [char; 2] = ['\u{2503}', '\u{2579}'];
const MARKS: [char; 8] = ['\u{25cf}', '\u{25d0}', '\u{25cc}', '\u{2713}', '\u{2717}', '\u{25a0}', '\u{25c6}', '\u{25aa}'];
const CUT: char = '\u{2026}';
const TRACK: char = '\u{2501}';

/// The background of a token at the depth the tests draw in.
pub(super) fn bg_of(token: Token) -> Color {
    theme::color_at(token, theme::depth(), false).unwrap_or(Color::Reset)
}

/// The colours that are not the ground of a block: the screen, the logo and the diff rows.
static NOT_GROUND: LazyLock<Vec<Color>> = LazyLock::new(|| {
    [
        Token::Ground,
        Token::Logo1,
        Token::Logo2,
        Token::Logo3,
        Token::Logo4,
        Token::Logo5,
        Token::Logo6,
        Token::LogoShade,
        Token::DiffAddBg,
        Token::DiffDelBg,
        Token::DiffAddHi,
        Token::DiffDelHi,
    ]
    .iter()
    .map(|t| bg_of(*t))
    .collect()
});

fn is_ground(color: Color) -> bool {
    color != Color::Reset && !NOT_GROUND.contains(&color)
}

/// A drawn frame: the character and the background of every cell, and what the screen is.
pub(super) struct Shot {
    pub(super) screen: String,
    pub(super) profile: &'static str,
    pub(super) cols: usize,
    pub(super) rows: usize,
    /// A menu, the stats screen, the palette or the `/` list is open.
    pub(super) overlay: bool,
    /// The first screen is shown.
    pub(super) home: bool,
    /// The labels of the list the screen opens (rule 6).
    pub(super) list: Vec<String>,
    ch: Vec<Vec<char>>,
    bg: Vec<Vec<Color>>,
    ground: Vec<Vec<bool>>,
}

/// One broken rule: which, where and what the row says.
pub(super) struct Violation {
    rule: u8,
    label: String,
    row: usize,
    text: String,
    why: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "rule {} | {} | row {}: {:?} | {}", self.rule, self.label, self.row, self.text, self.why)
    }
}

/// The cells of a row: the column and the text of each run that holds no two blanks in a row; a bar counts as blank.
fn cells_of(row: &[char]) -> Vec<(usize, String)> {
    let chars: Vec<char> = row.iter().map(|c| if BARS.contains(c) { ' ' } else { *c }).collect();
    let n = chars.len();
    let mut out = Vec::new();
    let mut x = 0;
    while x < n {
        if chars[x] == ' ' {
            x += 1;
            continue;
        }
        let start = x;
        let mut end = x;
        while x < n {
            if chars[x] != ' ' {
                x += 1;
                end = x;
            } else if x + 1 < n && chars[x + 1] != ' ' {
                x += 1;
            } else {
                break;
            }
        }
        out.push((start, chars[start..end].iter().collect()));
    }
    out
}

/// The column where `needle` starts in `row`.
fn find_cols(row: &[char], needle: &str) -> Option<usize> {
    let want: Vec<char> = needle.chars().collect();
    if want.is_empty() || row.len() < want.len() {
        return None;
    }
    (0..=row.len() - want.len()).find(|&x| row[x..x + want.len()] == want[..])
}

/// `text` without blanks and bars.
fn squeeze(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace() && !BARS.contains(c)).collect()
}

fn shown(text: &str) -> String {
    text.trim_end().chars().take(110).collect()
}

fn is_banner(row: &[char], start: usize) -> bool {
    let block = |c: &char| ('\u{2580}'..='\u{259f}').contains(c);
    row.get(start).is_some_and(block) && row.iter().filter(|c| block(c)).count() >= 3
}

impl Shot {
    /// The frame of a buffer.
    pub(super) fn of(screen: &str, profile: &'static str, buf: &Buffer) -> Shot {
        let mut ch = Vec::new();
        let mut bg = Vec::new();
        let mut ground = Vec::new();
        for y in 0..buf.area.height {
            let mut c_row = Vec::new();
            let mut b_row = Vec::new();
            let mut g_row = Vec::new();
            for x in 0..buf.area.width {
                let cell = &buf[(x, y)];
                c_row.push(cell.symbol().chars().next().unwrap_or(' '));
                b_row.push(cell.bg);
                g_row.push(is_ground(cell.bg));
            }
            ch.push(c_row);
            bg.push(b_row);
            ground.push(g_row);
        }
        Shot {
            screen: screen.to_owned(),
            profile,
            cols: usize::from(buf.area.width),
            rows: usize::from(buf.area.height),
            overlay: false,
            home: false,
            list: Vec::new(),
            ch,
            bg,
            ground,
        }
    }

    /// The frame of rows of text with no colour.
    pub(super) fn from_rows(screen: &str, profile: &'static str, cols: usize, text: &[String]) -> Shot {
        let mut ch: Vec<Vec<char>> = text
            .iter()
            .map(|t| {
                let mut chars: Vec<char> = t.chars().take(cols).collect();
                chars.resize(cols, ' ');
                chars
            })
            .collect();
        if ch.is_empty() {
            ch.push(vec![' '; cols]);
        }
        let rows = ch.len();
        Shot {
            screen: screen.to_owned(),
            profile,
            cols,
            rows,
            overlay: false,
            home: false,
            list: Vec::new(),
            ch,
            bg: vec![vec![Color::Reset; cols]; rows],
            ground: vec![vec![false; cols]; rows],
        }
    }

    fn label(&self) -> String {
        format!("{} [{}] {}x{}", self.screen, self.profile, self.cols, self.rows)
    }

    fn text(&self, y: usize) -> String {
        self.ch[y].iter().collect()
    }

    fn found(&self, rule: u8, y: usize, why: impl Into<String>) -> Violation {
        Violation { rule, label: self.label(), row: y, text: shown(&self.text(y)), why: why.into() }
    }

    fn size(&self) -> Size {
        Size::of(u16::try_from(self.cols).unwrap_or(u16::MAX), u16::try_from(self.rows).unwrap_or(u16::MAX))
    }

    fn drawn(&self) -> bool {
        self.profile != "inline"
    }

    /// The last row that holds anything.
    fn last_ink(&self) -> usize {
        (0..self.rows).rev().find(|&y| self.ch[y].iter().any(|c| *c != ' ')).unwrap_or(0)
    }

    /// Whether a cut text can be read whole in the other rows of the screen (a reading box, a reader, the rows below).
    fn whole_elsewhere(&self, y: usize, cell: &str) -> bool {
        let parts: Vec<&str> = cell.split(CUT).collect();
        if parts.len() != 2 {
            return false;
        }
        let (head, tail) = (squeeze(parts[0]), squeeze(parts[1]));
        if head.chars().count() + tail.chars().count() < 6 {
            return false;
        }
        let others: String = (0..self.rows).filter(|&r| r != y).map(|r| squeeze(&self.text(r))).collect();
        match others.find(&head) {
            Some(at) => others[at + head.len()..].contains(&tail),
            None => false,
        }
    }

    /// The column of the first text of a row, after bars, marks and blanks; a button's first blank counts.
    fn text_start(&self, y: usize) -> Option<usize> {
        let row = &self.ch[y];
        // the plus of a row that starts something is a mark in the mark column and text elsewhere
        let mark_at = usize::from(self.size().outer_x()) + 1;
        let mut x = 0;
        while x < row.len() {
            let c = row[x];
            if c == '+' && x == mark_at && row.get(x + 1) == Some(&' ') {
                x += 1;
                continue;
            }
            if c == ' ' || BARS.contains(&c) || MARKS.contains(&c) || ('\u{2800}'..='\u{28ff}').contains(&c) {
                x += 1;
                continue;
            }
            break;
        }
        if x >= row.len() {
            return None;
        }
        if x >= 2 && row[x - 1] == ' ' && self.bg[y][x - 1] != self.bg[y][x - 2] && self.ground[y][x - 1] {
            x -= 1;
        }
        Some(x)
    }

    /// The runs of ground in a row: first and last column.
    fn runs(&self, y: usize) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut start: Option<usize> = None;
        for (x, g) in self.ground[y].iter().enumerate() {
            match (*g, start) {
                (true, None) => start = Some(x),
                (false, Some(s)) => {
                    out.push((s, x - 1));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s) = start {
            out.push((s, self.cols - 1));
        }
        out
    }

    /// The column where the open panel starts: the most common start of the panel ground around the middle column.
    fn panel_x(&self) -> Option<usize> {
        let panel = bg_of(Token::Panel);
        let select = bg_of(Token::Select);
        let mid = self.cols / 2;
        let mut starts: Vec<usize> = Vec::new();
        for y in 0..self.rows {
            let inside = |x: usize| self.bg[y][x] == panel || self.bg[y][x] == select;
            if !inside(mid) {
                continue;
            }
            let mut x = mid;
            while x > 0 && inside(x - 1) {
                x -= 1;
            }
            starts.push(x);
        }
        let mut best: Option<(usize, usize)> = None;
        for s in &starts {
            let n = starts.iter().filter(|t| *t == s).count();
            match best {
                Some((count, _)) if count >= n => {}
                _ => best = Some((n, *s)),
            }
        }
        best.map(|(_, s)| s)
    }

    /// Whether row `y` starts with one of the labels of the list, whole or cut.
    fn holds_label(&self, y: usize) -> bool {
        let cells = cells_of(&self.ch[y]);
        let Some((_, first)) = cells.first() else {
            return false;
        };
        let first = first.trim_start_matches(|c: char| MARKS.contains(&c) || c == ' ');
        // a label of several words in columns (`deny   shell(*)`) is drawn over several cells of the row
        let whole = squeeze(&cells.iter().map(|(_, c)| c.as_str()).collect::<Vec<_>>().join(" "));
        self.list.iter().any(|label| match first.split_once(CUT) {
            Some((head, tail)) => label.starts_with(head) && label.ends_with(tail) && !head.is_empty(),
            None => first == label || (cells.len() > 1 && squeeze(label) == whole),
        })
    }
}

// ---- the rules ----

/// Rule 1: no `…` unless the whole text can be read elsewhere on the screen (narrow exceptions are in the report).
pub(super) fn rule_1(shot: &Shot) -> Vec<Violation> {
    let mut out = Vec::new();
    if !shot.drawn() {
        return out;
    }
    let last = shot.last_ink();
    let read_all = shot.ch.iter().any(|r| find_cols(r, "read all").is_some());
    for (y, row) in shot.ch.iter().enumerate() {
        if !row.contains(&CUT) {
            continue;
        }
        let line: String = row.iter().collect();
        let placeholder = line.contains("Ask anything\u{2026}") || line.contains("Run a command\u{2026}") || line.contains("Message ");
        if placeholder || line.contains("ctrl+o read all") || line.contains('\u{2588}') {
            continue;
        }
        let mut bad = false;
        for (i, (_, cell)) in cells_of(row).iter().enumerate() {
            if !cell.contains(CUT) {
                continue;
            }
            let start_cut = y == last && i == 0 && cell.starts_with(CUT);
            let listed = shot.overlay && (i >= 1 || read_all);
            if start_cut || listed || shot.whole_elsewhere(y, cell) {
                continue;
            }
            bad = true;
        }
        if bad {
            out.push(shot.found(1, y, "a cut sign and no way to read the whole text"));
        }
    }
    out
}

/// Rule 2: a blank column follows every mark (the stops of a slider are no marks).
pub(super) fn rule_2(shot: &Shot) -> Vec<Violation> {
    let mut out = Vec::new();
    if !shot.drawn() {
        return out;
    }
    for (y, row) in shot.ch.iter().enumerate() {
        for (x, c) in row.iter().enumerate() {
            if !MARKS.contains(c) {
                continue;
            }
            let next = row.get(x + 1).copied().unwrap_or(' ');
            if next != ' ' && next != TRACK {
                out.push(shot.found(2, y, format!("column {x}: `{c}` stands against `{next}`")));
                break;
            }
        }
    }
    out
}

/// Rule 3: a bar is as high as the ground it stands on.
pub(super) fn rule_3(shot: &Shot) -> Vec<Violation> {
    let mut out = Vec::new();
    if !shot.drawn() {
        return out;
    }
    for (y, row) in shot.ch.iter().enumerate() {
        for (x, c) in row.iter().enumerate() {
            if *c != BAR || !shot.ground[y][x] {
                continue;
            }
            let ground = shot.bg[y][x];
            let above = y > 0 && shot.bg[y - 1][x] == ground && shot.ch[y - 1][x] != BAR;
            let below = y + 1 < shot.rows && shot.bg[y + 1][x] == ground && shot.ch[y + 1][x] != BAR;
            if above || below {
                let side = if above { "above" } else { "below" };
                out.push(shot.found(3, y, format!("column {x}: the ground goes on {side} the bar")));
                break;
            }
        }
    }
    out
}

/// Rule 4: the ground of a block ends in one straight column.
pub(super) fn rule_4(shot: &Shot) -> Vec<Violation> {
    let mut out = Vec::new();
    if !shot.drawn() {
        return out;
    }
    let all: Vec<Vec<(usize, usize)>> = (0..shot.rows).map(|y| shot.runs(y)).collect();
    for (y, pair) in all.windows(2).enumerate() {
        let ragged = pair[0].iter().find_map(|a| pair[1].iter().find(|b| a.0 == b.0 && a.1 != b.1).map(|b| (*a, *b)));
        if let Some((a, b)) = ragged {
            out.push(shot.found(4, y + 1, format!("the ground ends at column {} here and at {} in the row above", b.1, a.1)));
        }
    }
    out
}

/// Rule 5: a tool row has the same columns while it runs and when it has ended.
pub(super) fn rule_5(running: &Shot, ended: &Shot) -> Vec<Violation> {
    let mut out = Vec::new();
    let (Some(a), Some(b)) = (tool_row(running), tool_row(ended)) else {
        out.push(running.found(5, 0, "the tool row is not on the screen, running or ended"));
        return out;
    };
    let gap = usize::from(space::GAP_CELL);
    if (a.mark, a.name, a.target) != (b.mark, b.name, b.target) {
        let why = format!(
            "running: mark {:?} name {} target {}; ended: mark {:?} name {} target {}",
            a.mark, a.name, a.target, b.mark, b.name, b.target
        );
        out.push(ended.found(5, b.y, why));
    }
    for (shot, row, what) in [(running, &a, "running"), (ended, &b, "ended")] {
        let want = row.name + NAME.chars().count() + gap;
        if row.target != want {
            out.push(shot.found(5, row.y, format!("{what}: the target starts at {} and not {gap} columns after the name ({want})", row.target)));
        }
        let end = row.target + TARGET.chars().count() + gap;
        if row.after != Some(end) {
            out.push(shot.found(5, row.y, format!("{what}: the time or result starts at {:?} and not {gap} columns after the target ({end})", row.after)));
        }
    }
    let result_at = b.target + TARGET.chars().count() + gap;
    if find_cols(&ended.ch[b.y], RESULT) != Some(result_at) {
        out.push(ended.found(5, b.y, "the result is not on the tool row, 2 columns after the target"));
    }
    out
}

/// Where the pieces of the row of the tool call stand.
struct ToolRow {
    y: usize,
    mark: Option<usize>,
    name: usize,
    target: usize,
    after: Option<usize>,
}

fn tool_row(shot: &Shot) -> Option<ToolRow> {
    for (y, row) in shot.ch.iter().enumerate() {
        let (Some(target), Some(name)) = (find_cols(row, TARGET), find_cols(row, NAME)) else {
            continue;
        };
        if name >= target {
            continue;
        }
        let mark = row[..name].iter().position(|c| MARKS.contains(c));
        let end = target + TARGET.chars().count();
        let after = row.iter().enumerate().skip(end).find(|(_, c)| **c != ' ').map(|(x, _)| x);
        return Some(ToolRow { y, mark, name, target, after });
    }
    None
}

/// Rule 6: at 60x15 a list shows 5 rows or more (headings count; a list of fewer rows shows them all).
pub(super) fn rule_6(shot: &Shot) -> Vec<Violation> {
    if !shot.drawn() || shot.cols != 60 || shot.rows != 15 || shot.list.is_empty() {
        return Vec::new();
    }
    let want = shot.list.len().min(usize::from(space::MIN_LIST));
    let rows: Vec<usize> = (0..shot.rows).filter(|&y| shot.holds_label(y)).collect();
    if rows.len() >= want {
        return Vec::new();
    }
    let at = rows.first().copied().unwrap_or(0);
    vec![shot.found(6, at, format!("{} list rows shown, {want} wanted of {}", rows.len(), shot.list.len()))]
}

/// Rule 7: text starts in `TEXT` or `ROW_TEXT` and nowhere else (narrow exceptions are in the report).
pub(super) fn rule_7(shot: &Shot) -> Vec<Violation> {
    let mut out = Vec::new();
    if !shot.drawn() {
        return out;
    }
    let size = shot.size();
    let ox = usize::from(size.outer_x());
    let text_at = ox + usize::from(space::TEXT);
    let mut starts = vec![text_at];
    if shot.screen == "conversation" {
        // the rows of a code block stand one indent in
        starts.push(text_at + usize::from(space::GAP_CELL));
    }
    if shot.home {
        let free = size.area_w().saturating_sub(size.home_w());
        starts.push(ox + usize::from(free) / 2 + usize::from(space::TEXT));
    }
    if shot.overlay
        && let Some(px) = shot.panel_x()
    {
        starts.push(px + usize::from(space::ROW_TEXT));
        starts.push(px + usize::from(space::IN) + 2);
    }
    let right_a = shot.cols.saturating_sub(ox + usize::from(space::GAP_R));
    let right_b = text_at + usize::from(space::PROSE);
    let code = bg_of(Token::Panel);
    let mut above: Vec<usize> = Vec::new();
    for (y, row) in shot.ch.iter().enumerate() {
        let Some(start) = shot.text_start(y) else {
            continue;
        };
        let cells = cells_of(row);
        let columns: Vec<usize> = cells.iter().map(|(x, _)| *x).collect();
        let end = row.iter().rposition(|c| *c != ' ').map_or(0, |p| p + 1);
        let fine = starts.contains(&start)
            || (!shot.overlay && shot.bg[y][start] == code)
            || above.contains(&start)
            || (columns.len() == 1 && (end == right_a || end == right_b))
            || is_banner(row, start);
        if columns.len() >= 2 {
            above = columns;
        }
        if !fine {
            out.push(shot.found(7, y, format!("the text starts at column {start}; allowed: {starts:?}")));
        }
    }
    out
}

/// The paths of the settings the engine knows: a row that shows one shows a raw key.
static KEYS: LazyLock<HashSet<&'static str>> = LazyLock::new(|| Registry::shared().all().iter().map(|k| k.path).filter(|p| !p.contains('*')).collect());

const EXTENSIONS: [&str; 14] = ["rs", "md", "toml", "json", "ts", "js", "py", "txt", "log", "lock", "yml", "yaml", "sh", "db"];

fn raw_key(row: &str) -> Option<String> {
    let words = row.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.')).filter(|w| w.contains('.'));
    for word in words {
        let word = word.trim_matches('.');
        if KEYS.contains(word) {
            return Some(word.to_owned());
        }
        let last = word.rsplit('.').next().unwrap_or("");
        let dotted = word.contains('.') && word.contains('_') && !word.contains("..");
        let lower = word.chars().next().is_some_and(|c| c.is_ascii_lowercase());
        if dotted && lower && !EXTENSIONS.contains(&last) {
            return Some(word.to_owned());
        }
    }
    None
}

fn choice_list(row: &str) -> bool {
    let bars = row.split_whitespace().any(|w| {
        w.matches('|').count() >= 2 && w.chars().all(|c| c.is_ascii_lowercase() || matches!(c, '|' | '_' | '-' | '(' | ')'))
    });
    bars || row.contains("one of:") || (row.contains("one of ") && row.matches(',').count() >= 2)
}

fn zero_percent(row: &str) -> bool {
    let chars: Vec<char> = row.chars().collect();
    chars.windows(2).enumerate().any(|(i, w)| w[0] == '0' && w[1] == '%' && (i == 0 || !(chars[i - 1].is_ascii_digit() || chars[i - 1] == '.')))
}

/// Rule 8: no raw key (`a.b_c`), no raw choice list, no `0%` with an unknown window.
pub(super) fn rule_8(shot: &Shot) -> Vec<Violation> {
    let mut out = Vec::new();
    for y in 0..shot.rows {
        let text = shot.text(y);
        if let Some(key) = raw_key(&text) {
            out.push(shot.found(8, y, format!("the raw key `{key}`")));
        } else if choice_list(&text) {
            out.push(shot.found(8, y, "a raw list of choices"));
        } else if shot.profile == "unknown window" && zero_percent(&text) {
            out.push(shot.found(8, y, "`0%` with a window that is not known"));
        }
    }
    out
}
