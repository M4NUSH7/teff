//! The full-frame screen and its event loop: one synchronized frame per pass.

#![allow(dead_code, reason = "the screen setting of phase 43 calls `run`")]

use std::cell::RefCell;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind};
use crossterm::terminal::enable_raw_mode;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Position, Rect, Size};
use ratatui::{Terminal, TerminalOptions, Viewport};
use teff_core::protocol::{Decision, Event, FrontEnd, Op, PermissionMode};
use tokio::sync::mpsc;

use super::activity::{ActivityKey, ActivityState, Tab};
use super::app::App;
use super::block::{Action, Block, FooterState, Keyed, UserState};
use super::blocks::{self, Store};
use super::dialog::{self, Dialog, DialogStack};
use super::find::{self, Find};
use super::frame::{self, FrameParts, Geometry, Rows};
use super::handover::{self, Keys};
use super::prompt_box::{self, Question, QuestionKey};
use super::scroll::{self, ScrollState};
use super::term::{self, SizeState};
use super::theme::Token;
use super::welcome::Welcome;
use super::{Guard, Output, Shared, ShellInfo, SizeSource, alt, cmdpalette, complete, copy, home, io_err, replay, select, stats_view, theme};
use crate::transcript::Line;

/// What `run` returns on a terminal that cannot switch to the alternate screen.
const NEEDS_ANSI: &str = "the full-frame screen needs a terminal with escape sequences";

// [SOT:tui:full] a fullscreen terminal over a shared backend; no tail, no wrap cache, no inserted lines
/// The full-frame screen over `B`.
pub struct FullScreen<B: Backend> {
    backend: Shared<B>,
    term: Terminal<Shared<B>>,
}

/// What the screen keeps between passes besides the app.
#[derive(Default)]
pub struct FullState {
    pub store: Store,
    pub scroll: ScrollState,
    pub find: Find,
    pub copy: super::copy::Copy,
    pub dialogs: DialogStack,
    pub activity: ActivityState,
    /// A terminal hand-over was asked for; the loop runs it.
    terminal: bool,
    /// The folder a handed-over terminal starts in.
    root: PathBuf,
    /// Where the conversation of a resumed session is read; `None` in a run without a store.
    pub history: Option<History>,
    /// The id of the session on the screen, to tell a resume from the first start.
    session: Option<String>,
    /// The loop writes the title of the terminal window.
    titled: bool,
}

/// The place of the stored conversations, set by the launch before the screen runs.
static HISTORY: OnceLock<History> = OnceLock::new();

/// Tells the screen where the conversations are stored; the first call counts.
pub fn use_history(history: History) {
    let _ = HISTORY.set(history);
}

/// The place of the stored conversations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct History {
    pub db: PathBuf,
    pub folder: PathBuf,
}

/// What a key came to at the screen.
enum Routed {
    /// Nothing took it: the app does.
    Pass,
    /// Taken, no op.
    Taken,
    /// Taken, with these ops.
    Ops(Vec<Op>),
    /// The screen runs this action.
    Do(Action),
}

impl From<Keyed> for Routed {
    fn from(keyed: Keyed) -> Routed {
        match keyed {
            Keyed::Pass => Routed::Pass,
            Keyed::Taken => Routed::Taken,
            Keyed::Do(action) => Routed::Do(action),
        }
    }
}

/// The layout of one frame at one terminal size.
struct Laid {
    geometry: Geometry,
    rows: Rows,
    first: usize,
    following: bool,
    scrolled: bool,
}

/// Whether `op` is `/agents` with no argument, which the full screen shows as the activity panel once the engine has announced the command.
fn opens_panel(app: &App, op: &Op) -> bool {
    match op {
        Op::SlashCommand { name, args } => args.trim().is_empty() && complete::target(&app.commands, name, "").as_deref() == Some("agents"),
        _ => false,
    }
}

impl FullState {
    pub fn new() -> FullState {
        FullState { root: PathBuf::from("."), ..FullState::default() }
    }

