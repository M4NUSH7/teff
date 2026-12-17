//! The inline TUI: a full-height viewport on the main screen with the input pinned to the bottom rows.

#[cfg(test)]
use std::cell::Ref;
use std::cell::RefCell;
use std::io::{self, Write};
use std::panic;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::{self, Event as CtEvent};
use crossterm::terminal::enable_raw_mode;
use ratatui::backend::{Backend, ClearType, CrosstermBackend, WindowSize};
use ratatui::buffer::{Buffer, Cell, CellDiffOption};
use ratatui::layout::{Position, Rect, Size};
use ratatui::text::{Line as RLine, Text};
use ratatui::widgets::{Paragraph, Widget};
use ratatui::{Terminal, TerminalOptions, Viewport};
use teff_core::config::ScreenKind;
use teff_core::protocol::{FrontEnd, OutputStyle};
use tokio::sync::mpsc;

use crate::transcript::Line;

pub mod activity;
pub mod agents;
pub mod alt;
pub mod app;
pub mod attach;
pub mod block;
pub mod blocks;
pub mod cmdpalette;
pub mod complete;
pub mod context_grid;
pub mod controls;
pub mod copy;
pub mod dialog;
pub mod find;
pub mod focus;
pub mod frame;
pub mod full;
pub mod git;
pub mod handover;
pub mod highlight;
pub mod home;
pub mod input;
#[allow(dead_code, reason = "the screens of the interface refresh call the marks; the units remove this")]
pub mod marks;
pub mod markdown;
pub mod menu;
pub mod menu_editor;
pub mod menu_empty;
pub mod menu_search;
pub mod mode;
pub mod orb;
pub mod overlay;
#[allow(dead_code, reason = "the screens of the interface refresh call the parts; the units remove this")]
pub mod parts;
pub mod palette;
pub mod phrases;
pub mod theme;
pub mod prompt;
pub mod prompt_box;
pub mod replay;
pub mod scroll;
pub mod select;
pub mod shell_mode;
#[allow(dead_code, reason = "the screens of the interface refresh read the spacing table; the units remove this")]
pub mod space;
pub mod stats_view;
pub mod strip;
pub mod term;
pub mod view;
pub mod welcome;

#[cfg(test)]
mod tests;

use app::App;
pub use term::{Output, SizeSource};
use term::{SizeState, trace};
use welcome::Welcome;

pub struct ShellInfo {
    pub subagents_max: u32,
    pub style: OutputStyle,
    pub initial_prompt: Option<String>,
    /// Clear the visible screen before the welcome box (`general.clear_on_start`).
    pub clear_on_start: bool,
    /// Milliseconds the terminal size must stay still before one full redraw (`general.resize_settle_ms`); 0 redraws at once.
    pub resize_settle_ms: u64,
}

/// Asks whether to trust the project's `.teff/` additions; the default is No.
pub fn trust_prompt(summary: &[String]) -> io::Result<bool> {
    let stdin = io::stdin();
    prompt::trust_prompt_with(&mut io::stdout(), &mut stdin.lock(), summary)
}

/// A backend several terminals can share, with the size source and the size of the frame being drawn.
struct Shared<B>(Rc<RefCell<B>>, Rc<RefCell<SizeState>>, Rc<std::cell::Cell<Option<Size>>>);

impl<B> Clone for Shared<B> {
    fn clone(&self) -> Self {
        Shared(self.0.clone(), self.1.clone(), self.2.clone())
    }
}

impl<B: Backend> Shared<B> {
    /// One size read through the source; a failed read answers the last good size.
    fn read_size(&self) -> Size {
        self.1.borrow_mut().read(|| self.0.borrow().size().map_err(io_err))
    }
}

impl<B: Backend> Backend for Shared<B> {
    type Error = B::Error;

