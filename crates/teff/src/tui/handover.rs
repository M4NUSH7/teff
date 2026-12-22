//! The key source of the full screen and the hand-over of the terminal to a shell.

#![allow(dead_code, reason = "the full screen reads its keys and hands over through it")]

use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::Event as CtEvent;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TryRecvError;

use super::input::{self, Ahead, Arrived};
use super::{StopReader, alt, term};

/// Bracketed paste on.
const PASTE_ON: &[u8] = b"\x1b[?2004h";
/// What the user reads while the shell has the terminal.
const WAITING: &str = "teff is waiting. Type exit to come back.";
/// The longest a pause waits for the reader thread; it ends within one 50 ms poll.
const PAUSE_LIMIT: Duration = Duration::from_secs(2);

/// Where the events come from.
enum Source {
    /// The reader thread, which notes when each event arrived.
    Terminal(mpsc::UnboundedReceiver<Arrived>),
    /// A channel of bare events.
    Channel(mpsc::UnboundedReceiver<CtEvent>),
}

/// The terminal events a screen reads: a reader thread, or a channel a test fills.
pub struct Keys {
    source: Source,
    /// The events read ahead of their turn.
    ahead: Ahead,
    /// Stops the reader thread when dropped; `None` for a channel and while paused.
    stop: Option<StopReader>,
    /// True while the reader thread runs.
    alive: Arc<AtomicBool>,
}

impl Keys {
    /// Starts the reader thread on the terminal.
    pub fn spawn() -> Keys {
        let (rx, stop) = super::spawn_reader();
        Keys {
            source: Source::Terminal(rx),
            ahead: Ahead::default(),
            stop: Some(stop),
            alive: Arc::new(AtomicBool::new(true)),
        }
    }

    /// Keys from a channel, for tests; `pause` does nothing.
    pub fn from_channel(rx: mpsc::UnboundedReceiver<CtEvent>) -> Keys {
        Keys {
            source: Source::Channel(rx),
            ahead: Ahead::default(),
            stop: None,
            alive: Arc::new(AtomicBool::new(false)),
        }
    }

    /// The next terminal event, or `None` when the source has ended.
    pub async fn recv(&mut self) -> Option<CtEvent> {
        match &mut self.source {
            Source::Terminal(rx) => input::next(rx, &mut self.ahead).await,
            Source::Channel(rx) => input::next(rx, &mut self.ahead).await,
        }
    }

    /// True while the reader thread runs; false for keys made by `from_channel` and after `pause`.
    pub fn reader_alive(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.alive)
    }

    /// Stops reading the terminal and waits until the reader has ended.
    pub fn pause(&mut self) {
        let Source::Terminal(rx) = &mut self.source else {
            return;
        };
        if self.stop.take().is_none() {
            return;
        }
        // the thread holds the only sender: the channel is disconnected once the thread has ended
        let limit = Instant::now() + PAUSE_LIMIT;
        loop {
            match rx.try_recv() {
                Err(TryRecvError::Disconnected) => break,
                Err(TryRecvError::Empty) => {
                    if Instant::now() >= limit {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(_) => {}
            }
        }
        self.alive.store(false, Ordering::SeqCst);
    }

    /// Starts reading the terminal again.
    pub fn resume(&mut self) {
        if matches!(self.source, Source::Terminal(_)) && self.stop.is_none() {
            let (rx, stop) = super::spawn_reader();
            self.source = Source::Terminal(rx);
            self.stop = Some(stop);
            self.alive.store(true, Ordering::SeqCst);
        }
    }
}

/// The command that opens a shell: PowerShell on Windows, else `$SHELL`, else `sh`.
pub fn shell() -> Command {
    if cfg!(windows) {
        let mut command = Command::new("powershell.exe");
        command.arg("-NoLogo");
        return command;
    }
    Command::new(std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "sh".to_owned()))
}

/// The two console listeners of the library; a failed listener is `None`.
#[cfg(windows)]
pub type CtrlGuard = (Option<tokio::signal::windows::CtrlC>, Option<tokio::signal::windows::CtrlBreak>);
/// Nothing to hold off Windows.
#[cfg(not(windows))]
pub struct CtrlGuard;

// [SOT:tui:ctrl_c] on Windows the console sends Ctrl+C to every process on it, so teff listens while the shell runs
/// Holds the Ctrl+C and Ctrl+Break listeners of the library; the guard answers the event while it lives.
#[cfg(windows)]
pub fn hold_ctrl_c() -> CtrlGuard {
    (tokio::signal::windows::ctrl_c().ok(), tokio::signal::windows::ctrl_break().ok())
}

/// On Unix the shell has its own process group.
#[cfg(not(windows))]
pub fn hold_ctrl_c() -> CtrlGuard {
    CtrlGuard
}

// [SOT:tui:handover] the reader ends, the screen is left, `start` runs, the screen and the reader come back on every path
/// Gives the terminal to `start` (a shell started in `root`) and takes it back; the error is a notice.
pub fn run(
    keys: &mut Keys,
    out: &mut impl Write,
    root: &Path,
    start: impl FnOnce(Command) -> io::Result<()>,
) -> Result<(), String> {
    let _guard = hold_ctrl_c();
    keys.pause();
    let _ = out.write_all(term::PASTE_OFF);
    let _ = alt::leave_to(out);
    let _ = out.write_all(term::SHOW_CURSOR);
    let _ = disable_raw_mode();
    let _ = writeln!(out, "{WAITING}");
    let _ = out.flush();
    let mut command = shell();
    command.current_dir(root).stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    let result = start(command);
    let _ = enable_raw_mode();
    let _ = out.write_all(PASTE_ON);
    let _ = alt::enter(out, term::ansi());
    let _ = out.flush();
    keys.resume();
    result.map_err(|e| e.to_string())
}
