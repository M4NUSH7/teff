//! The byte stream through a vt100 emulator (ADR 0036, seams S1 and S2); vt100 has no reflow and always wraps, so those stay manual or on the bytes.

use std::cell::{Cell, RefCell};
use std::io::{self, Write};
use std::num::NonZeroU16;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::buffer::Cell as RCell;
use ratatui::layout::{Position, Size};
use teff_core::protocol::{CommandInfo, Event, OutputStyle, PermissionMode};

use super::*;
use crate::transcript::{Line, LineKind, Span};
use crate::tui::app::App;
use crate::tui::term::{self, Output, SYNC_BEGIN, SYNC_END, SizeSource, WRAP_OFF, WRAP_ON};
use crate::tui::{Screen, ShellInfo};

/// The two sizes every scenario runs at.
const SIZES: [(u16, u16); 2] = [(80, 24), (120, 40)];

pub(super) fn info() -> ShellInfo {
    ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    }
}

fn nz(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n).expect("a non-zero size")
}

/// The emulator and every write it received, one entry per `write` call.
struct Term {
    parser: vt100::Parser,
    writes: Vec<Vec<u8>>,
}

/// A handle on the emulator: the writer under `Output`, and what the tests read.
#[derive(Clone)]
pub(super) struct Vt(Rc<RefCell<Term>>);

impl Vt {
    pub(super) fn new(width: u16, height: u16) -> Self {
        let parser = vt100::Parser::new(nz(height), nz(width), 5000);
        Vt(Rc::new(RefCell::new(Term { parser, writes: Vec::new() })))
    }

    pub(super) fn resize(&self, width: u16, height: u16) {
        self.0.borrow_mut().parser.set_size(nz(height), nz(width));
    }

    pub(super) fn cols(&self) -> u16 {
        self.0.borrow().parser.screen().size().1.get()
    }

    /// The visible screen, one string per row, trailing spaces trimmed.
    pub(super) fn rows(&self) -> Vec<String> {
        let t = self.0.borrow();
        let screen = t.parser.screen();
        let cols = screen.size().1.get();
        screen.rows(0, cols).map(|r| r.trim_end().to_owned()).collect()
    }

    pub(super) fn scrollback_len(&self) -> usize {
        self.0.borrow().parser.screen().scrollback_len()
    }

    /// The scrollback, oldest row first.
    pub(super) fn scrollback(&self) -> Vec<String> {
        let mut t = self.0.borrow_mut();
        let len = t.parser.screen().scrollback_len();
        let cols = t.parser.screen().size().1.get();
        let mut rows = Vec::with_capacity(len);
        for i in 0..len {
            t.parser.screen_mut().set_scrollback(len - i);
            let first = t.parser.screen().rows(0, cols).next().unwrap_or_default();
            rows.push(first.trim_end().to_owned());
        }
        t.parser.screen_mut().set_scrollback(0);
        rows
    }

    pub(super) fn wrapped_rows(&self) -> Vec<u16> {
        let t = self.0.borrow();
        let rows = t.parser.screen().size().0.get();
        (0..rows).filter(|r| t.parser.screen().row_wrapped(*r)).collect()
    }

    pub(super) fn writes(&self) -> Vec<Vec<u8>> {
        self.0.borrow().writes.clone()
    }

    pub(super) fn stream(&self) -> Vec<u8> {
        self.0.borrow().writes.concat()
    }

    pub(super) fn cursor(&self) -> Position {
        let (row, col) = self.0.borrow().parser.screen().cursor_position();
        Position::new(col, row)
    }
}

impl Write for Vt {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut t = self.0.borrow_mut();
        t.parser.process(bytes);
        t.writes.push(bytes.to_vec());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Writes escape sequences to an `Output` over the emulator on every platform (seam S1); cursor from the emulator, size from the script (S2), no styles.
pub(super) struct VtBackend {
    out: Output<Vt>,
    vt: Vt,
    size: Rc<Cell<Size>>,
}

impl VtBackend {
    fn new(vt: Vt, size: Rc<Cell<Size>>) -> Self {
        VtBackend { out: Output::with_sync(vt.clone(), true), vt, size }
    }