    /// Takes one engine event into the app and the store; `replay` joins the store after the first `SessionStarted`, once.
    pub fn event(&mut self, app: &mut App, ev: &Event, replay: &mut Vec<Block>) {
        let lines = app.on_event(ev);
        self.take_lines(app, lines);
        if let Event::SessionStarted { session, .. } = ev {
            for block in replay.drain(..) {
                self.store.push(block);
            }
            // another id than the one on the screen: a resume inside teff
            if self.session.replace(session.0.clone()).is_some_and(|shown| shown != session.0) {
                self.resume_history(&session.0);
            }
        }
    }

    // [SOT:tui:resume-history] a session that starts after the first one brings its stored conversation, then a faint `resumed` row
    /// Draws the stored conversation of session `id` in place of what the screen shows; nothing happens for a session with none.
    fn resume_history(&mut self, id: &str) {
        let Some(history) = self.history.clone() else { return };
        let blocks = match replay::load(&history.db, id, &history.folder) {
            Ok(blocks) => blocks,
            Err(e) => vec![replay::note(format!("could not read the earlier transcript: {e}"))],
        };
        if blocks.is_empty() {
            return;
        }
        self.store.clear();
        self.scroll = ScrollState::default();
        for block in blocks {
            self.store.push(block);
        }
        self.store.push(replay::resumed());
    }

    /// The layout for a terminal of `size`: the rects, the window of the conversation, and whether the
    /// window is scrolled away from the end (which keeps a status row for the rows below).
    fn lay_out(&mut self, app: &App, size: Size, now: Instant) -> Option<Laid> {
        let geometry = frame::geometry(Rect::new(0, 0, size.width, size.height))?;
        let body = geometry.body;
        let bottom = frame::bottom_height(app, &self.activity, body.width, size.height);
        let (_, rows) = frame::arrange(app, body, bottom, false, now);
        let (first, following) = self.scroll.window(&mut self.store, body.width, rows.transcript.height);
        if following {
            return Some(Laid { geometry, rows, first, following, scrolled: false });
        }
        let (_, rows) = frame::arrange(app, body, bottom, true, now);
        let (first, following) = self.scroll.window(&mut self.store, body.width, rows.transcript.height);
        Some(Laid { geometry, rows, first, following, scrolled: true })
    }

    /// The width and rows of the conversation on a terminal of `size`, which a key or a paste moves through.
    fn stream_size(&mut self, app: &App, size: Size, now: Instant) -> (u16, u16) {
        self.lay_out(app, size, now)
            .map_or((size.width, size.height), |laid| (laid.geometry.body.width, laid.rows.transcript.height))
    }

