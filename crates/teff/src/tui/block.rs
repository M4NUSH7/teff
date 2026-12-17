//! The block types of the full-frame screen: the transcript as data, never rows. No variant holds a width.

#![allow(dead_code, reason = "the types later units of phase 43 read")]

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ratatui::text::Line as RLine;
use teff_core::protocol::ContextReport;

use crate::diff::DiffInput;
use crate::transcript::{Line, LineKind};
use crate::tui::welcome::Welcome;

// [SOT:tui:block] one transcript entry as data; layout turns it into rows at the width of a frame
#[derive(Clone, Debug)]
pub enum Block {
    Lines(Vec<Line>),
    Markdown { src: String, kind: LineKind, gutter: Gutter },
    CodeHeader { info: String, gutter: Gutter },
    Shell { text: String, hidden: bool },
    Section { title: String },
    Diff { input: DiffInput },
    Welcome(Welcome),
    Context(ContextReport),
    /// A message the user sent; `agent` names the agent it went to.
    User { text: String, agent: Option<String>, state: UserState },
    /// What happened, why, and the next step; `count` is how often it was said in the same turn.
    Note { tone: NoteTone, what: String, why: String, next: String, count: u32 },
}

/// Whether a message of the user has its turn already.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UserState {
    #[default]
    Sent,
    /// It waits until the running answer ends.
    Queued,
}

/// What a note tells by its mark and colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteTone {
    /// It worked.
    Ok,
    /// Refused, empty or stopped.
    Warn,
    /// Paused, and goes on by itself or after a step.
    Wait,
    /// It failed.
    Err,
    /// It runs.
    Run,
    /// Good to know.
    Info,
}

/// How the first columns of an agent message are drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gutter {
    Orb,
    Blank,
    None,
}

/// Blocks waiting for their marker line to reach `ingest`.
#[derive(Default)]
pub struct Sink {
    next: u32,
    slots: HashMap<u32, Block>,
    /// Slots whose marker an agent view holds, so it can be replayed.
    held: HashSet<u32>,
}

pub type SinkRef = Rc<RefCell<Sink>>;

impl Sink {
    /// Keeps `block` and returns the marker line that stands for it (`slot` is its id).
    pub fn put(&mut self, kind: LineKind, block: Block) -> Line {
        let id = self.next;
        self.next += 1;
        self.slots.insert(id, block);
        let mut marker = Line::new(kind, Vec::new());
        marker.slot = Some(id);
        marker
    }

    /// The block of marker `id`: a copy while the slot is held, else the block itself, once.
    pub fn take(&mut self, id: u32) -> Option<Block> {
        if self.held.contains(&id) {
            self.slots.get(&id).cloned()
        } else {
            self.slots.remove(&id)
        }
    }

    /// Keeps the block of `id` through every `take`, until `release` or `discard`.
    pub fn hold(&mut self, id: u32) {
        self.held.insert(id);
    }

    /// Ends the hold: the next `take` is the last.
    pub fn release(&mut self, id: u32) {
        self.held.remove(&id);
    }

    /// Drops the block of a marker that no line carries any more.
    pub fn discard(&mut self, id: u32) {
        self.held.remove(&id);
        self.slots.remove(&id);
    }

    /// Drops every block: no marker line is left.
    pub fn clear(&mut self) {
        self.held.clear();
        self.slots.clear();
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// What the foot row shows: the prompt's own keys, or a bar that takes its place (find, copy).
#[derive(Clone, Debug, PartialEq)]
pub enum FooterState {
    Keys,
    Custom(RLine<'static>),
}

/// The answer of a screen component to a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keyed {
    Pass,
    Taken,
    Do(Action),
}

/// What a key asks the loop to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Slash(String),
    Find,
    CopyMode,
    Top,
    Bottom,
    Mode,
    /// Opens the activity panel.
    Activity,
    /// Hands the screen to a terminal.
    Terminal,
}

/// The plan the agent last stated.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanNote {
    pub understanding: String,
    pub steps: Vec<String>,
}
