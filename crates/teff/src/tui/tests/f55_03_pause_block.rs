//! Frozen tests of the pause note: one per turn, rewritten in place.

use crossterm::event::KeyCode;
use teff_core::protocol::{Event, PermissionMode, TextKind};
use teff_core::trouble;

use super::h43::H43;
use super::{key, started, text, turn_ended, turn_started};
use crate::tui::block::{Block, NoteTone};

type Said = (NoteTone, String, String, String, u32);

const LIMIT: &str = "Acme allows no more requests before then. teff goes on by itself.";
const LIMIT_NEXT: &str = "wait, or /model to use another model";
const BUDGET: &str = "Paused: this run has used its budget";
const BUDGET_WHY: &str = "$5.00 of $5.00 is spent.";
const BUDGET_NEXT: &str = "/settings budget to raise it, then send a message";

/// A full screen of 80x24 whose session has started.
fn screen() -> H43 {
    let mut h = H43::new(80, 24);
    h.app.full = true;
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    h
}

/// Every note of the conversation, in order.
fn notes(h: &H43) -> Vec<Said> {
    h.state
        .store
        .blocks()
        .iter()
        .filter_map(|b| match b {
            Block::Note { tone, what, why, next, count } => Some((*tone, what.clone(), why.clone(), next.clone(), *count)),
            _ => None,
        })
        .collect()
}

fn said(tone: NoteTone, what: &str, why: &str, next: &str) -> Said {
    (tone, what.to_owned(), why.to_owned(), next.to_owned(), 1)
}

/// The user sends a message and its turn starts.
fn new_turn(h: &mut H43, words: &str) {
    for c in words.chars() {
        h.key(key(KeyCode::Char(c)));
    }
    h.key(key(KeyCode::Enter));
    h.event(&turn_started());
}

fn limit_pause() -> Event {
    Event::Paused { reason: trouble::build(LIMIT, "", LIMIT_NEXT), until: Some("2099-12-17T14:32:00+02:00".into()) }
}

fn budget_pause() -> Event {
    Event::Paused { reason: trouble::build(BUDGET, BUDGET_WHY, BUDGET_NEXT), until: None }
}

#[test]
fn three_retries_of_a_turn_leave_one_note_that_says_resumed() {
    let mut h = screen();
    new_turn(&mut h, "go on");
    for _ in 0..3 {
        h.event(&limit_pause());
        h.event(&Event::Resumed);
    }
    assert_eq!(notes(&h), vec![said(NoteTone::Info, "Resumed", "", "")]);
}

#[test]
fn a_second_pause_rewrites_the_note_and_a_new_turn_adds_its_own() {
    let mut h = screen();
    new_turn(&mut h, "go on");
    h.event(&limit_pause());
    h.event(&budget_pause());
    let first = said(NoteTone::Wait, BUDGET, BUDGET_WHY, BUDGET_NEXT);
    assert_eq!(notes(&h), vec![first.clone()], "one note, with the second pause's words");

    h.event(&text(TextKind::Finding, "Stopped for now", true));
    h.event(&turn_ended());
    new_turn(&mut h, "again");
    h.event(&limit_pause());
    assert_eq!(notes(&h), vec![first, said(NoteTone::Wait, "Paused until 14:32", LIMIT, LIMIT_NEXT)]);
}