    /// Draws every cell not marked `skip`: the blank tail of an inserted line is never written,
    /// so the terminal holds no padding it could reflow on a resize.
    fn draw<'a, I>(&mut self, content: I) -> Result<(), Self::Error>
    where
        I: Iterator<Item = (u16, u16, &'a Cell)>,
    {
        self.0.borrow_mut().draw(content.filter(|(_, _, c)| c.diff_option != CellDiffOption::Skip))
    }

    fn append_lines(&mut self, n: u16) -> Result<(), Self::Error> {
        self.0.borrow_mut().append_lines(n)
    }

    fn hide_cursor(&mut self) -> Result<(), Self::Error> {
        self.0.borrow_mut().hide_cursor()
    }

    fn show_cursor(&mut self) -> Result<(), Self::Error> {
        self.0.borrow_mut().show_cursor()
    }

    // held bytes reach the terminal before it is asked; a terminal that does not answer gets the origin, not an error
    fn get_cursor_position(&mut self) -> Result<Position, Self::Error> {
        let mut inner = self.0.borrow_mut();
        term::flush_now(|| inner.flush())?;
        Ok(inner.get_cursor_position().unwrap_or(Position::ORIGIN))
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> Result<(), Self::Error> {
        self.0.borrow_mut().set_cursor_position(position)
    }

    fn clear(&mut self) -> Result<(), Self::Error> {
        self.clear_region(ClearType::All)
    }

    // an erase-all pushes the screen into the scrollback on Windows terminals: home plus erase-below instead
    fn clear_region(&mut self, clear_type: ClearType) -> Result<(), Self::Error> {
        let mut inner = self.0.borrow_mut();
        if clear_type == ClearType::All {
            trace(|| "erase-all rewritten to home and erase-below".to_owned());
            inner.set_cursor_position(Position::ORIGIN)?;
            return inner.clear_region(ClearType::AfterCursor);
        }
        trace(|| format!("erase {clear_type:?}"));
        inner.clear_region(clear_type)
    }

    // the size of the frame being drawn when there is one, so ratatui never resizes the viewport mid-frame
    fn size(&self) -> Result<Size, Self::Error> {
        Ok(self.2.get().unwrap_or_else(|| self.read_size()))
    }

    fn window_size(&mut self) -> Result<WindowSize, Self::Error> {
        self.0.borrow_mut().window_size()
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.0.borrow_mut().flush()
    }
}

fn io_err<E: std::error::Error>(e: E) -> io::Error {
    io::Error::other(e.to_string())
}

/// Marks the blank tail of each row (default cells after the last written one) as skipped.
fn skip_blank_tails(buf: &mut Buffer) {
    let width = usize::from(buf.area.width);
    if width == 0 {
        return;
    }
    let empty = Cell::EMPTY;
    for row in buf.content.chunks_mut(width) {
        for cell in row.iter_mut().rev() {
            let blank = cell.symbol() == " "
                && cell.fg == empty.fg
                && cell.bg == empty.bg
                && cell.modifier.is_empty();
            if !blank {
                break;
            }
            cell.set_diff_option(CellDiffOption::Skip);
        }
    }
}

/// Rows the full-height screen keeps for the stream tail: the terminal rows minus the least chrome.
fn tail_room(rows: u16) -> usize {
    usize::from(rows.saturating_sub(view::MIN_CHROME))
}

// [SOT:tui:screen] full-height inline viewport; the stream tail above, the input pinned at the bottom
/// The full-height inline viewport and the finished transcript rows it still shows.
pub struct Screen<B: Backend> {
    backend: Shared<B>,
    term: Terminal<Shared<B>>,
    /// The terminal size the viewport was built for.
    size: Size,
    /// Finished transcript lines shown above the chrome, oldest first, not yet in the scrollback.
    tail: Vec<Line>,
    /// The tail wrapped at one width; dropped whenever the tail changes.
    wrapped: Option<Wrapped>,
}

/// The tail wrapped at `width`: the rows of each line, and all rows in order.
struct Wrapped {
    width: usize,
    counts: Vec<usize>,
    rows: Vec<RLine<'static>>,
}

/// The tail wrapped at `width`, built once and kept while the width and the tail stand.
fn wrapped<'a>(cache: &'a mut Option<Wrapped>, tail: &[Line], width: usize) -> &'a Wrapped {
    if cache.as_ref().is_none_or(|w| w.width != width) {
        let mut counts = Vec::with_capacity(tail.len());
        let mut rows = Vec::new();
        for line in tail {
            let wrapped = view::rows_of(std::slice::from_ref(line), width);
            counts.push(wrapped.len());
            rows.extend(wrapped);
        }
        *cache = Some(Wrapped { width, counts, rows });
    }
    cache.as_ref().expect("wrapped tail")
}

impl<B: Backend> Screen<B> {
    pub fn new(backend: B) -> io::Result<Self> {
        Self::new_with(backend, SizeSource::Backend)
    }

