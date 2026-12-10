//! The screen-test harness: frames at four widths with a resize between frames.
#![allow(dead_code)]

use std::time::Instant;

use crossterm::event::KeyEvent;
use teff_core::protocol::{Event, Op};

use super::vt::{Rig, assert_fits, assert_no_erase_all, assert_pinned};

/// The (columns, rows) every frame runs at.
pub(super) const WIDTHS: [(u16, u16); 4] = [(60, 24), (80, 24), (120, 40), (200, 50)];

// [SOT:tui:frames] One app on one emulator, driven by events and keys and resized between frames.
pub(super) struct Frames {
    rig: Rig,
}

impl Frames {
    pub(super) fn new(width: u16, rows: u16) -> Frames {
        Frames { rig: Rig::new(width, rows) }
    }

    pub(super) fn event(&mut self, ev: &Event) {
        let lines = self.rig.app.on_event(ev);
        self.rig.insert(&lines);
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Vec<Op> {
        let out = self.rig.app.on_key(key, Instant::now());
        self.rig.insert(&out.lines);
        out.ops
    }

    pub(super) fn resize(&mut self, width: u16, rows: u16) {
        self.rig.resize(width, rows);
    }

    pub(super) fn draw(&mut self) {
        self.rig.draw();
    }

    pub(super) fn settle(&mut self) {
        self.rig.refresh();
        self.rig.draw();
    }

    pub(super) fn rows(&self) -> Vec<String> {
        self.rig.rows()
    }

    pub(super) fn writes(&self) -> usize {
        self.rig.vt.writes().len()
    }

    pub(super) fn scrollback_len(&self) -> usize {
        self.rig.vt.scrollback_len()
    }

    pub(super) fn size(&self) -> (u16, u16) {
        let size = self.rig.size.get();
        (size.width, size.height)
    }
}

pub(super) fn assert_intact(frames: &Frames, label: &str) {
    assert_fits(&frames.rig.vt, label);
    assert_no_erase_all(&frames.rig.vt, label);
    let (width, _) = frames.size();
    assert_pinned(&frames.rows(), width, label);
}

pub(super) fn walk_widths(mut script: impl FnMut(&mut Frames, (u16, u16))) {
    for (width, rows) in WIDTHS {
        let mut frames = Frames::new(width, rows);
        frames.draw();
        assert_intact(&frames, &format!("{width}x{rows} before the script"));
        script(&mut frames, (width, rows));
        frames.draw();
        assert_intact(&frames, &format!("{width}x{rows} after the script"));
    }
}

pub(super) fn resize_walk(frames: &mut Frames, label: &str) {
    for step in [0, 1, 2, 3, 2, 1, 0] {
        let (width, rows) = WIDTHS[step];
        frames.resize(width, rows);
        frames.draw();
        frames.settle();
        assert_intact(frames, &format!("{label} {width}x{rows}"));
    }
}
