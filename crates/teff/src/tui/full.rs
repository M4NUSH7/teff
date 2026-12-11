//! The full-frame screen and its event loop: one synchronized frame per pass (43-04 fills it).

#![allow(dead_code, unused_variables, clippy::ptr_arg, reason = "shell: unit 43-04 fills the bodies")]

use std::io::{self, Write};
use std::path::Path;
use std::time::Instant;

use crossterm::event::{Event as CtEvent, KeyEvent};
use ratatui::backend::Backend;
use ratatui::layout::Size;
use ratatui::Terminal;
use teff_core::protocol::{Event, FrontEnd, Op};
use tokio::sync::mpsc;

use super::app::App;
use super::block::Block;
use super::blocks::Store;
use super::dialog::DialogStack;
use super::find::Find;
use super::scroll::ScrollState;
use super::sidebar::SidebarState;
use super::welcome::Welcome;
use super::{Shared, ShellInfo, SizeSource};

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

impl FullState {
    pub fn new() -> FullState {
        FullState::default()
    }

    /// Takes one engine event into the app and the store; `replay` joins the store after the first `SessionStarted`, once.
    pub fn event(&mut self, app: &mut App, ev: &Event, replay: &mut Vec<Block>) {
        unimplemented!()
    }

    /// Routes one key (dialog, find, copy, palette keys, scroll, app) and returns the ops it asks for.
    pub fn key(&mut self, app: &mut App, key: KeyEvent, size: Size, now: Instant) -> Vec<Op> {
        unimplemented!()
    }
}

impl<B: Backend> FullScreen<B> {
    /// A screen whose size comes from `source`, so a test can change it between passes.
    pub fn new_with(backend: B, source: SizeSource) -> io::Result<Self> {
        unimplemented!()
    }

    /// The terminal size now, read from the source at every call.
    pub fn read_size(&self) -> Size {
        unimplemented!()
    }

    // [SOT:tui:resize-full] one pass: read the size once, lay the frame out for it, draw one synchronized block
    /// Draws one frame laid out for the size read now.
    pub fn draw(&mut self, app: &App, state: &mut FullState, now: Instant) -> io::Result<()> {
        unimplemented!()
    }

    /// Ends the screen: the cursor is left to the exit print.
    pub fn finish(&mut self) -> io::Result<()> {
        unimplemented!()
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
    unimplemented!()
}

/// Runs the full-frame screen on the real terminal until the session ends or the event channel closes.
pub async fn run(front: FrontEnd, info: ShellInfo, dir: &Path, clear_scrollback: bool, replay: Vec<Block>) -> io::Result<()> {
    unimplemented!()
}

/// Writes `alt::LEAVE` itself (not through the process-wide mark), then every row of the store at `size.width`, as `run` does on exit.
pub fn finish_to<W: Write>(out: &mut W, store: &mut Store, size: Size, color: bool) -> io::Result<()> {
    unimplemented!()
}