    /// Routes one key (ctrl+c, dialog, find, copy, question, menu, stats, panel, chords, scroll, app) and
    /// returns the ops it asks for.
    pub fn key(&mut self, app: &mut App, key: KeyEvent, size: Size, now: Instant) -> Vec<Op> {
        // a release must not type a second time into a dialog or the find bar
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }
        let (width, height) = self.stream_size(app, size, now);
        let quit = key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c');
        let routed = if quit {
            Routed::Pass
        } else {
            match self.dialogs.on_key(key) {
                Keyed::Pass => self.screen_key(app, key, width, height),
                keyed => keyed.into(),
            }
        };
        let ops = match routed {
            Routed::Taken => Vec::new(),
            Routed::Ops(ops) => ops,
            Routed::Do(action) => self.act(app, action, width, height),
            Routed::Pass => {
                let out = app.on_key(key, now);
                self.take_lines(app, out.lines);
                out.ops
            }
        };
        // a message or a command that was sent shows at the end of the conversation
        if ops.iter().any(|op| matches!(op, Op::UserPrompt { .. } | Op::SlashCommand { .. } | Op::AgentPrompt { .. })) {
            self.scroll.top = None;
        }
        self.route_ops(app, ops)
    }

    /// One notch of the mouse wheel: an open list or output moves by 3 rows, else the conversation scrolls 3 rows.
    pub fn wheel(&mut self, app: &mut App, up: bool, size: Size, now: Instant) -> Vec<Op> {
        if !self.dialogs.is_empty() {
            return Vec::new();
        }
        let (width, height) = self.stream_size(app, size, now);
        let step = KeyEvent::new(if up { KeyCode::Up } else { KeyCode::Down }, KeyModifiers::NONE);
        let mut ops = Vec::new();
        if app.menu.is_some() {
            for _ in 0..scroll::WHEEL_ROWS {
                if let Some(menu) = app.menu.as_mut() {
                    let reaction = select::on_key(&mut app.select, menu, step);
                    ops.extend(app.menu_reaction(reaction));
                }
            }
        } else if app.stats.is_some() {
            for _ in 0..scroll::WHEEL_ROWS {
                if let Some(stats) = app.stats.as_mut() {
                    ops.extend(stats_view::on_key(stats, step));
                }
            }
        } else if self.activity.open {
            for _ in 0..scroll::WHEEL_ROWS {
                // Up on the first row of the list would close the panel
                if up && self.activity.cursor == 0 && self.activity.output.is_none() {
                    break;
                }
                if let ActivityKey::Ops(more) = self.activity.on_key(app, step) {
                    ops.extend(more);
                }
            }
        } else {
            self.scroll.wheel(up, &mut self.store, width, height);
        }
        ops
    }

    /// Routes a paste: into the open palette or find query, else into the app; a notice and copy mode drop it.
    pub fn paste(&mut self, app: &mut App, text: &str, size: Size, now: Instant) {
        let (width, height) = self.stream_size(app, size, now);
        let typed = text
            .chars()
            .filter(|c| !c.is_control())
            .map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        match self.dialogs.top_mut() {
            Some(Dialog::Palette(palette)) => {
                for key in typed {
                    palette.on_key(key);
                }
            }
            Some(Dialog::Notice { .. }) => {}
            None if self.find.is_open() => {
                for key in typed {
                    self.find.on_key(key, &mut self.store, width, height, &mut self.scroll);
                }
            }
            None if self.copy.is_open() => {}
            None => app.on_paste(text),
        }
    }

    /// Puts finished lines in the store; a fresh session empties it first.
    fn take_lines(&mut self, app: &mut App, lines: Vec<Line>) {
        if app.take_fresh_screen() {
            self.store.clear();
            self.scroll = ScrollState::default();
        }
        // a fresh session makes a new builder, so the sink is asked for every time
        let sink = app.builder.enable_sink();
        blocks::ingest(&mut self.store, &sink, lines);
    }

    /// What the screen does with a key no dialog took, in order: find, copy, a question, the menu, the
    /// stats screen, the activity panel, the chords, the scroll keys. `Pass` sends it to the app.
    fn screen_key(&mut self, app: &mut App, key: KeyEvent, width: u16, height: u16) -> Routed {
        if self.find.is_open() {
            return self.find.on_key(key, &mut self.store, width, height, &mut self.scroll).into();
        }
        if self.copy.is_open() {
            return self.copy.on_key(key, &mut self.store, width, height, &mut self.scroll, &mut copy::system_clip).into();
        }
        if let Some(question) = app.question() {
            let mut ops = Vec::new();
            // esc answers the question of the screen itself with its last button: Not now, Stay
            if key.code == KeyCode::Esc && key.modifiers.is_empty() && app.asking.is_some() {
                if let Some((last, _)) = question.buttons.last() {
                    ops = app.answer(*last);
                }
                return Routed::Ops(ops);
            }
            match prompt_box::question_key(&question, app.ask_choice, app.ask_since, key, Instant::now()) {
                QuestionKey::Press(button) => ops = app.answer(button),
                QuestionKey::Move(choice) => app.ask_choice = Some(choice),
                QuestionKey::Ignored => {}
            }
            return Routed::Ops(ops);
        }
        if let Some(menu) = app.menu.as_mut() {
            let reaction = select::on_key(&mut app.select, menu, key);
            return Routed::Ops(app.menu_reaction(reaction));
        }
        if let Some(stats) = app.stats.as_mut() {
            return Routed::Ops(stats_view::on_key(stats, key).into_iter().collect());
        }
        if self.activity.open {
            match self.activity.on_key(app, key) {
                ActivityKey::Pass => {}
                ActivityKey::Taken => return Routed::Taken,
                ActivityKey::Ops(ops) => return Routed::Ops(ops),
                ActivityKey::Do(action) => return Routed::Do(action),
                ActivityKey::Focus(agent) => {
                    self.activity.open = false;
                    let lines = app.focus_on(&agent);
                    self.take_lines(app, lines);
                    return Routed::Taken;
                }
                ActivityKey::Reply(agent) => {
                    self.activity.open = false;
                    if let Some(pending) = app.agents.get(&agent).and_then(|l| l.pending.clone()) {
                        app.pending_key(&pending, 'r');
                    }
                    return Routed::Taken;
                }
                ActivityKey::Answer(agent, decision) => {
                    let letter = if matches!(decision, Decision::Approve) { 'y' } else { 'n' };
                    let pending = app.agents.get(&agent).and_then(|l| l.pending.clone());
                    return Routed::Ops(pending.and_then(|p| app.pending_key(&p, letter)).into_iter().collect());
                }
            }
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // ctrl with alt is AltGr, which types a character
        let chord = ctrl && !key.modifiers.contains(KeyModifiers::ALT);
        if chord && !app.input.text().starts_with('!') {
            match key.code {
                KeyCode::Char('p') => {
                    self.dialogs.push(cmdpalette::open(&app.commands));
                    return Routed::Taken;
                }
                KeyCode::Char('f') => return Routed::Do(Action::Find),
                KeyCode::Char('y') => return Routed::Do(Action::CopyMode),
                KeyCode::Char('t') => return Routed::Do(Action::Activity),
                _ => {}
            }
        }
        if key.code == KeyCode::Enter && key.modifiers.is_empty() && app.input.text().trim() == "/" {
            app.input.clear();
            self.dialogs.push(cmdpalette::open(&app.commands));
            return Routed::Taken;
        }
        if app.input.is_empty() || (ctrl && matches!(key.code, KeyCode::Home | KeyCode::End)) {
            return self.scroll.on_key(key, &mut self.store, width, height).into();
        }
        Routed::Pass
    }

    /// Runs what a key or a palette row asked for.
    fn act(&mut self, app: &mut App, action: Action, width: u16, height: u16) -> Vec<Op> {
        match action {
            Action::Slash(name) => {
                // `new` and `clear` go through the app, which then expects a fresh screen
                if matches!(complete::target(&app.commands, &name, "").as_deref(), Some("new" | "clear")) {
                    let out = app.submit(format!("/{name}"));
                    self.take_lines(app, out.lines);
                    return out.ops;
                }
                return vec![Op::SlashCommand { name, args: String::new() }];
            }
            Action::Mode => {
                let mode = match app.mode {
                    PermissionMode::Manual => PermissionMode::Auto,
                    PermissionMode::Auto | PermissionMode::Yolo => PermissionMode::Manual,
                };
                return vec![Op::SetMode { mode }];
            }
            Action::Find => self.find.open(),
            Action::CopyMode => {
                let (first, _) = self.scroll.window(&mut self.store, width, height);
                let end = (first + usize::from(height)).min(self.store.count(width));
                self.copy.open(end.saturating_sub(1));
            }
            Action::Top => {
                let top = KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL);
                self.scroll.on_key(top, &mut self.store, width, height);
            }
            Action::Bottom => self.scroll.top = None,
            Action::Activity => self.open_activity(app),
            Action::Terminal => self.terminal = !app.refuse_terminal(),
        }
        Vec::new()
    }

    /// Opens the activity panel.
    fn open_activity(&mut self, app: &App) {
        self.activity.open(app);
        self.activity.open = true;
    }

    /// Takes `/agents` with no argument out of `ops` and shows the activity panel on its first tab instead.
    fn route_ops(&mut self, app: &App, ops: Vec<Op>) -> Vec<Op> {
        let mut kept = Vec::with_capacity(ops.len());
        for op in ops {
            if opens_panel(app, &op) {
                self.open_activity(app);
                self.activity.tab = Tab::Subagents;
                self.activity.cursor = 0;
            } else {
                kept.push(op);
            }
        }
        kept
    }

    /// True once after a hand-over of the terminal was asked for.
    fn take_terminal(&mut self) -> bool {
        std::mem::take(&mut self.terminal)
    }

    /// What one frame shows, laid out for `size`; empty below the floor, where only the notice is drawn.
    fn parts(&mut self, app: &App, size: Size, now: Instant) -> FrameParts {
        if let Some(seconds) = app.pause_seconds() {
            self.store.set_paused_seconds(seconds);
        }
        let empty = FrameParts {
            tail: Vec::new(),
            following: true,
            scrolled: false,
            below: 0,
            home: false,
            activity: self.activity.clone(),
            footer: FooterState::Keys,
        };
        let Some(laid) = self.lay_out(app, size, now) else {
            return empty;
        };
        let width = laid.geometry.body.width;
        let height = laid.rows.transcript.height;
        let mut tail = self.scroll.visible(&mut self.store, width, height);
        if self.find.is_open() {
            find::highlight(&mut tail, &self.find.query);
        }
        if self.copy.is_open() {
            self.copy.mark(&mut tail, laid.first);
        }
        // messages that wait for their turn stand under the answer, until their turn makes them blocks
        if laid.following {
            for text in &app.queued {
                let waiting = Block::User { text: text.clone(), agent: None, state: UserState::Queued };
                if !tail.is_empty() {
                    tail.push(Default::default());
                }
                tail.extend(blocks::layout(&waiting, width));
            }
        }
        let below = self.store.count(width).saturating_sub(laid.first + usize::from(height));
        let footer = if self.find.is_open() {
            let count = self.matching_rows(width);
            FooterState::Custom(self.find.bar(count, laid.rows.foot.width))
        } else if self.copy.is_open() {
            FooterState::Custom(self.copy.bar(laid.rows.foot.width))
        } else {
            FooterState::Keys
        };
        let home = home::shows(app, &self.store);
        FrameParts { tail, following: laid.following, scrolled: laid.scrolled, below, home, activity: self.activity.clone(), footer }
    }

    /// The rows that contain the find query, ASCII case-insensitive.
    fn matching_rows(&mut self, width: u16) -> usize {
        if self.find.query.is_empty() {
            return 0;
        }
        let needle = self.find.query.to_ascii_lowercase();
        self.store.plain(width).iter().filter(|row| row.to_ascii_lowercase().contains(&needle)).count()
    }
}

