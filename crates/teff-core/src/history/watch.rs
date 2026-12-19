//! Notices what happened to the repository since the last look.

use std::path::{Path, PathBuf};

/// The names `[index.history] on` accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Start,
    Commit,
    Merge,
    Checkout,
    Push,
    Idle,
}

impl Event {
    pub fn name(self) -> &'static str {
        match self {
            Event::Start => "start",
            Event::Commit => "commit",
            Event::Merge => "merge",
            Event::Checkout => "checkout",
            Event::Push => "push",
            Event::Idle => "idle",
        }
    }
}

/// What the last poll saw of one checkout.
pub struct WatchState {
    pub root: PathBuf,
}

impl WatchState {
    pub fn open(root: &Path) -> WatchState {
        WatchState { root: root.to_path_buf() }
    }
}

// [SOT:history:watch] The events since the last call.
pub fn poll(_state: &mut WatchState) -> Vec<Event> {
    unimplemented!("54-18: watch the repository")
}