    fn command(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.out.flush()
    }
}

impl Backend for VtBackend {
    type Error = io::Error;

    fn draw<'a, I>(&mut self, content: I) -> io::Result<()>
    where
        I: Iterator<Item = (u16, u16, &'a RCell)>,
    {
        let mut next = None;
        for (x, y, cell) in content {
            if next != Some((x, y)) {
                write!(self.out, "\x1b[{};{}H", y + 1, x + 1)?;
            }
            self.out.write_all(cell.symbol().as_bytes())?;
            next = Some((x + 1, y));
        }
        Ok(())
    }

    fn append_lines(&mut self, n: u16) -> io::Result<()> {
        self.command("
".repeat(usize::from(n)).as_bytes())
    }

    fn hide_cursor(&mut self) -> io::Result<()> {
        self.command(b"\x1b[?25l")
    }

    fn show_cursor(&mut self) -> io::Result<()> {
        self.command(b"\x1b[?25h")
    }

    fn get_cursor_position(&mut self) -> io::Result<Position> {
        Ok(self.vt.cursor())
    }

    fn set_cursor_position<P: Into<Position>>(&mut self, position: P) -> io::Result<()> {
        let at: Position = position.into();
        self.command(format!("\x1b[{};{}H", at.y + 1, at.x + 1).as_bytes())
    }

    fn clear(&mut self) -> io::Result<()> {
        self.clear_region(ClearType::All)
    }

    fn clear_region(&mut self, clear_type: ClearType) -> io::Result<()> {
        self.command(match clear_type {
            ClearType::All => b"\x1b[2J".as_slice(),
            ClearType::AfterCursor => b"\x1b[J",
            ClearType::BeforeCursor => b"\x1b[1J",
            ClearType::CurrentLine => b"\x1b[2K",
            ClearType::UntilNewLine => b"\x1b[K",
        })
    }

    fn size(&self) -> io::Result<Size> {
        Ok(self.size.get())
    }

    fn window_size(&mut self) -> io::Result<WindowSize> {
        Ok(WindowSize { columns_rows: self.size.get(), pixels: Size::new(0, 0) })
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

pub(super) fn status(text: impl Into<String>) -> Line {
    Line::new(LineKind::Status, vec![Span::plain(text)])
}

pub(super) fn numbered(from: usize, to: usize) -> Vec<Line> {
    (from..to).map(|i| status(format!("row {i:03}"))).collect()
}

pub(super) fn expected(to: usize) -> Vec<String> {
    (0..to).map(|i| format!("row {i:03}")).collect()
}

pub(super) fn input_box(width: usize) -> [String; 3] {
    [
        format!("╭{}╮", "─".repeat(width - 2)),
        format!("│ ›{}│", " ".repeat(width - 4)),
        format!("╰{}╯", "─".repeat(width - 2)),
    ]
}

pub(super) fn has(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// One screen over the emulator, its size scripted: `resize` moves the terminal with no resize event.
pub(super) struct Rig {
    pub(super) screen: Screen<VtBackend>,
    pub(super) vt: Vt,
    pub(super) size: Rc<Cell<Size>>,
    pub(super) app: App,
}

impl Rig {
    pub(super) fn new(width: u16, height: u16) -> Self {
        Self::on(Vt::new(width, height), width, height)
    }

    /// A screen over an emulator that already holds bytes (a launch erase, earlier output).
    pub(super) fn on(vt: Vt, width: u16, height: u16) -> Self {
        let size = Rc::new(Cell::new(Size::new(width, height)));
        let read = Rc::clone(&size);
        let source = SizeSource::scripted(move || Ok(read.get()));
        let screen = Screen::new_with(VtBackend::new(vt.clone(), Rc::clone(&size)), source).unwrap();
        let mut app = App::new(&info());
        app.on_event(&started("p", None, PermissionMode::Manual));
        Rig { screen, vt, size, app }
    }

    pub(super) fn resize(&mut self, width: u16, height: u16) {
        self.size.set(Size::new(width, height));
        self.vt.resize(width, height);
    }

    pub(super) fn insert(&mut self, lines: &[Line]) {
        self.screen.insert(lines).unwrap();
    }

    pub(super) fn draw(&mut self) {
        self.screen.draw(&self.app, Instant::now()).unwrap();
        let writes = self.vt.writes();
        let frame = writes.last().expect("a frame was written");
        let mut head = SYNC_BEGIN.to_vec();
        head.extend_from_slice(WRAP_OFF);
        let mut tail = WRAP_ON.to_vec();
        tail.extend_from_slice(SYNC_END);
        assert!(frame.starts_with(&head) && frame.ends_with(&tail), "a frame is one write, auto-wrap off, synchronized: {frame:?}");
    }

    pub(super) fn refresh(&mut self) {
        self.screen.refresh().unwrap();
    }

    pub(super) fn rows(&self) -> Vec<String> {
        self.vt.rows()
    }
}

/// The stream area of a screen (everything above the four chrome rows).
pub(super) fn stream(rows: &[String]) -> &[String] {
    &rows[..rows.len() - 4]
}

pub(super) fn assert_pinned(rows: &[String], width: u16, label: &str) {
    let last = rows.len();
    assert_eq!(rows[last - 4..last - 1], input_box(usize::from(width)), "{label}: {rows:?}");
    assert!(rows[last - 1].starts_with(" ● manual"), "{label}: {rows:?}");
    let tops = rows.iter().filter(|r| r.starts_with('╭')).count();
    let bottoms = rows.iter().filter(|r| r.starts_with('╰')).count();
    assert_eq!((tops, bottoms), (1, 1), "{label}: no repeated border row: {rows:?}");
}

/// No row of the parsed screen is wider than the screen, and none soft-wrapped onto the next.
pub(super) fn assert_fits(vt: &Vt, label: &str) {
    let cols = usize::from(vt.cols());
    let rows = vt.rows();
    for (i, row) in rows.iter().enumerate() {
        assert!(row.chars().count() <= cols, "{label}: row {i} is wider than {cols}: {row:?}");
    }
    assert_eq!(vt.wrapped_rows(), Vec::<u16>::new(), "{label}: rows that soft-wrapped: {rows:?}");
}

/// Neither erase-all (`CSI 2 J`) nor erase-scrollback (`CSI 3 J`) ever reached the terminal.
pub(super) fn assert_no_erase_all(vt: &Vt, label: &str) {
    let stream = vt.stream();
    assert!(!has(&stream, b"\x1b[2J"), "{label}: erase-all reached the terminal");
    assert!(!has(&stream, b"\x1b[3J"), "{label}: erase-scrollback reached the terminal");
}

/// Every transcript row (`row NNN`) in the scrollback, then on the screen.
pub(super) fn transcript(vt: &Vt) -> Vec<String> {
    vt.scrollback().into_iter().chain(vt.rows()).filter(|r| r.starts_with("row ")).collect()
}

#[test]
fn startup_draws_one_input_frame_on_the_last_rows_and_nothing_above() {
    for (w, h) in SIZES {
        let label = format!("{w}x{h}");
        let mut rig = Rig::new(w, h);
        rig.draw();
        let rows = rig.rows();
        assert_eq!(rows.len(), usize::from(h), "{label}");
        assert_pinned(&rows, w, &label);
        assert!(stream(&rows).iter().all(String::is_empty), "{label}: nothing above the frame: {rows:?}");
        assert_eq!(rig.vt.scrollback_len(), 0, "{label}: the frame never reached the scrollback");
        assert_fits(&rig.vt, &label);
        assert_no_erase_all(&rig.vt, &label);
    }
}

#[test]
fn opening_the_slash_list_neither_scrolls_the_terminal_nor_moves_the_input() {
    let commands: Vec<CommandInfo> = ["help", "clear", "model", "new"]
        .iter()
        .map(|n| CommandInfo { name: (*n).into(), summary: String::new(), args: Vec::new(), ..CommandInfo::default() })
        .collect();
    for (w, h) in SIZES {
        let label = format!("{w}x{h}");
        let mut rig = Rig::new(w, h);
        rig.app.on_event(&Event::CommandList { commands: commands.clone() });
        rig.insert(&numbered(0, 100));
        rig.draw();
        let before = rig.rows();
        let scrolled = rig.vt.scrollback_len();
        assert!(scrolled > 0, "{label}: the transcript already overflowed");

        rig.app.input.insert_str("/");
        rig.draw();
        let open = rig.rows();
        let last = usize::from(h);
        assert_eq!(rig.vt.scrollback_len(), scrolled, "{label}: opening scrolled the terminal");
        assert!(open[last - 4].starts_with('╭') && open[last - 1].starts_with(" ● manual"), "{label}: the input stays on the last rows: {open:?}");
        assert!(open[..last - 4].iter().any(|r| r.contains("/clear")), "{label}: the list opens above the input: {open:?}");
        assert_fits(&rig.vt, &label);

        rig.app.input.clear();
        rig.draw();
        assert_eq!(rig.vt.scrollback_len(), scrolled, "{label}: closing scrolled the terminal");
        assert_eq!(rig.rows()[..last - 4], before[..last - 4], "{label}: the rows the list hid are back");
        assert_no_erase_all(&rig.vt, &label);
    }
}

#[test]
fn every_transcript_row_appears_once_and_in_order_across_scrollback_and_screen() {
    for (w, h) in SIZES {
        let label = format!("{w}x{h}");
        let mut rig = Rig::new(w, h);
        let mut sent = 0;
        // batches of different sizes, drawn or not between them
        for (i, n) in [1, 3, 7, 12, 2, 30, 5, 60, 4].into_iter().enumerate() {
            rig.insert(&numbered(sent, sent + n));
            sent += n;
            if i % 2 == 0 {
                rig.draw();
            }
        }
        rig.draw();
        assert_eq!(transcript(&rig.vt), expected(sent), "{label}");
        let rows = rig.rows();
        assert_pinned(&rows, w, &label);
        assert_eq!(rows[usize::from(h) - 5], format!("row {:03}", sent - 1), "{label}: the newest row sits right above the input");
        let scrolled = rig.vt.scrollback();
        assert!(scrolled.iter().all(|r| r.starts_with("row ")), "{label}: only transcript rows in the scrollback: {scrolled:?}");
        assert_fits(&rig.vt, &label);
        assert_no_erase_all(&rig.vt, &label);
    }
}

#[test]
fn a_width_shrink_or_growth_leaves_one_intact_frame_and_no_erase_all() {
    // the width moves with the height (a window drag), then the width alone
    let cases = [((120, 40), (80, 24)), ((80, 24), (120, 40)), ((120, 40), (80, 40)), ((80, 24), (120, 24))];
    for (((w, h), (w2, h2)), ratatui_first) in cases.into_iter().flat_map(|c| [(c, false), (c, true)]) {
        let label = format!("{w}x{h} -> {w2}x{h2}, ratatui first: {ratatui_first}");
        let mut rig = Rig::new(w, h);
        rig.insert(&numbered(0, 100));
        rig.draw();

        rig.resize(w2, h2);
        if ratatui_first {
            // ratatui's own draw sees the new size first: its autoresize erases (erase-all on a shrink)
            rig.screen.term.draw(|_| {}).unwrap();
        }
        // the first screen draw after the move rebuilds the screen
        rig.draw();
        assert_no_erase_all(&rig.vt, &label);
        assert_fits(&rig.vt, &label);

        // the settle step
        rig.refresh();
        rig.draw();
        let rows = rig.rows();
        assert_eq!(rows.len(), usize::from(h2), "{label}");
        assert_pinned(&rows, w2, &label);
        // the stream is top-aligned: the rows fill the area from its first row, the newest ends them
        let used = stream(&rows).iter().filter(|r| !r.is_empty()).count();
        assert!(used > 0 && rows[used - 1] == "row 099", "{label}: the newest row ends the stream rows: {rows:?}");
        assert!(stream(&rows)[..used].iter().all(|r| r.starts_with("row ")), "{label}: the stream rows are contiguous from row 1: {rows:?}");
        assert_fits(&rig.vt, &label);
        assert_no_erase_all(&rig.vt, &label);
    }
}

#[test]
fn a_size_change_between_the_first_frame_and_the_startup_requery_ends_in_one_intact_frame() {
    for ((w, h), (w2, h2)) in [((80, 24), (120, 40)), ((120, 40), (80, 24))] {
        let label = format!("{w}x{h} -> {w2}x{h2}");
        let mut rig = Rig::new(w, h);
        rig.draw();
        assert_pinned(&rig.rows(), w, &label);

        // the terminal settles at its real size after the first frame
        rig.resize(w2, h2);
        assert!(rig.screen.requery().unwrap(), "{label}: the re-query sees the new size");
        let erased = rig.rows();
        assert!(erased.iter().all(String::is_empty), "{label}: the re-query erased the frame laid out for the old size: {erased:?}");
        rig.draw();
        let rows = rig.rows();
        assert_eq!(rows.len(), usize::from(h2), "{label}");
        assert_pinned(&rows, w2, &label);
        assert!(stream(&rows).iter().all(String::is_empty), "{label}: nothing above the frame: {rows:?}");
        assert_fits(&rig.vt, &label);
        assert_no_erase_all(&rig.vt, &label);
        assert!(!rig.screen.requery().unwrap(), "{label}: a second query finds the screen built");
    }
}

#[test]
fn no_frame_row_is_wider_than_the_screen_or_wraps_whatever_the_content() {
    for (w, h) in SIZES {
        let label = format!("{w}x{h}");
        let mut rig = Rig::new(w, h);
        let long = "wide ".repeat(usize::from(w) / 2);
        rig.app.input.insert_str(&long);
        rig.insert(&[status(long.clone()), status("short")]);
        rig.insert(&numbered(0, 60));
        rig.draw();
        assert_fits(&rig.vt, &label);
        assert!(rig.rows().iter().all(|r| r.chars().count() <= usize::from(w)), "{label}");
        // every write that draws a frame turns auto-wrap off; scrollback writes keep it on
        for write in rig.vt.writes() {
            assert_eq!(has(&write, WRAP_OFF), has(&write, WRAP_ON), "{label}: auto-wrap is turned off and back on within one write: {write:?}");
        }
        // a width change leaves nothing wrapped either
        rig.resize(w + 20, h);
        rig.draw();
        assert_fits(&rig.vt, &format!("{label} after growth"));
    }
}

#[test]
fn the_exit_restore_leaves_the_cursor_on_the_row_after_the_kept_tail() {
    for (w, h) in SIZES {
        let label = format!("{w}x{h}");
        let mut rig = Rig::new(w, h);
        rig.insert(&numbered(0, 5));
        rig.draw();
        rig.screen.finish().unwrap();
        let after_tail = Position::new(0, 5);
        assert_eq!(rig.vt.cursor(), after_tail, "{label}: finish places the cursor");
        let mut vt = rig.vt.clone();
        term::restore_to(&AtomicBool::new(false), &mut vt, true, || {});
        assert_eq!(rig.vt.cursor(), after_tail, "{label}: the restore moved the cursor: {:?}", rig.vt.writes().last());
        assert_eq!(rig.rows()[..5], expected(5), "{label}: the tail stays");
    }
}

#[test]
fn a_cursor_position_read_sees_the_bytes_still_held_in_the_output() {
    for (w, h) in SIZES {
        let label = format!("{w}x{h}");
        let rig = Rig::new(w, h);
        let mut shared = rig.screen.backend.clone();
        let held = term::hold(false);
        shared.set_cursor_position(Position::new(7, 3)).unwrap();
        assert_eq!(shared.get_cursor_position().unwrap(), Position::new(7, 3), "{label}: the answer includes the held bytes");
        drop(held);
    }
}