impl<B: Backend> FullScreen<B> {
    /// A screen whose size comes from `source`, so a test can change it between passes.
    pub fn new_with(backend: B, source: SizeSource) -> io::Result<Self> {
        let state = Rc::new(RefCell::new(SizeState::new(source)));
        let backend = Shared(Rc::new(RefCell::new(backend)), state, Rc::default());
        let size = backend.read_size();
        backend.2.set(Some(size));
        let term = Terminal::with_options(backend.clone(), TerminalOptions { viewport: Viewport::Fullscreen });
        backend.2.set(None);
        Ok(FullScreen { term: term.map_err(io_err)?, backend })
    }

    /// The terminal size now, read from the source at every call.
    pub fn read_size(&self) -> Size {
        self.backend.read_size()
    }

    // [SOT:tui:resize-full] one pass: read the size once, lay the frame out for it, draw one synchronized block
    /// Draws one frame laid out for the size read now.
    pub fn draw(&mut self, app: &App, state: &mut FullState, now: Instant) -> io::Result<()> {
        let size = self.read_size();
        self.draw_at(size, app, state, now)
    }

    /// `draw` for the size the caller already read: the backend answers it, so ratatui cannot resize mid-frame.
    fn draw_at(&mut self, size: Size, app: &App, state: &mut FullState, now: Instant) -> io::Result<()> {
        let body = frame::geometry(Rect::new(0, 0, size.width, size.height)).map(|g| g.body);
        let parts = state.parts(app, size, now);
        let before = self.backend.2.replace(Some(size));
        let mut held = term::hold(false);
        let drawn = self
            .term
            .draw(|f| {
                frame::draw(f, app, &parts, now);
                // the palette stands over the whole terminal, as the menus do
                if body.is_some() {
                    let whole = f.area();
                    dialog::draw(f, whole, &state.dialogs);
                }
            })
            .map(|_| ())
            .map_err(io_err);
        // a height shrink pushes the rows above a low cursor into the scrollback, so the hidden cursor goes home
        let homed = self.backend.set_cursor_position(Position::ORIGIN).map_err(io_err);
        held.release();
        let flushed = self.backend.flush().map_err(io_err);
        drop(held);
        self.backend.2.set(before);
        drawn.and(homed).and(flushed)
    }

