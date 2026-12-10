//! Terminal output rules (ADR 0036): bracketed frames, no erase-all, the size per frame, one restore, the trace.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use crossterm::event::Event as CtEvent;
use ratatui::backend::{Backend, ClearType, CrosstermBackend, TestBackend, WindowSize};
use ratatui::buffer::Cell as RCell;
use ratatui::layout::{Position, Size};
use ratatui::text::Line as RLine;
use teff_core::protocol::{Event, OutputStyle, PermissionMode, channel};
use tokio::sync::mpsc;

use super::*;
use crate::transcript::{Line, LineKind, Span};
use crate::tui::app::App;
use crate::tui::term::{
    Output, PASTE_OFF, RESET_MARGINS, RESTORE_CURSOR, SAVE_CURSOR, SHOW_CURSOR, SYNC_BEGIN, SYNC_END, SizeSource,
    SizeState, WRAP_OFF, WRAP_ON, hold, open_log, restore_to, trace_target, write_line,
};
use crate::tui::{Screen, ShellInfo, drive};

fn info(settle: u64) -> ShellInfo {
    ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: settle,
    }
}

/// A writer that records every `write` call: what the terminal would receive, write by write.
#[derive(Clone, Default)]
struct Rec(Rc<RefCell<Vec<Vec<u8>>>>);

