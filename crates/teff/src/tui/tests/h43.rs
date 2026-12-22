//! The harness adapter of phase 43: the full-frame screen over the 41-07 emulator, driven by events and keys.
#![allow(dead_code)]

use std::cell::Cell;
use std::io::{self, Write};
use std::rc::Rc;
use std::time::Instant;

use crossterm::event::KeyEvent;
use ratatui::Terminal;
use ratatui::backend::{Backend, ClearType, TestBackend, WindowSize};
use ratatui::buffer::{Buffer, Cell as RCell};
use ratatui::layout::{Position, Size};
use teff_core::protocol::{Event, Op};

use super::vt::{Vt, info};
use crate::tui::activity::ActivityState;
use crate::tui::app::App;
use crate::tui::block::{Block, FooterState};
use crate::tui::frame::{self, FrameParts};
use crate::tui::full::{FullScreen, FullState};
use crate::tui::term::{Output, SizeSource};
use crate::tui::ShellInfo;

/// The (columns, rows) every frame runs at.
pub(super) const WIDTHS: [(u16, u16); 4] = [(60, 24), (80, 24), (120, 40), (200, 50)];

/// Writes escape sequences to an `Output` over the emulator; cursor from the emulator, size from the script, no styles.
pub(super) struct FullBackend {
    out: Output<Vt>,
    vt: Vt,
    size: Rc<Cell<Size>>,
}

impl FullBackend {
    fn new(vt: Vt, size: Rc<Cell<Size>>) -> Self {
        FullBackend { out: Output::with_sync(vt.clone(), true), vt, size }
    }

    fn command(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.out.write_all(bytes)?;
        self.out.flush()
    }
}

impl Backend for FullBackend {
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
        self.command("\n".repeat(usize::from(n)).as_bytes())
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

// [SOT:tui:h43] One full-frame screen on one emulator, driven by events and keys and resized between frames.
pub(super) struct H43 {
    pub(super) vt: Vt,
    pub(super) screen: FullScreen<FullBackend>,
    pub(super) state: FullState,
    pub(super) app: App,
    /// The blocks the next first `SessionStarted` pushes after the welcome.
    pub(super) replay: Vec<Block>,
    size: Rc<Cell<Size>>,
}

impl H43 {
    pub(super) fn new(width: u16, rows: u16) -> H43 {
        H43::with_info(width, rows, &info())
    }

    pub(super) fn with_info(width: u16, rows: u16, shell: &ShellInfo) -> H43 {
        let vt = Vt::new(width, rows);
        let size = Rc::new(Cell::new(Size::new(width, rows)));
        let read = Rc::clone(&size);
        let source = SizeSource::scripted(move || Ok(read.get()));
        let backend = FullBackend::new(vt.clone(), Rc::clone(&size));
        let screen = FullScreen::new_with(backend, source).unwrap();
        let mut app = App::new(shell);
        app.builder.enable_sink();
        app.set_width(width);
        H43 { vt, screen, state: FullState::new(), app, replay: Vec::new(), size }
    }

    pub(super) fn event(&mut self, ev: &Event) {
        self.state.event(&mut self.app, ev, &mut self.replay);
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Vec<Op> {
        self.state.key(&mut self.app, key, self.size.get(), Instant::now())
    }

    pub(super) fn resize(&mut self, width: u16, rows: u16) {
        self.size.set(Size::new(width, rows));
        self.vt.resize(width, rows);
    }

    /// One pass: the app learns the width, the screen draws once.
    pub(super) fn try_draw(&mut self) -> io::Result<()> {
        self.app.set_width(self.size.get().width);
        self.screen.draw(&self.app, &mut self.state, Instant::now())
    }

    pub(super) fn draw(&mut self) {
        self.try_draw().unwrap();
    }

    pub(super) fn rows(&self) -> Vec<String> {
        self.vt.rows()
    }

    pub(super) fn writes(&self) -> usize {
        self.vt.writes().len()
    }

    pub(super) fn scrollback_len(&self) -> usize {
        self.vt.scrollback_len()
    }

    pub(super) fn size(&self) -> (u16, u16) {
        let size = self.size.get();
        (size.width, size.height)
    }
}

/// One full frame drawn on a test backend with an empty tail, following, closed activity and key footer.
pub(super) fn frame_buffer(app: &App, width: u16, rows: u16) -> Buffer {
    let parts = FrameParts {
        tail: Vec::new(),
        following: true,
        scrolled: false,
        below: 0,
        home: false,
        activity: ActivityState::default(),
        footer: FooterState::Keys,
    };
    let mut terminal = Terminal::new(TestBackend::new(width, rows)).unwrap();
    terminal
        .draw(|f| frame::draw(f, app, &parts, Instant::now()))
        .unwrap();
    terminal.backend().buffer().clone()
}

/// The rows of one full frame, trailing spaces trimmed.
pub(super) fn frame_rows(app: &App, width: u16, rows: u16) -> Vec<String> {
    super::buffer_rows(&frame_buffer(app, width, rows))
}

/// A full screen and its emulator, for `full::drive_full`.
pub(super) fn vt_screen(width: u16, rows: u16) -> (Vt, FullScreen<FullBackend>) {
    let vt = Vt::new(width, rows);
    let size = Rc::new(Cell::new(Size::new(width, rows)));
    let read = Rc::clone(&size);
    let source = SizeSource::scripted(move || Ok(read.get()));
    let backend = FullBackend::new(vt.clone(), Rc::clone(&size));
    let screen = FullScreen::new_with(backend, source).unwrap();
    (vt, screen)
}