    /// Forgets what the terminal shows: the next draw writes every cell.
    pub fn clear(&mut self) -> io::Result<()> {
        self.term.clear().map_err(io_err)
    }

    /// Ends the screen: the cursor is left to the exit print.
    pub fn finish(&mut self) -> io::Result<()> {
        self.term.show_cursor().map_err(io_err)
    }
}

// [SOT:tui:loop-full] engine events, terminal events and a 100 ms tick; one pass reads the size and draws once
/// The event loop of the full-frame screen; `replay` is pushed after the first welcome.
pub async fn drive_full<B: Backend>(
    screen: &mut FullScreen<B>,
    front: FrontEnd,
    info: ShellInfo,
    keys: mpsc::UnboundedReceiver<CtEvent>,
    welcome: Option<Welcome>,
    replay: Vec<Block>,
) -> io::Result<()> {
    let keys = Keys::from_channel(keys);
    drive_state(screen, &mut FullState::new(), front, info, keys, welcome, replay).await
}

/// `drive_full` over a state the caller keeps, so the transcript outlives the loop.
async fn drive_state<B: Backend>(
    screen: &mut FullScreen<B>,
    state: &mut FullState,
    mut front: FrontEnd,
    info: ShellInfo,
    mut keys: Keys,
    welcome: Option<Welcome>,
    mut replay: Vec<Block>,
) -> io::Result<()> {
    let mut app = App::new(&info);
    app.full = true;
    app.builder.enable_sink();
    app.set_welcome(welcome);
    let mut seen = screen.read_size();
    app.set_width(seen.width);
    // about 10 frames a second, drawn only while something moves (a turn, a notice)
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    if let Some(prompt) = info.initial_prompt {
        let out = app.submit(prompt);
        // on a resume the echo is the newest message, so it waits behind the replayed history
        if replay.is_empty() {
            state.take_lines(&mut app, out.lines);
        } else {
            let sink = app.builder.enable_sink();
            replay.extend(blocks::resolve(&sink, out.lines));
        }
        for op in out.ops {
            if front.ops.send(op).await.is_err() {
                app.ended = true;
            }
        }
    }
    screen.draw_at(seen, &app, state, Instant::now())?;
    // the text screens are asked for once, after the first session starts
    let mut screens_asked = false;
    // the title the terminal window shows now
    let mut shown_title = String::new();
    while !app.ended {
        let mut event = None;
        let mut pressed = None;
        let mut pasted = None;
        let mut wheel = None;
        let mut redraw = true;
        tokio::select! {
            ev = front.events.recv() => {
                let Some(ev) = ev else { break };
                event = Some(ev);
            }
            ct = keys.recv() => {
                let Some(ct) = ct else { break };
                match ct {
                    CtEvent::Key(key) => pressed = Some(key),
                    CtEvent::Paste(text) => pasted = Some(text),
                    // the size is read below, so the event only has to wake the loop
                    CtEvent::Resize(w, h) => term::trace(|| format!("resize event {w}x{h}")),
                    CtEvent::Mouse(mouse) => match mouse.kind {
                        MouseEventKind::ScrollUp => wheel = Some(true),
                        MouseEventKind::ScrollDown => wheel = Some(false),
                        _ => redraw = false,
                    },
                    _ => redraw = false,
                }
            }
            _ = tick.tick() => redraw = app.tick(Instant::now()),
        }
        // the pass reads the size once; the width, the key and the draw share it
        let size = screen.read_size();
        let resized = size != seen;
        seen = size;
        app.set_width(size.width);
        let mut ops = Vec::new();
        while let Some(ev) = event {
            if !screens_asked && matches!(ev, Event::SessionStarted { .. }) {
                screens_asked = true;
                ops.push(Op::Screens { on: true });
            }
            state.event(&mut app, &ev, &mut replay);
            event = front.events.try_recv().ok();
        }
        if let Some(text) = pasted {
            state.paste(&mut app, &text, size, Instant::now());
        }
        if let Some(key) = pressed {
            ops.extend(state.key(&mut app, key, size, Instant::now()));
        }
        if let Some(up) = wheel {
            ops.extend(state.wheel(&mut app, up, size, Instant::now()));
        }
        if state.activity.open {
            ops.extend(state.activity.tick(&app, Instant::now()));
        }
        for op in ops {
            if front.ops.send(op).await.is_err() {
                app.ended = true;
            }
        }
        if state.titled {
            set_title(&mut shown_title, &app.title());
        }
        if state.take_terminal() {
            hand_over(screen, state, &mut keys)?;
            redraw = true;
        }
        if !app.ended && (redraw || resized) {
            screen.draw_at(size, &app, state, Instant::now())?;
        }
    }
    // a loop that ends before the first `SessionStarted` still owes the exit print the history
    for block in replay.drain(..) {
        state.store.push(block);
    }
    let mut rest = app.commit_diff();
    rest.extend(app.builder.flush());
    state.take_lines(&mut app, rest);
    // an ended session is followed by the exit print: no frame to draw
    if !app.ended {
        screen.draw(&app, state, Instant::now())?;
    }
    Ok(())
}