    /// A screen whose size comes from `source`, so a test can change it between frames.
    pub fn new_with(backend: B, source: SizeSource) -> io::Result<Self> {
        let state = Rc::new(RefCell::new(SizeState::new(source)));
        let backend = Shared(Rc::new(RefCell::new(backend)), state, Rc::default());
        let size = backend.read_size();
        backend.2.set(Some(size));
        let term = Self::viewport(&backend, size.height);
        backend.2.set(None);
        Ok(Screen {
            backend,
            term: term?,
            size,
            tail: Vec::new(),
            wrapped: None,
        })
    }

    fn viewport(backend: &Shared<B>, height: u16) -> io::Result<Terminal<Shared<B>>> {
        Terminal::with_options(
            backend.clone(),
            TerminalOptions {
                viewport: Viewport::Inline(height),
            },
        )
        .map_err(io_err)
    }

    #[cfg(test)]
    pub fn backend(&self) -> Ref<'_, B> {
        self.backend.0.borrow()
    }

    #[cfg(test)]
    pub fn backend_mut(&self) -> std::cell::RefMut<'_, B> {
        self.backend.0.borrow_mut()
    }

    /// The terminal size now: read from the source at every call, never cached.
    pub fn read_size(&self) -> Size {
        self.backend.read_size()
    }

    pub fn width(&self) -> u16 {
        self.read_size().width
    }

    /// The terminal's rows.
    #[allow(dead_code)] // read by tests; the screen reads the whole size
    pub fn rows(&self) -> u16 {
        self.read_size().height
    }

    /// Runs `f` as one write: the backend keeps its bytes until `f` is done, then flushes once.
    fn emit<R>(&mut self, wrap: bool, f: impl FnOnce(&mut Self) -> io::Result<R>) -> io::Result<R> {
        let mut held = term::hold(wrap);
        let result = f(self);
        held.release();
        let flushed = self.backend.flush().map_err(io_err);
        drop(held);
        let value = result?;
        flushed.map(|()| value)
    }

    /// Runs `f` with `size` as the size of the frame: the backend answers it, so ratatui cannot resize mid-frame.
    fn at<R>(&mut self, size: Size, f: impl FnOnce(&mut Self) -> io::Result<R>) -> io::Result<R> {
        let before = self.backend.2.replace(Some(size));
        let out = f(self);
        self.backend.2.set(before);
        out
    }

    /// Rebuilds the screen when the terminal changed size since it was built.
    fn follow_resize(&mut self, size: Size) -> io::Result<()> {
        if size == self.size {
            return Ok(());
        }
        self.rebuild(size)
    }

    /// Redraws from a clean screen at the current size: the tail is re-wrapped, nothing above it is touched.
    #[allow(dead_code)] // read by tests; the loop rebuilds for the size of its pass
    pub fn refresh(&mut self) -> io::Result<()> {
        let size = self.read_size();
        self.rebuild(size)
    }

    /// The startup re-query: reads the size once more after the first frame and rebuilds if it moved.
    pub fn requery(&mut self) -> io::Result<bool> {
        let size = self.read_size();
        trace(|| format!("startup re-query {}x{}, built for {}x{}", size.width, size.height, self.size.width, self.size.height));
        if size == self.size {
            return Ok(false);
        }
        self.rebuild(size)?;
        Ok(true)
    }

    // home then erase below, in a write of their own: the new viewport reads the cursor next, and `Shared` answers the origin if the terminal does not
    fn rebuild(&mut self, size: Size) -> io::Result<()> {
        trace(|| format!("rebuild {}x{}", size.width, size.height));
        self.at(size, |s| {
            s.emit(false, |s| {
                s.backend.set_cursor_position(Position::ORIGIN).map_err(io_err)?;
                s.backend.clear_region(ClearType::AfterCursor).map_err(io_err)
            })?;
            s.size = size;
            s.wrapped = None;
            s.term = Self::viewport(&s.backend, size.height)?;
            s.park()?;
            s.spill(tail_room(size.height))
        })
    }

    /// Parks the cursor on the viewport origin, where a terminal that reflows keeps the screen anchored.
    fn park(&mut self) -> io::Result<()> {
        self.emit(false, |s| s.backend.set_cursor_position(Position::ORIGIN).map_err(io_err))
    }

    /// Clears the visible screen (the scrollback stays), drops the shown tail and starts at the top.
    pub fn clear_screen(&mut self) -> io::Result<()> {
        let size = self.read_size();
        self.clear_screen_at(size)
    }

    /// `clear_screen` for the size the caller already read.
    fn clear_screen_at(&mut self, size: Size) -> io::Result<()> {
        self.tail.clear();
        self.rebuild(size)
    }

    /// Adds finished lines to the stream tail; rows beyond what the stream area can hold go to the scrollback.
    pub fn insert(&mut self, lines: &[Line]) -> io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let size = self.read_size();
        self.insert_at(size, lines)
    }

    /// `insert` for the size the caller already read.
    fn insert_at(&mut self, size: Size, lines: &[Line]) -> io::Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        self.at(size, |s| {
            s.follow_resize(size)?;
            s.tail.extend_from_slice(lines);
            s.wrapped = None;
            s.spill(tail_room(size.height))
        })
    }

    /// Pushes the oldest tail rows beyond `room` rows to the scrollback, once and in order.
    fn spill(&mut self, room: usize) -> io::Result<()> {
        let width = usize::from(self.size.width);
        // below the floor nothing is drawn and nothing is pushed: the rows stay in the tail, so the
        // first usable size shows them (or pushes the overflow once) whatever the terminal did meanwhile
        if width == 0 || view::floor(self.size.width, self.size.height).is_some() {
            return Ok(());
        }
        let all = wrapped(&mut self.wrapped, &self.tail, width);
        let push = all.counts.iter().sum::<usize>().saturating_sub(room);
        if push == 0 {
            return Ok(());
        }
        let counts = all.counts.clone();
        let rows = all.rows[..push].to_vec();
        // scrollback text is written with auto-wrap on: the terminal must wrap it
        self.emit(true, |s| {
            s.term.clear().map_err(io_err)?;
            for chunk in rows.chunks(500) {
                s.term
                    .insert_before(chunk.len() as u16, |buf| {
                        Paragraph::new(Text::from(chunk.to_vec())).render(buf.area, buf);
                        skip_blank_tails(buf);
                    })
                    .map_err(io_err)?;
            }
            Ok(())
        })?;
        let mut left = push;
        let mut kept = Vec::new();
        for (line, n) in std::mem::take(&mut self.tail).into_iter().zip(counts) {
            if left >= n {
                left -= n;
            } else if left == 0 {
                kept.push(line);
            } else {
                // a line pushed in part: what is left stays one logical line, so a resize wraps it again as one
                let (wrapped, starts) = view::wrap_at(&line.spans, width);
                let indent = wrapped[left].iter().flat_map(|s| s.text.chars()).take_while(|c| *c == ' ').count();
                let spans = view::rest_from(&line.spans, starts[left], indent);
                kept.push(Line { kind: line.kind, spans, agent: line.agent, slot: line.slot });
                left = 0;
            }
        }
        self.tail = kept;
        self.wrapped = None;
        Ok(())
    }

    pub fn draw(&mut self, app: &App, now: Instant) -> io::Result<()> {
        let size = self.read_size();
        self.draw_at(size, app, now)
    }

    /// `draw` for the size the caller already read: the whole frame is made and drawn for that size.
    fn draw_at(&mut self, size: Size, app: &App, now: Instant) -> io::Result<()> {
        self.at(size, |s| {
            s.follow_resize(size)?;
            let plan = view::Plan::new(app, size.width, size.height, now);
            s.spill(plan.stream_room().saturating_sub(plan.live_len()))?;
            s.emit(false, |s| {
                let tail = &wrapped(&mut s.wrapped, &s.tail, usize::from(size.width)).rows;
                s.term
                    .draw(|frame| view::draw_plan(frame, app, plan, tail))
                    .map_err(io_err)?;
                s.backend.set_cursor_position(Position::ORIGIN).map_err(io_err)
            })
        })
    }

    /// Clears the chrome, leaves the stream tail at the top of the screen and the cursor on the row after it.
    pub fn finish(&mut self) -> io::Result<()> {
        let size = self.read_size();
        let width = usize::from(size.width);
        let keep = usize::from(size.height.saturating_sub(1));
        let all = &wrapped(&mut self.wrapped, &self.tail, width).rows;
        let rows = all[all.len().saturating_sub(keep)..].to_vec();
        let height = rows.len() as u16;
        let area = Rect::new(0, 0, size.width, height);
        let mut buf = Buffer::empty(area);
        Paragraph::new(Text::from(rows)).render(area, &mut buf);
        skip_blank_tails(&mut buf);
        self.at(size, |s| {
            s.emit(false, |s| {
                s.term.clear().map_err(io_err)?;
                if width > 0 {
                    let cells = buf.content.iter().enumerate();
                    s.backend
                        .draw(cells.map(|(i, c)| ((i % width) as u16, (i / width) as u16, c)))
                        .map_err(io_err)?;
                }
                s.backend.set_cursor_position(Position::new(0, height)).map_err(io_err)
            })
        })
    }
}

