//! The welcome box and the `/context` grid in block mode: their inputs are the block (43-11).

use teff_core::protocol::ContextReport;

use super::{Builder, Line, LineKind};
use crate::tui::block::Block;
use crate::tui::welcome::Welcome;
use crate::tui::{context_grid, welcome};

/// The welcome box at `width`.
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "the inline path's port; the block tests read it")
)]
pub fn welcome_lines(info: &Welcome, width: u16) -> Vec<Line> {
    welcome::lines(info, width)
}

/// The context grid at `width`.
#[cfg_attr(
    not(test),
    allow(dead_code, reason = "the inline path's port; the block tests read it")
)]
pub fn context_lines(report: &ContextReport, width: u16) -> Vec<Line> {
    context_grid::lines(report, width)
}

impl Builder {
    // [SOT:tui:intro-blocks] block-mode welcome: one marker line holding the `Welcome` record
    pub fn welcome_slot(&self, info: &Welcome) -> Vec<Line> {
        let block = Block::Welcome(info.clone());
        let marker = self.sink().borrow_mut().put(LineKind::Status, block);
        vec![marker]
    }

    pub fn context_slot(&self, report: &ContextReport) -> Vec<Line> {
        let block = Block::Context(report.clone());
        let marker = self.sink().borrow_mut().put(LineKind::Status, block);
        vec![marker]
    }
}