/// Writes `title` as the title of the terminal window when it differs from the one shown.
fn set_title(shown: &mut String, title: &str) {
    if shown.as_str() == title {
        return;
    }
    let clean: String = title.chars().filter(|c| !c.is_control()).collect();
    let mut out = io::stdout();
    let _ = write!(out, "\x1b]0;{clean}\x07");
    let _ = out.flush();
    title.clone_into(shown);
}

/// Gives the terminal to a shell started in the state's `root`, takes it back, and has the next frame drawn whole.
fn hand_over<B: Backend>(screen: &mut FullScreen<B>, state: &mut FullState, keys: &mut Keys) -> io::Result<()> {
    let mut out = io::stdout();
    // the wheel reports must be off while a shell has the terminal
    let _ = alt::mouse_off_to(&mut out);
    let result = handover::run(keys, &mut out, &state.root, |mut command| command.status().map(|_| ()));
    let _ = alt::mouse_on(&mut out);
    if let Err(why) = result {
        state.dialogs.push(Dialog::Notice { title: "Terminal".to_owned(), rows: vec![why] });
    }
    screen.clear()
}

/// The launch erase, then the alternate-screen enter; returns what `alt::enter` returns.
pub(crate) fn launch_prelude<W: Write>(out: &mut W, clear_on_start: bool, clear_scrollback: bool, ansi: bool) -> io::Result<bool> {
    term::erase_for_launch(out, clear_on_start, clear_scrollback, ansi)?;
    alt::enter(out, ansi)
}

