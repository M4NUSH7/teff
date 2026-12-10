//! The agent orb (ADR 0008 A.3): teff's own glyph, a 3 x 3 lattice of dots drawn as two braille
//! cells. While the agent works the dots light outward from the centre in rings (the centre,
//! then the four edges, then the four corners), one wave per [`CYCLE`]; idle, and without colour,
//! it holds a still frame (the centre and its ring). Pure: a frame is a function of time.

use std::time::Duration;

use super::theme::Depth;
use crate::transcript::{Span, Style};

/// One wave from the centre to the corners.
pub const CYCLE: Duration = Duration::from_millis(1200);
/// Columns the orb takes.
pub const WIDTH: usize = 2;

/// The braille dot columns (of the four the two cells hold) and rows of the lattice.
const COLS: [usize; 3] = [1, 2, 3];
const ROWS: [usize; 3] = [0, 1, 2];

/// The bit of the braille dot at column `col` (0 or 1 inside a cell) and row `row` (0 to 3).
fn dot(col: usize, row: usize) -> u32 {
    match (col, row) {
        (0, 3) => 0x40,
        (1, 3) => 0x80,
        (0, r) => 1 << r,
        (_, r) => 1 << (r + 3),
    }
}

/// The ring of a lattice point: 0 the centre, 1 an edge, 2 a corner.
fn ring(i: usize, j: usize) -> usize {
    i.abs_diff(1) + j.abs_diff(1)
}

/// The two cells with the points of the lit rings; the cell with the centre is bright when the
/// centre is lit.
fn cells(lit: [bool; 3]) -> Vec<Span> {
    let mut bits = [0u32; 2];
    for (i, &col) in COLS.iter().enumerate() {
        for (j, &row) in ROWS.iter().enumerate() {
            if lit[ring(i, j)] {
                bits[col / 2] |= dot(col % 2, row);
            }
        }
    }
    let glyph = |b: u32| char::from_u32(0x2800 + b).unwrap_or(' ').to_string();
    let centre_cell = COLS[1] / 2;
    (0..2)
        .map(|c| {
            let style = if c == centre_cell && lit[0] {
                Style::AgentBright
            } else {
                Style::Agent
            };
            Span::new(glyph(bits[c]), style)
        })
        .collect()
}

/// The still orb: the centre and the ring around it.
pub fn still() -> Vec<Span> {
    cells([true, true, false])
}

/// Which rings are lit `t` into the animation: a wave front moves from the centre (0) past the
/// corners (2) once a cycle, and each ring stays lit for two of the cycle's four steps.
pub fn lit_at(t: Duration) -> [bool; 3] {
    let cycle = CYCLE.as_millis();
    let front = (t.as_millis() % cycle) * 4 / cycle;
    let mut lit = [false; 3];
    for (r, on) in lit.iter_mut().enumerate() {
        let r = r as u128;
        *on = front >= r && front - r < 2;
    }
    lit
}

/// The orb `t` after the agent started working, at `depth`; still without colour.
pub fn frame(t: Duration, depth: Depth) -> Vec<Span> {
    if depth == Depth::None {
        return still();
    }
    cells(lit_at(t))
}
