//! A file diff in block mode: the two texts are the block, the stacked rows come at layout (43-09).

use super::{Builder, Line, LineKind, diff_lines};
use crate::diff::{DiffInput, DiffView};
use crate::tui::block::Block;

/// The stacked rows of `input` at `width`, from column 0.
#[allow(dead_code, reason = "called by layout (43-01)")]
pub fn lines(input: &DiffInput, width: u16) -> Vec<Line> {
    diff_lines(&DiffView::new(input, width))
}

impl Builder {
    // [SOT:tui:diff-blocks] block-mode body of `Builder::diff_block`: one marker line, no clipped live diff
    pub fn diff_slot(&mut self, input: &DiffInput) -> Vec<Line> {
        let marker = self
            .sink()
            .borrow_mut()
            .put(LineKind::Diff, Block::Diff { input: input.clone() });
        vec![marker]
    }
}