/// Runs the full-frame screen on the real terminal until the session ends or the event channel closes.
pub async fn run(front: FrontEnd, info: ShellInfo, dir: &Path, clear_scrollback: bool, replay: Vec<Block>) -> io::Result<()> {
    let at = dir.to_path_buf();
    let welcome = tokio::task::spawn_blocking(move || super::welcome_for(&at))
        .await
        .map_err(io_err)?;
    term::trace_init();
    term::arm();
    // the guard comes first, so every early return leaves the alternate screen and raw mode
    let _guard = Guard::new(|| {
        alt::restore();
        term::restore();
    });
    if !launch_prelude(&mut io::stdout(), info.clear_on_start, clear_scrollback, term::ansi())? {
        return Err(io::Error::other(NEEDS_ANSI));
    }
    alt::mouse_on(&mut io::stdout())?;
    enable_raw_mode()?;
    crossterm::execute!(io::stdout(), crossterm::event::EnableBracketedPaste)?;
    let mut screen = FullScreen::new_with(CrosstermBackend::new(Output::new(io::stdout())), SizeSource::Backend)?;
    let keys = Keys::spawn();
    let mut state = FullState { root: dir.to_path_buf(), history: HISTORY.get().cloned(), titled: true, ..FullState::new() };
    let result = drive_state(&mut screen, &mut state, front, info, keys, Some(welcome), replay).await;
    let _ = screen.finish();
    let color = !matches!(theme::depth(), theme::Depth::None);
    // the wheel reports go off before the screen is left
    let _ = alt::mouse_off_to(&mut io::stdout());
    if finish_to(&mut io::stdout(), &mut state.store, screen.read_size(), color).is_ok() {
        // already left: clear the mark so the guard does not leave twice and move the cursor back
        let _ = alt::leave_to(&mut io::sink());
    }
    term::restore();
    result
}

