//! The byte stream through a vt100 emulator (ADR 0036, seams S1 and S2); vt100 has no reflow and always wraps, so those stay manual or on the bytes.

use std::cell::RefCell;
use std::io::{self, Write};
use std::num::NonZeroU16;
use std::rc::Rc;

use ratatui::layout::Position;
use teff_core::protocol::OutputStyle;

use crate::transcript::{Line, LineKind, Span};
use crate::tui::ShellInfo;

pub(super) fn info() -> ShellInfo {
    ShellInfo {
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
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

pub(super) fn status(text: impl Into<String>) -> Line {
    Line::new(LineKind::Status, vec![Span::plain(text)])
}

pub(super) fn numbered(from: usize, to: usize) -> Vec<Line> {
    (from..to).map(|i| status(format!("row {i:03}"))).collect()
}

pub(super) fn has(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}
