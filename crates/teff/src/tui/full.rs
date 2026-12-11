//! The full-frame screen and its event loop: one synchronized frame per pass.

#![allow(dead_code, reason = "the screen setting of phase 43 calls `run`")]

use std::cell::RefCell;
use std::io::{self, Write};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::terminal::enable_raw_mode;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Position, Rect, Size};
use ratatui::{Terminal, TerminalOptions, Viewport};
use teff_core::protocol::{Event, FrontEnd, Op, PermissionMode};
use tokio::sync::mpsc;

use super::app::App;
use super::block::{Action, Block, FooterState, Keyed, SidebarMode};
use super::blocks::{self, Store};
use super::dialog::{self, Dialog, DialogStack};
use super::find::{self, Find};
use super::frame::{self, FrameParts, Geometry};
use super::scroll::ScrollState;
use super::sidebar::{self, SidebarState};
use super::term::{self, SizeState};
use super::welcome::Welcome;
use super::{Guard, Output, Shared, ShellInfo, SizeSource, alt, cmdpalette, complete, copy, io_err, theme, view};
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
    pub sidebar: SidebarState,
}

/// The rows of the transcript rect that the stream shows above the prompt chrome.
fn stream_rows(app: &App, rect: Rect, now: Instant) -> u16 {
    let chrome = view::Plan::new_full(app, rect.width, rect.height, now).chrome_height();
    rect.height.saturating_sub(chrome)
}

/// The width and rows of the stream on a terminal of `size`, which a key or a paste moves through.
fn stream_size(app: &App, mode: SidebarMode, size: Size, now: Instant) -> (u16, u16) {
    let area = Rect::new(0, 0, size.width, size.height);
    frame::geometry(area, mode)
        .map_or((size.width, size.height), |g| (g.transcript.width, stream_rows(app, g.transcript, now)))
}

impl FullState {
    pub fn new() -> FullState {
        FullState::default()
    }

    /// Takes one engine event into the app and the store; `replay` joins the store after the first `SessionStarted`, once.
    pub fn event(&mut self, app: &mut App, ev: &Event, replay: &mut Vec<Block>) {
        let lines = app.on_event(ev);
        self.take_lines(app, lines);
        if matches!(ev, Event::SessionStarted { .. }) {
            for block in replay.drain(..) {
                self.store.push(block);
            }
        }
    }