/// Asks whether to trust the project's `.teff/` on a first screen of its own, before the session starts; `esc` and Not now are no.
pub async fn ask_trust(summary: &[String], dir: &Path, clear_on_start: bool) -> io::Result<bool> {
    term::arm();
    // the guard comes first, so every early return leaves the alternate screen and raw mode
    let _guard = Guard::new(|| {
        alt::restore();
        term::restore();
    });
    if !launch_prelude(&mut io::stdout(), clear_on_start, false, term::ansi())? {
        return Err(io::Error::other(NEEDS_ANSI));
    }
    enable_raw_mode()?;
    let mut screen = FullScreen::new_with(CrosstermBackend::new(Output::new(io::stdout())), SizeSource::Backend)?;
    let mut keys = Keys::spawn();
    let info = ShellInfo { subagents_max: 0, style: teff_core::protocol::OutputStyle::Efficient, initial_prompt: None, clear_on_start, resize_settle_ms: 0 };
    let mut state = FullState { root: dir.to_path_buf(), ..FullState::new() };
    let mut app = trust_app(&info, summary, dir);
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    while app.trust_answer().is_none() {
        let size = screen.read_size();
        app.set_width(size.width);
        screen.draw_at(size, &app, &mut state, Instant::now())?;
        tokio::select! {
            ct = keys.recv() => match ct {
                Some(CtEvent::Key(key)) => {
                    if trust_key(&mut state, &mut app, key, size, Instant::now()) {
                        return Ok(false);
                    }
                }
                Some(_) => {}
                None => return Ok(false),
            },
            _ = tick.tick() => {}
        }
    }
    let _ = screen.finish();
    Ok(app.trust_answer() == Some(true))
}

/// The app of the first screen with the trust question up; keys typed before it came up are ignored for `ASK_DELAY`.
pub(super) fn trust_app(info: &ShellInfo, summary: &[String], dir: &Path) -> App {
    let mut app = App::new(info);
    app.full = true;
    app.builder.enable_sink();
    app.asking = Some(trust_question(summary, dir));
    app.ask_since = Some(Instant::now());
    app
}

/// True when `key` ends the trust question as a no: ctrl+d, or a second ctrl+c that the app turns into a shutdown.
pub(super) fn trust_key(state: &mut FullState, app: &mut App, key: KeyEvent, size: Size, now: Instant) -> bool {
    if key.kind != KeyEventKind::Release && key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('d') {
        return true;
    }
    state.key(app, key, size, now).contains(&Op::Shutdown)
}

/// The question of the first screen: what the project adds and the two answers.
fn trust_question(summary: &[String], dir: &Path) -> Question {
    let reason = match summary {
        [] => "adds files that can run commands".to_owned(),
        [one] => format!("adds {one}, which can run commands"),
        [first, rest @ ..] => format!("adds {first} and {} more that can run commands", rest.len()),
    };
    Question {
        title: "Trust this project?".to_owned(),
        subject: dir.join(".teff").display().to_string(),
        reason,
        buttons: vec![('y', "Trust".to_owned()), ('n', "Not now".to_owned())],
        due: None,
        accent: Token::Warn,
    }
}

/// Writes `alt::LEAVE` itself (not through the process-wide mark), then every row of the store at `size.width`, as `run` does on exit.
pub fn finish_to<W: Write>(out: &mut W, store: &mut Store, size: Size, color: bool) -> io::Result<()> {
    out.write_all(alt::LEAVE)?;
    alt::print_rows(out, store.rows(size.width), color)?;
    out.flush()
}

#[cfg(test)]
#[path = "tests/f43_19_review_fixes.rs"]
mod f43_19_review_fixes;
