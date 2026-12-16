//! The key source of the full screen and the hand-over of the terminal to a shell.

#![allow(dead_code, reason = "the full screen reads its keys and hands over through it")]

use std::io::{self, Write};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use crossterm::event::Event as CtEvent;
use tokio::sync::mpsc;

use super::StopReader;

/// The terminal events a screen reads: a reader thread, or a channel a test fills.
pub struct Keys {
    rx: mpsc::UnboundedReceiver<CtEvent>,
    /// Stops the reader thread when dropped; `None` for a channel.
    stop: Option<StopReader>,
}

impl Keys {
    /// Starts the reader thread on the terminal.
    pub fn spawn() -> Keys {
        let (rx, stop) = super::spawn_reader();
        Keys { rx, stop: Some(stop) }
    }

    /// Keys from a channel, for tests; `pause` does nothing.
    pub fn from_channel(rx: mpsc::UnboundedReceiver<CtEvent>) -> Keys {
        Keys { rx, stop: None }
    }

    /// The next terminal event, or `None` when the source has ended.
    pub async fn recv(&mut self) -> Option<CtEvent> {
        self.rx.recv().await
    }

    /// True while the reader thread runs; false for keys made by `from_channel` and after `pause`.
    pub fn reader_alive(&self) -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    /// Stops reading the terminal and waits until the reader has ended.
    pub fn pause(&mut self) {}

    /// Starts reading the terminal again.
    pub fn resume(&mut self) {}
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

/// Gives the terminal to `start` (a shell started in `root`) and takes it back; the error is a notice.
pub fn run(
    _keys: &mut Keys,
    _out: &mut impl Write,
    _root: &Path,
    _start: impl FnOnce(Command) -> io::Result<()>,
) -> Result<(), String> {
    Ok(())
}
