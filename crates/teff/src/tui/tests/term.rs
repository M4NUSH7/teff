//! Terminal output rules (ADR 0036): bracketed frames, no erase-all, the size per frame, one restore, the trace.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::io::{self, Write};
use std::rc::Rc;
use std::sync::atomic::AtomicBool;

use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::buffer::Cell as RCell;
use ratatui::layout::Size;

use crate::tui::term::{
    Output, PASTE_OFF, RESET_MARGINS, RESTORE_CURSOR, SAVE_CURSOR, SHOW_CURSOR, SYNC_BEGIN, SYNC_END, SizeSource,
    SizeState, WRAP_OFF, WRAP_ON, hold, open_log, restore_to, trace_target, write_line,
};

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
}

fn count(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

fn has(hay: &[u8], needle: &[u8]) -> bool {
    count(hay, needle) > 0
}

fn is_bracketed(write: &[u8]) -> bool {
    write.starts_with(SYNC_BEGIN) && write.ends_with(SYNC_END)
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
