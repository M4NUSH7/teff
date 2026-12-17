//! The activity panel: subagents, shell commands and sessions in three tabs, in the place of the prompt.

#![allow(dead_code, reason = "the full screen opens the panel")]

use std::time::Instant;

use crossterm::event::KeyEvent;
use ratatui::Frame;
use ratatui::layout::Rect;
use teff_core::protocol::{AgentId, Decision, JobId, Op};

use super::app::App;
use super::block::Action;

/// The three lists of the panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Subagents,
    Shell,
    Sessions,
}

/// What the panel keeps between keys and frames.
#[derive(Clone, Debug, Default)]
pub struct ActivityState {
    pub open: bool,
    pub tab: Tab,
    /// The selected row of the list.
    pub cursor: usize,
    /// The job whose output is shown instead of the list.
    pub output: Option<JobId>,
    /// The first row of the list or of the output shown.
    pub top: usize,
    /// When the output of the open job was last asked for.
    pub polled: Option<Instant>,
}

/// What a key did to the panel.
#[derive(Clone, Debug, PartialEq)]
pub enum ActivityKey {
    /// The panel does not take the key.
    Pass,
    /// The panel took the key and nothing else happens.
    Taken,
    /// Send these ops.
    Ops(Vec<Op>),
    /// The screen runs this action.
    Do(Action),
    /// Follow this agent.
    Focus(AgentId),
    /// Start a reply to this agent's question; the panel closes.
    Reply(AgentId),
    /// Answer this agent's deviation.
    Answer(AgentId, Decision),
}

impl ActivityState {
    /// Opens the panel on the tab that has something running.
    pub fn open(&mut self, _app: &App) {}

    /// What `key` does to the open panel.
    pub fn on_key(&mut self, _app: &App, _key: KeyEvent) -> ActivityKey {
        ActivityKey::Pass
    }

    /// Time-driven work: the ops that refresh an open output.
    pub fn tick(&mut self, _app: &App, _now: Instant) -> Vec<Op> {
        Vec::new()
    }
}

/// Rows the panel takes on a terminal of `rows` rows.
pub fn height(_app: &App, _state: &ActivityState, _rows: u16) -> u16 {
    0
}

/// Draws the panel in `area`.
pub fn draw(_frame: &mut Frame, _area: Rect, _app: &App, _state: &ActivityState, _now: Instant) {}

/// What runs now, as the foot row shows it: `2 subagents · 1 shell`; empty when nothing runs.
pub fn counts(_app: &App) -> String {
    String::new()
}