    /// Routes one key (dialog, find, copy, palette keys, scroll, app) and returns the ops it asks for.
    pub fn key(&mut self, app: &mut App, key: KeyEvent, size: Size, now: Instant) -> Vec<Op> {
        // a release must not type a second time into a dialog or the find bar
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }
        let (width, height) = stream_size(app, self.sidebar.mode(size.width), size, now);
        let keyed = match self.dialogs.on_key(key) {
            Keyed::Pass => self.screen_key(app, key, width, height),
            keyed => keyed,
        };
        match keyed {
            Keyed::Taken => Vec::new(),
            Keyed::Do(action) => self.act(app, action, size.width, width, height),
            Keyed::Pass => {
                let out = app.on_key(key, now);
                self.take_lines(app, out.lines);
                out.ops
            }
        }
    }

    /// Routes a paste: into the open palette or find query, else into the app; a notice and copy mode drop it.
    pub fn paste(&mut self, app: &mut App, text: &str, size: Size, now: Instant) {
        let (width, height) = stream_size(app, self.sidebar.mode(size.width), size, now);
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

    /// What the screen does with a key no dialog took; `Pass` sends it to the app.
    fn screen_key(&mut self, app: &App, key: KeyEvent, width: u16, height: u16) -> Keyed {
        if self.find.is_open() {
            return self.find.on_key(key, &mut self.store, width, height, &mut self.scroll);
        }
        if self.copy.is_open() {
            return self.copy.on_key(key, &mut self.store, width, height, &mut self.scroll, &mut copy::system_clip);
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // ctrl with alt is AltGr, which types a character
        let chord = ctrl && !key.modifiers.contains(KeyModifiers::ALT);
        let free = app.menu.is_none()
            && app.stats.is_none()
            && app.approvals.is_empty()
            && !app.input.text().starts_with('!');
        if chord && free {
            match key.code {
                KeyCode::Char('p') => {
                    self.dialogs.push(cmdpalette::open(&app.commands));
                    return Keyed::Taken;
                }
                KeyCode::Char('f') => return Keyed::Do(Action::Find),
                KeyCode::Char('y') => return Keyed::Do(Action::CopyMode),
                _ => {}
            }
        }
        if app.input.is_empty() || (ctrl && matches!(key.code, KeyCode::Home | KeyCode::End)) {
            return self.scroll.on_key(key, &mut self.store, width, height);
        }
        Keyed::Pass
    }

    /// Runs what a key or a palette row asked for.
    fn act(&mut self, app: &mut App, action: Action, columns: u16, width: u16, height: u16) -> Vec<Op> {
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
            Action::ToggleSidebar => self.sidebar.toggle(columns),
            Action::Top => {
                let top = KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL);
                self.scroll.on_key(top, &mut self.store, width, height);
            }
            Action::Bottom => self.scroll.top = None,
        }
        Vec::new()
    }

    /// What one frame shows, laid out for `layout`; empty below the floor, where only the notice is drawn.
    fn parts(&mut self, app: &App, layout: Option<Geometry>, mode: SidebarMode, now: Instant) -> FrameParts {
        let Some(layout) = layout else {
            return FrameParts { tail: Vec::new(), following: true, sidebar: None, footer: FooterState::Keys };
        };
        let width = layout.transcript.width;
        let height = stream_rows(app, layout.transcript, now);
        let (first, following) = self.scroll.window(&mut self.store, width, height);
        let mut tail = self.scroll.visible(&mut self.store, width, height);
        if self.find.is_open() {
            find::highlight(&mut tail, &self.find.query);
        }
        if self.copy.is_open() {
            self.copy.mark(&mut tail, first);
        }
        let footer = if self.find.is_open() {
            let count = self.matching_rows(width);
            FooterState::Custom(self.find.bar(count, layout.footer.width))
        } else if self.copy.is_open() {
            FooterState::Custom(self.copy.bar(layout.footer.width))
        } else if following {
            FooterState::Keys
        } else {
            FooterState::Scrolled
        };
        let sidebar = layout.sidebar.map(|rect| (mode, sidebar::rows(app, rect.width, rect.height, now)));
        FrameParts { tail, following, sidebar, footer }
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
        let mode = state.sidebar.mode(size.width);
        let layout = frame::geometry(Rect::new(0, 0, size.width, size.height), mode);
        let parts = state.parts(app, layout, mode, now);
        let before = self.backend.2.replace(Some(size));
        let mut held = term::hold(false);
        let drawn = self
            .term
            .draw(|f| {
                frame::draw(f, app, &parts, now);
                if let Some(layout) = layout {
                    dialog::draw(f, layout.transcript, &state.dialogs);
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
    drive_state(screen, &mut FullState::new(), front, info, keys, welcome, replay).await
}

/// `drive_full` over a state the caller keeps, so the transcript outlives the loop.
async fn drive_state<B: Backend>(
    screen: &mut FullScreen<B>,
    state: &mut FullState,
    mut front: FrontEnd,
    info: ShellInfo,
    mut keys: mpsc::UnboundedReceiver<CtEvent>,
    welcome: Option<Welcome>,
    mut replay: Vec<Block>,
) -> io::Result<()> {
    let mut app = App::new(&info);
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
            replay.push(Block::Lines(out.lines));
        }
        for op in out.ops {
            if front.ops.send(op).await.is_err() {
                app.ended = true;
            }
        }
    }
    screen.draw_at(seen, &app, state, Instant::now())?;
    while !app.ended {
        let mut event = None;
        let mut pressed = None;
        let mut pasted = None;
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
        while let Some(ev) = event {
            state.event(&mut app, &ev, &mut replay);
            event = front.events.try_recv().ok();
        }
        if let Some(text) = pasted {
            state.paste(&mut app, &text, size, Instant::now());
        }
        if let Some(key) = pressed {
            for op in state.key(&mut app, key, size, Instant::now()) {
                if front.ops.send(op).await.is_err() {
                    app.ended = true;
                }
            }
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
    enable_raw_mode()?;
    crossterm::execute!(io::stdout(), crossterm::event::EnableBracketedPaste)?;
    let mut screen = FullScreen::new_with(CrosstermBackend::new(Output::new(io::stdout())), SizeSource::Backend)?;
    let (keys, _stop) = super::spawn_reader();
    let mut state = FullState::new();
    let result = drive_state(&mut screen, &mut state, front, info, keys, Some(welcome), replay).await;
    let _ = screen.finish();
    let color = !matches!(theme::depth(), theme::Depth::None);
    if finish_to(&mut io::stdout(), &mut state.store, screen.read_size(), color).is_ok() {
        // already left: clear the mark so the guard does not leave twice and move the cursor back
        let _ = alt::leave_to(&mut io::sink());
    }
    term::restore();
    result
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
