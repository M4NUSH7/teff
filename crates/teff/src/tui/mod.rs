//! The TUI: the shared terminal backend, the restore guard and the event reader under the full screen (`full.rs`).

use std::cell::RefCell;
use std::io;
use std::panic;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event;
use ratatui::backend::{Backend, ClearType, WindowSize};
use ratatui::buffer::{Cell, CellDiffOption};
use ratatui::layout::{Position, Size};
use teff_core::protocol::OutputStyle;
use tokio::sync::mpsc;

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
pub mod marks;
pub mod markdown;
pub mod menu;
pub mod menu_editor;
pub mod menu_empty;
pub mod menu_search;
pub mod orb;
pub mod overlay;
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
pub mod space;
pub mod stats_view;
pub mod strip;
pub mod term;
pub mod view;
pub mod welcome;

#[cfg(test)]
mod tests;

pub use term::{Output, SizeSource};
use term::{SizeState, trace};
use welcome::Welcome;

pub struct ShellInfo {
    pub style: OutputStyle,
    pub initial_prompt: Option<String>,
    /// Clear the visible screen before the welcome box (`general.clear_on_start`).
    pub clear_on_start: bool,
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

/// Stops the terminal reader thread when dropped.
struct StopReader(Arc<AtomicBool>);

impl Drop for StopReader {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Reads terminal events on a thread and forwards them.
fn spawn_reader() -> (mpsc::UnboundedReceiver<input::Arrived>, StopReader) {
    let (tx, rx) = mpsc::unbounded_channel();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    std::thread::spawn(move || {
        while !flag.load(Ordering::Relaxed) {
            match event::poll(Duration::from_millis(50)) {
                Ok(true) => match event::read() {
                    // releases would count toward a paste burst in `input::next`
                    Ok(ev) if input::is_release(&ev) => {}
                    Ok(ev) => {
                        if tx.send(input::Arrived::new(ev, tokio::time::Instant::now())).is_err() {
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