/// Restores the terminal when dropped, and from a panic hook (a release build aborts on panic
/// without unwinding, so Drop alone is not enough).
pub struct Guard {
    restore: Arc<dyn Fn() + Send + Sync>,
    previous: Arc<dyn Fn(&panic::PanicHookInfo<'_>) + Send + Sync>,
    done: AtomicBool,
}

impl Guard {
    pub fn new(restore: impl Fn() + Send + Sync + 'static) -> Self {
        let restore: Arc<dyn Fn() + Send + Sync> = Arc::new(restore);
        let previous: Arc<dyn Fn(&panic::PanicHookInfo<'_>) + Send + Sync> =
            Arc::from(panic::take_hook());
        let hook_restore = restore.clone();
        let hook_previous = previous.clone();
        panic::set_hook(Box::new(move |info| {
            hook_restore();
            hook_previous(info);
        }));
        Guard {
            restore,
            previous,
            done: AtomicBool::new(false),
        }
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.done.swap(true, Ordering::SeqCst) {
            (self.restore)();
            // the hook cannot be changed while unwinding; it stays and restoring is idempotent
            if !std::thread::panicking() {
                let previous = self.previous.clone();
                panic::set_hook(Box::new(move |info| previous(info)));
            }
        }
    }
}

fn restore_terminal() {
    term::restore();
}

/// Stops the terminal reader thread when dropped.
struct StopReader(Arc<AtomicBool>);

impl Drop for StopReader {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Reads terminal events on a thread and forwards them.
fn spawn_reader() -> (mpsc::UnboundedReceiver<CtEvent>, StopReader) {
    let (tx, rx) = mpsc::unbounded_channel();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            match event::poll(Duration::from_millis(50)) {
                Ok(true) => match event::read() {
                    Ok(ev) => {
                        if tx.send(ev).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                },
                Ok(false) => {}
                Err(_) => break,
            }
        }
    });
    (rx, StopReader(stop))
}

/// The welcome box's fixed part for a session in `dir`: the version, the directory and its
/// git state (one git run, at most `git::TIMEOUT`). The model comes with `SessionStarted`.
pub fn welcome_for(dir: &Path) -> Welcome {
    Welcome {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        model: None,
        effort: None,
        cwd: welcome::tilde(dir, std::env::home_dir().as_deref()),
        git: git::read(dir),
    }
}

/// Runs the TUI for a session in `dir` until the session ends or the event channel closes.
pub async fn run(front: FrontEnd, info: ShellInfo, dir: &Path, clear_scrollback: bool) -> io::Result<()> {
    let at = dir.to_path_buf();
    let welcome = tokio::task::spawn_blocking(move || welcome_for(&at))
        .await
        .map_err(io_err)?;
    term::trace_init();
    // after the trust prompt, before raw mode and the viewport: the one scrollback erase of the run
    term::erase_for_launch(&mut io::stdout(), info.clear_on_start, clear_scrollback, term::ansi())?;
    term::arm();
    enable_raw_mode()?;
    let _guard = Guard::new(restore_terminal);
    crossterm::execute!(io::stdout(), crossterm::event::EnableBracketedPaste)?;
    let mut screen = Screen::new(CrosstermBackend::new(Output::new(io::stdout())))?;
    let (keys, _stop) = spawn_reader();
    let result = drive_with(&mut screen, front, info, keys, Some(welcome)).await;
    let _ = screen.finish();
    let _ = io::stdout().flush();
    result
}

/// Runs the screen `kind` names: `Full` takes the `replay` blocks, `Inline` drops them.
pub async fn run_with(
    front: FrontEnd,
    info: ShellInfo,
    dir: &Path,
    clear_scrollback: bool,
    kind: ScreenKind,
    replay: Vec<block::Block>,
) -> io::Result<()> {
    match kind {
        ScreenKind::Full => full::run(front, info, dir, clear_scrollback, replay).await,
        ScreenKind::Inline => run(front, info, dir, clear_scrollback).await,
    }
}

/// The event loop without a welcome box.
#[cfg(test)]
pub async fn drive<B: Backend>(
    screen: &mut Screen<B>,
    front: FrontEnd,
    info: ShellInfo,
    keys: mpsc::UnboundedReceiver<CtEvent>,
) -> io::Result<()> {
    drive_with(screen, front, info, keys, None).await
}

/// The event loop: engine events and terminal events in, ops out, redraw after each. The
/// welcome box, when given, is printed at `SessionStarted`.
pub async fn drive_with<B: Backend>(
    screen: &mut Screen<B>,
    mut front: FrontEnd,
    info: ShellInfo,
    mut keys: mpsc::UnboundedReceiver<CtEvent>,
    welcome: Option<Welcome>,
) -> io::Result<()> {
    let mut app = App::new(&info);
    app.set_welcome(welcome);
    app.set_width(screen.width());
    if info.clear_on_start {
        screen.clear_screen()?;
    }
    // [SOT:tui:resize] a resize sets this deadline; nothing is drawn until it passes
    let settle = Duration::from_millis(info.resize_settle_ms);
    let mut settle_at: Option<Instant> = None;
    let mut held: Vec<Line> = Vec::new();
    // about 10 frames a second, drawn only while something moves (a turn, a notice)
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    if let Some(prompt) = info.initial_prompt {
        let out = app.submit(prompt);
        screen.insert(&out.lines)?;
        for op in out.ops {
            if front.ops.send(op).await.is_err() {
                return Ok(());
            }
        }
    }
    screen.draw(&app, Instant::now())?;
    // the size last seen, from the size the screen was built for (polled on every wake-up, never from an `Event::Resize` payload)
    let mut seen = screen.size;
    // one settle interval after the first frame (300 ms when the settle is 0) the size is read once more
    let mut startup_at = Some(Instant::now() + if settle.is_zero() { Duration::from_millis(300) } else { settle });
    loop {
        let mut lines = Vec::new();
        let mut ops = Vec::new();
        let mut redraw = true;
        tokio::select! {
            ev = front.events.recv() => {
                let Some(ev) = ev else { break };
                lines.extend(app.on_event(&ev));
                while let Ok(ev) = front.events.try_recv() {
                    lines.extend(app.on_event(&ev));
                }
            }
            ct = keys.recv() => {
                let Some(ct) = ct else { break };
                match ct {
                    CtEvent::Key(key) => {
                        let out = app.on_key(key, Instant::now());
                        lines.extend(out.lines);
                        ops.extend(out.ops);
                    }
                    CtEvent::Paste(text) => app.on_paste(&text),
                    // with no settle time the next draw sees the new size and rebuilds the screen
                    CtEvent::Resize(w, h) => {
                        trace(|| format!("resize event {w}x{h}"));
                        if !settle.is_zero() {
                            settle_at = Some(Instant::now() + settle);
                        }
                    }
                    _ => redraw = false,
                }
            }
            _ = tick.tick() => redraw = app.tick(Instant::now()),
        }
        // the pass reads the size once; the poll, the width, the insert and the draw share it
        let mut size = screen.read_size();
        // a change the polls missed is rebuilt at once, before the poll would start a settle window for it
        if startup_at.is_some_and(|at| Instant::now() >= at) {
            startup_at = None;
            if settle_at.is_none() && screen.requery()? {
                redraw = true;
                size = screen.size;
                seen = size;
            }
        }
        if size != seen {
            seen = size;
            if settle.is_zero() {
                redraw = true;
            } else {
                settle_at = Some(Instant::now() + settle);
            }
        }
        app.set_width(size.width);
        if app.take_fresh_screen() {
            // lines held during a settle window are still owed to the scrollback
            screen.clear_screen_at(size)?;
        }
        let resizing = settle_at.is_some_and(|at| Instant::now() < at);
        if resizing {
            held.append(&mut lines);
        } else {
            if settle_at.take().is_some() {
                screen.rebuild(size)?;
                held.append(&mut lines);
                lines = std::mem::take(&mut held);
                redraw = true;
            }
            screen.insert_at(size, &lines)?;
        }
        for op in ops {
            if front.ops.send(op).await.is_err() {
                app.ended = true;
            }
        }
        if app.ended {
            break;
        }
        if !resizing && (redraw || !lines.is_empty()) {
            screen.draw_at(size, &app, Instant::now())?;
        }
    }
    let mut rest = std::mem::take(&mut held);
    rest.extend(app.commit_diff());
    rest.extend(app.builder.flush());
    screen.insert(&rest)?;
    // an ended session is followed by `finish`, which clears the chrome: no frame to draw
    if !app.ended {
        screen.draw(&app, Instant::now())?;
    }
    Ok(())
}