impl Write for Rec {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().push(bytes.to_vec());
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Rec {
    fn writes(&self) -> Vec<Vec<u8>> {
        self.0.borrow().clone()
    }
    fn stream(&self) -> Vec<u8> {
        self.0.borrow().concat()
    }
    fn clear(&self) {
        self.0.borrow_mut().clear();
    }
}

fn count(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

fn has(hay: &[u8], needle: &[u8]) -> bool {
    count(hay, needle) > 0
}

/// Erase-below sequences in what the terminal received.
fn erases(rec: &Rec) -> usize {
    count(&rec.stream(), b"\x1b[J")
}

fn ok<T>(r: Result<T, Infallible>) -> io::Result<T> {
    r.map_err(|e| match e {})
}

/// A backend that writes the escape sequences of what it is asked to do to an `Output`, flushing per command.
struct Ansi {
    inner: TestBackend,
    out: Output<Rec>,
}

impl Ansi {
    fn new(width: u16, height: u16, rec: Rec) -> Self {
        Ansi { inner: TestBackend::new(width, height), out: Output::with_sync(rec, true) }
    }

    fn command(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.out.flush()
    }
}

impl Backend for Ansi {
    type Error = io::Error;
    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a RCell)>,
    {
        let cells: Vec<_> = content.collect();
        for (x, y, cell) in &cells {
            write!(self.out, "\x1b[{};{}H{}", y + 1, x + 1, cell.symbol())?;
        }
        ok(self.inner.draw(cells.into_iter()))
    }
    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.command("\n".repeat(usize::from(n)).as_bytes())?;
        ok(self.inner.append_lines(n))
    }
    fn hide_cursor(&mut self) -> io::Result<()> {
        self.command(b"\x1b[?25l")?;
        ok(self.inner.hide_cursor())
    }
    fn show_cursor(&mut self) -> io::Result<()> {
        self.command(b"\x1b[?25h")?;
        ok(self.inner.show_cursor())
    }
    fn get_cursor_position(&mut self) -> io::Result<Position> {
        ok(self.inner.get_cursor_position())
    }
    fn set_cursor_position<P: Into<Position>>(&mut self, p: P) -> io::Result<()> {
        let p: Position = p.into();
        self.command(format!("\x1b[{};{}H", p.y + 1, p.x + 1).as_bytes())?;
        ok(self.inner.set_cursor_position(p))
    }
    fn clear(&mut self) -> io::Result<()> {
        self.command(b"\x1b[2J")?;
        ok(self.inner.clear())
    }
    fn clear_region(&mut self, t: ClearType) -> io::Result<()> {
        let bytes: &[u8] = match t {
            ClearType::All => b"\x1b[2J",
            ClearType::AfterCursor => b"\x1b[J",
            ClearType::BeforeCursor => b"\x1b[1J",
            ClearType::CurrentLine => b"\x1b[2K",
            ClearType::UntilNewLine => b"\x1b[K",
        };
        self.command(bytes)?;
        ok(self.inner.clear_region(t))
    }
    fn size(&self) -> io::Result<Size> {
        ok(self.inner.size())
    }
    fn window_size(&mut self) -> io::Result<WindowSize> {
        ok(self.inner.window_size())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// A screen over `Ansi` whose size is scripted: `set_size` moves the terminal with no resize event.
struct Rig {
    screen: Screen<Ansi>,
    rec: Rec,
    size: Rc<Cell<Size>>,
    flip: Rc<Cell<Option<Size>>>,
}

impl Rig {
    fn new(width: u16, height: u16) -> Self {
        let rec = Rec::default();
        let size = Rc::new(Cell::new(Size::new(width, height)));
        let flip = Rc::new(Cell::new(None::<Size>));
        let (read, next) = (Rc::clone(&size), Rc::clone(&flip));
        // a pending flip lands right after the read that finds it: the next read sees the new size
        let source = SizeSource::scripted(move || {
            let now = read.get();
            if let Some(to) = next.take() {
                read.set(to);
            }
            Ok(now)
        });
        let screen = Screen::new_with(Ansi::new(width, height, rec.clone()), source).unwrap();
        Rig { screen, rec, size, flip }
    }

    fn set_size(&mut self, width: u16, height: u16) {
        self.size.set(Size::new(width, height));
        self.screen.backend_mut().inner.resize(width, height);
    }

    /// The terminal moves to `width` x `height` right after the next size read.
    fn change_after_next_read(&mut self, width: u16, height: u16) {
        self.flip.set(Some(Size::new(width, height)));
        self.screen.backend_mut().inner.resize(width, height);
    }

    fn draw(&mut self) {
        self.screen.draw(&App::new(&info(0)), Instant::now()).unwrap();
    }
}

fn status(text: impl Into<String>) -> Line {
    Line::new(LineKind::Status, vec![Span::plain(text)])
}

fn is_bracketed(write: &[u8]) -> bool {
    write.starts_with(SYNC_BEGIN) && write.ends_with(SYNC_END)
}

#[test]
fn no_erase_all_or_scrollback_erase_reaches_the_terminal() {
    let mut rig = Rig::new(60, 12);
    rig.draw();
    let startup = rig.rec.stream();
    assert!(!has(&startup, b"\x1b[2J") && !has(&startup, b"\x1b[3J"), "startup: {startup:?}");

    // the ratatui path: the size moved under its own `draw`, which resizes and erases on a width shrink
    rig.rec.clear();
    rig.set_size(40, 12);
    rig.screen.term.draw(|_| {}).unwrap();
    let shrink = rig.rec.stream();
    assert!(!has(&shrink, b"\x1b[2J") && !has(&shrink, b"\x1b[3J"), "shrink: {shrink:?}");
    assert!(has(&shrink, b"\x1b[1;1H") && has(&shrink, b"\x1b[J"), "home and erase-below instead: {shrink:?}");

    rig.rec.clear();
    rig.screen.insert(&[status("one"), status("two")]).unwrap();
    rig.screen.clear_screen().unwrap();
    let cleared = rig.rec.stream();
    assert!(!has(&cleared, b"\x1b[2J") && !has(&cleared, b"\x1b[3J"), "/clear: {cleared:?}");
    assert!(has(&cleared, b"\x1b[J"), "the screen was erased below the origin: {cleared:?}");

    rig.rec.clear();
    rig.screen.finish().unwrap();
    let exit = rig.rec.stream();
    assert!(!has(&exit, b"\x1b[2J") && !has(&exit, b"\x1b[3J"), "exit: {exit:?}");
}

#[test]
fn the_backend_clear_is_home_and_erase_below() {
    let rig = Rig::new(40, 10);
    rig.rec.clear();
    let mut shared = rig.screen.backend.clone();
    shared.clear().unwrap();
    shared.clear_region(ClearType::All).unwrap();
    let stream = rig.rec.stream();
    assert!(!has(&stream, b"\x1b[2J"), "{stream:?}");
    assert_eq!(count(&stream, b"\x1b[J"), 2, "{stream:?}");
    assert_eq!(count(&stream, b"\x1b[1;1H"), 2, "{stream:?}");
}

#[test]
fn a_frame_is_one_bracketed_write_and_scrollback_keeps_auto_wrap_on() {
    let mut rig = Rig::new(60, 15);
    rig.rec.clear();
    rig.draw();
    let frame = rig.rec.writes();
    assert_eq!(frame.len(), 1, "one frame, one write");
    let write = &frame[0];
    assert!(is_bracketed(write), "{write:?}");
    assert!(write[SYNC_BEGIN.len()..].starts_with(WRAP_OFF), "auto-wrap off for the frame rows: {write:?}");
    assert!(write[..write.len() - SYNC_END.len()].ends_with(WRAP_ON), "auto-wrap back on: {write:?}");
    assert!(has(write, "╭".as_bytes()), "the input frame is in that write");

    rig.rec.clear();
    let lines: Vec<Line> = (0..30).map(|i| status(format!("row {i:03}"))).collect();
    rig.screen.insert(&lines).unwrap();
    let inserted = rig.rec.writes();
    assert!(!inserted.is_empty() && inserted.iter().all(|w| is_bracketed(w)), "{inserted:?}");
    assert!(has(&inserted.concat(), b"[1;1Hr[1;2Ho[1;3Hw"), "the oldest row reached the scrollback");
    for write in &inserted {
        assert!(!has(write, WRAP_OFF) && !has(write, WRAP_ON), "scrollback inserts keep auto-wrap on: {write:?}");
    }
}

#[test]
fn every_write_of_a_session_is_bracketed() {
    let mut rig = Rig::new(40, 12);
    rig.draw();
    rig.set_size(50, 14);
    rig.draw();
    rig.screen.insert(&(0..30).map(|i| status(format!("row {i:03}"))).collect::<Vec<_>>()).unwrap();
    rig.draw();
    rig.screen.finish().unwrap();
    let writes = rig.rec.writes();
    assert!(writes.len() > 4);
    for write in &writes {
        assert!(is_bracketed(write), "{write:?}");
    }
}

#[test]
fn output_writes_one_block_per_flush() {
    let rec = Rec::default();
    let mut out = Output::with_sync(rec.clone(), true);
    out.write_all(b"ab").unwrap();
    out.write_all(b"cd").unwrap();
    assert!(rec.writes().is_empty(), "nothing is written before the flush");
    out.flush().unwrap();
    out.flush().unwrap();
    let want = [SYNC_BEGIN, WRAP_OFF, b"abcd", WRAP_ON, SYNC_END].concat();
    assert_eq!(rec.writes(), vec![want], "one block; an empty flush writes nothing");

    let rec = Rec::default();
    let mut out = Output::with_sync(rec.clone(), false);
    out.write_all(b"ab").unwrap();
    out.flush().unwrap();
    assert_eq!(rec.writes(), vec![[WRAP_OFF, b"ab", WRAP_ON].concat()], "no sync pair without escape sequences");
}

#[test]
fn without_escape_sequences_output_writes_through_at_once_with_no_brackets() {
    let rec = Rec::default();
    let mut out = Output::with_ansi(rec.clone(), false);
    let mut held = hold(false);
    out.write_all(b"ab").unwrap();
    assert_eq!(rec.writes(), vec![b"ab".to_vec()], "written before the next command can run");
    out.flush().unwrap();
    out.write_all(b"cd").unwrap();
    held.release();
    out.flush().unwrap();
    drop(held);
    let stream = rec.stream();
    assert_eq!(stream, b"abcd", "{stream:?}");
    for bracket in [WRAP_OFF, WRAP_ON, SYNC_BEGIN, SYNC_END] {
        assert!(!has(&stream, bracket), "{bracket:?} in {stream:?}");
    }
}

#[test]
fn a_held_output_keeps_its_bytes_until_released() {
    let rec = Rec::default();
    let mut out = Output::with_sync(rec.clone(), true);
    let mut held = hold(true);
    out.write_all(b"text").unwrap();
    out.flush().unwrap();
    assert!(rec.writes().is_empty(), "a flush inside a frame writes nothing");
    held.release();
    out.flush().unwrap();
    assert_eq!(rec.writes(), vec![[SYNC_BEGIN, b"text", SYNC_END].concat()], "auto-wrap stays on for held scrollback");
    drop(held);
    out.write_all(b"x").unwrap();
    out.flush().unwrap();
    assert!(has(&rec.writes()[1], WRAP_OFF), "the next frame has auto-wrap off again");
}

#[test]
fn the_crossterm_backend_draws_through_the_output_in_one_write() {
    if !crate::tui::term::ansi() {
        return;
    }
    let rec = Rec::default();
    let mut backend = CrosstermBackend::new(Output::with_sync(rec.clone(), true));
    let (a, b) = (RCell::new("a"), RCell::new("b"));
    backend.draw([(0u16, 0u16, &a), (1, 0, &b)].into_iter()).unwrap();
    assert!(rec.writes().is_empty());
    Backend::flush(&mut backend).unwrap();
    let writes = rec.writes();
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(is_bracketed(&writes[0]) && has(&writes[0], b"ab"), "{writes:?}");
}

/// A scripted session on 60x15: the size moves `change_after_ms` after the first frame; erases are counted around it.
struct Run {
    before: usize,
    soon: usize,
    after: usize,
    rows: Vec<String>,
}

async fn session_with_silent_resize(settle: u64, change_after_ms: u64, soon_after_ms: u64) -> Run {
    let rec = Rec::default();
    let size = Rc::new(Cell::new(Size::new(60, 15)));
    let read = Rc::clone(&size);
    let source = SizeSource::scripted(move || Ok(read.get()));
    let mut screen = Screen::new_with(Ansi::new(60, 15, rec.clone()), source).unwrap();
    let handle = Rc::clone(&screen.backend.0);
    let (front, engine) = channel(16);
    let (keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let out = Rc::new(RefCell::new(None));
    let seen = Rc::clone(&out);
    let ms = Duration::from_millis;
    let play = async move {
        let events = engine.events;
        let ops = engine.ops;
        let _keys = keys_tx;
        events.send(started("p", None, PermissionMode::Manual)).await.unwrap();
        tokio::time::sleep(ms(change_after_ms)).await;
        let before = erases(&rec);
        handle.borrow_mut().inner.resize(70, 15);
        size.set(Size::new(70, 15));
        tokio::time::sleep(ms(soon_after_ms)).await;
        let soon = erases(&rec);
        // one tick to see the change, the settle window, one more tick, and a margin
        tokio::time::sleep(ms(settle + 100 + 100 + 300)).await;
        let after = erases(&rec);
        let rows = screen_rows(&handle.borrow().inner);
        *seen.borrow_mut() = Some(Run { before, soon, after, rows });
        events.send(Event::SessionEnded).await.unwrap();
        drop(ops);
    };
    let run = async {
        let (result, ()) = tokio::join!(drive(&mut screen, front, info(settle), keys), play);
        result.unwrap();
    };
    tokio::time::timeout(Duration::from_secs(10), run).await.expect("the session ends");
    Rc::try_unwrap(out).ok().unwrap().into_inner().unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn a_size_change_with_no_resize_event_is_picked_up_within_a_tick_and_the_settle_window() {
    let run = session_with_silent_resize(100, 150, 30).await;
    assert_eq!(run.soon, run.before, "nothing is rebuilt inside the settle window");
    assert_eq!(run.after, run.before + 1, "one rebuild once the size settled");
    let top = run.rows.iter().find(|r| r.starts_with('\u{256d}')).expect("the input frame is drawn");
    assert_eq!(top.chars().count(), 70, "laid out at the new width: {:?}", run.rows);
}

#[tokio::test(flavor = "current_thread")]
async fn a_size_change_between_the_first_frame_and_the_startup_requery_rebuilds_once() {
    let run = session_with_silent_resize(100, 30, 30).await;
    assert_eq!(run.after, run.before + 1, "one rebuild, not one from the poll and one from the re-query ({} then {})", run.before, run.after);
    assert!(run.rows.iter().any(|r| r.chars().count() == 70 && r.starts_with('\u{256d}')), "{:?}", run.rows);
}

#[tokio::test(flavor = "current_thread")]
async fn a_size_change_after_the_last_poll_is_rebuilt_by_the_startup_requery_at_once() {
    // ticks fall at 0, 100, 200, 300 ms; the 250 ms settle puts the re-query on the 300 ms tick, the change lands at 250 ms
    let run = session_with_silent_resize(250, 250, 90).await;
    assert_eq!(run.soon, run.before + 1, "the re-query rebuilt at once: the poll would have waited out the settle window");
    assert_eq!(run.after, run.before + 1, "and only once ({} then {})", run.before, run.after);
    assert!(run.rows.iter().any(|r| r.chars().count() == 70 && r.starts_with('\u{256d}')), "{:?}", run.rows);
}

#[test]
fn a_size_change_between_the_size_read_and_the_ratatui_draw_never_draws_a_frame_of_mixed_sizes() {
    let mut rig = Rig::new(60, 15);
    rig.draw();
    rig.change_after_next_read(70, 15);
    rig.draw();
    assert_eq!(rig.screen.term.get_frame().area().as_size(), Size::new(60, 15), "the frame keeps the size read for it");

    rig.draw();
    assert_eq!(rig.screen.term.get_frame().area().as_size(), Size::new(70, 15), "the next draw follows the new size");
    let rows = screen_rows(&rig.screen.backend().inner);
    assert!(rows.iter().any(|r| r.starts_with('\u{256d}') && r.chars().count() == 70), "{rows:?}");
}

#[test]
fn the_startup_requery_rebuilds_only_when_the_size_moved() {
    let mut rig = Rig::new(40, 12);
    rig.draw();
    let before = erases(&rig.rec);
    assert!(!rig.screen.requery().unwrap(), "same size: nothing to do");
    assert_eq!(erases(&rig.rec), before);
    rig.set_size(46, 12);
    assert!(rig.screen.requery().unwrap(), "the size moved after the first frame");
    assert_eq!(erases(&rig.rec), before + 1);
    assert!(!rig.screen.requery().unwrap(), "a second query finds it built");
    assert_eq!(erases(&rig.rec), before + 1);
}

#[test]
fn a_failed_size_read_keeps_the_last_good_size() {
    let script = Rc::new(RefCell::new(VecDeque::from([
        Err(io::Error::other("no size")),
        Ok(Size::new(30, 10)),
        Err(io::Error::other("no size")),
    ])));
    let next = Rc::clone(&script);
    let mut state = SizeState::new(SizeSource::scripted(move || next.borrow_mut().pop_front().unwrap()));
    let never = || -> io::Result<Size> { unreachable!("a scripted source never asks the backend") };
    assert_eq!(state.read(never), Size::new(80, 24), "80x24 only before the first good read");
    assert_eq!(state.read(never), Size::new(30, 10));
    assert_eq!(state.read(never), Size::new(30, 10), "the last good size, not 80x24");
}

#[test]
fn the_restore_sequence_is_written_once_in_order() {
    let done = AtomicBool::new(false);
    let mut out = Vec::new();
    let raw = Cell::new(0);
    // the panic hook, then the drop of the guard
    restore_to(&done, &mut out, true, || raw.set(raw.get() + 1));
    restore_to(&done, &mut out, true, || raw.set(raw.get() + 1));
    assert_eq!(out, b"\x1b[?2026l\x1b[?7h\x1b7\x1b[r\x1b8\x1b[?25h\x1b[?2004l");
    assert_eq!(out, [SYNC_END, WRAP_ON, SAVE_CURSOR, RESET_MARGINS, RESTORE_CURSOR, SHOW_CURSOR, PASTE_OFF].concat());
    assert_eq!(raw.get(), 1, "raw mode is left once");
}

#[test]
fn the_trace_is_off_unless_the_env_asks_and_a_folder_resolves() {
    let logs = || Some(std::path::PathBuf::from("logs"));
    let one = std::ffi::OsString::from("1");
    assert_eq!(trace_target(None, || panic!("no folder lookup while off")), None);
    assert_eq!(trace_target(Some("".as_ref()), logs), None);
    assert_eq!(trace_target(Some("0".as_ref()), logs), None);
    assert_eq!(trace_target(Some(one.as_ref()), || None), None, "no home, no trace");
    let path = trace_target(Some(one.as_ref()), logs).unwrap();
    assert!(path.ends_with("tui-trace.log"), "{path:?}");
}

#[test]
fn a_trace_line_is_appended_with_a_millisecond_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("logs").join("tui-trace.log");
    let mut file = open_log(&path).unwrap();
    write_line(&mut file, 45_296_789, "size 80x24").unwrap();
    write_line(&mut file, 45_296_790, "rebuild 80x24").unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text, "12:34:56.789Z size 80x24\n12:34:56.790Z rebuild 80x24\n");
}

#[test]
fn no_frame_row_is_wider_than_the_terminal() {
    assert_eq!(RLine::raw("\u{256d}\u{2500}\u{256e}\u{2502}\u{2570}\u{256f}\u{203a}").width(), 7, "box glyphs are one cell");
    for width in [60u16, 80, 120] {
        let mut screen = Screen::new(TestBackend::new(width, 15)).unwrap();
        screen.draw(&App::new(&info(0)), Instant::now()).unwrap();
        let rows = screen_rows(&screen.backend());
        let top = rows.iter().find(|r| r.starts_with('\u{256d}')).expect("the input box is drawn");
        assert_eq!(RLine::raw(top.as_str()).width(), usize::from(width), "the box spans the terminal exactly");
        for row in &rows {
            assert!(RLine::raw(row.as_str()).width() <= usize::from(width), "{width}: {row:?}");
        }
    }
}
