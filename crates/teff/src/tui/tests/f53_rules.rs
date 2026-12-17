//! The eight layout rules run over every screen, size and profile, and a hand-made frame per rule that breaks it and keeps it.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use super::rules::{
    NOT_DRAWN, PROFILES, SIZES, SKIPPED, Shot, Violation, bg_of, rule_1, rule_2, rule_3, rule_4, rule_5, rule_6, rule_7,
    rule_8, screens, shots, tool_pairs, views,
};
use crate::tui::theme::Token;

/// What a failing rule prints: the count and the first 20 violations.
fn report(rule: u8, found: &[Violation]) -> String {
    let shown: Vec<String> = found.iter().take(20).map(ToString::to_string).collect();
    format!(
        "rule {rule}: {} violations, the first {}:\n{}\n(profiles a unit test cannot draw: {NOT_DRAWN:?})",
        found.len(),
        shown.len(),
        shown.join("\n")
    )
}

/// The violations of one rule over every screen.
fn every(check: fn(&Shot) -> Vec<Violation>) -> Vec<Violation> {
    assert!(!shots().is_empty(), "no screen was drawn");
    shots().iter().flat_map(check).collect()
}

fn canvas(cols: u16, rows: u16) -> Buffer {
    Buffer::empty(Rect::new(0, 0, cols, rows))
}

fn put(buf: &mut Buffer, x: u16, y: u16, text: &str) {
    buf.set_string(x, y, text, Style::default());
}

fn lay(buf: &mut Buffer, area: Rect, token: Token) {
    buf.set_style(area, Style::default().bg(bg_of(token)));
}

fn seen(buf: &Buffer, profile: &'static str) -> Shot {
    Shot::of("proof", profile, buf)
}

// ---- the rules over the screens ----

#[test]
fn rule_1_no_cut_sign_without_a_way_to_read_the_whole_text() {
    let found = every(rule_1);
    assert!(found.is_empty(), "{}", report(1, &found));
}

#[test]
fn rule_2_a_blank_column_follows_every_mark() {
    let found = every(rule_2);
    assert!(found.is_empty(), "{}", report(2, &found));
}

#[test]
fn rule_3_a_bar_is_as_high_as_its_ground() {
    let found = every(rule_3);
    assert!(found.is_empty(), "{}", report(3, &found));
}

#[test]
fn rule_4_the_ground_of_a_block_ends_in_one_straight_column() {
    let found = every(rule_4);
    assert!(found.is_empty(), "{}", report(4, &found));
}

#[test]
fn rule_5_a_tool_row_keeps_its_columns_from_running_to_ended() {
    let pairs = tool_pairs();
    assert!(!pairs.is_empty(), "the running and the ended tool row were not drawn");
    let found: Vec<Violation> = pairs.iter().flat_map(|(running, ended)| rule_5(running, ended)).collect();
    assert!(found.is_empty(), "{}", report(5, &found));
}

#[test]
fn rule_6_a_list_at_60x15_shows_five_rows() {
    let found = every(rule_6);
    assert!(shots().iter().any(|s| s.cols == 60 && s.rows == 15 && !s.list.is_empty()), "no list was drawn at 60x15");
    assert!(found.is_empty(), "{}", report(6, &found));
}

#[test]
fn rule_7_text_starts_in_the_text_column_or_the_row_text_column() {
    let found = every(rule_7);
    assert!(found.is_empty(), "{}", report(7, &found));
}

#[test]
fn rule_8_no_raw_key_no_raw_choice_list_and_no_zero_percent_of_an_unknown_window() {
    let found = every(rule_8);
    assert!(found.is_empty(), "{}", report(8, &found));
}

// ---- the rules over a frame made by hand ----

#[test]
fn proof_rule_1_a_cut_text_breaks_it_and_a_text_read_whole_elsewhere_keeps_it() {
    let mut broken = canvas(80, 24);
    put(&mut broken, 4, 3, "The retry client waits for the answ\u{2026}");
    assert_eq!(rule_1(&seen(&broken, "default")).len(), 1);
    let mut kept = broken.clone();
    put(&mut kept, 4, 6, "The retry client waits for the answer in full");
    assert!(rule_1(&seen(&kept, "default")).is_empty());
}

#[test]
fn proof_rule_2_a_mark_against_its_text_breaks_it_and_a_blank_keeps_it() {
    let mut broken = canvas(80, 24);
    put(&mut broken, 4, 3, "\u{25cf}Read");
    assert_eq!(rule_2(&seen(&broken, "default")).len(), 1);
    let mut kept = canvas(80, 24);
    put(&mut kept, 4, 3, "\u{25cf} Read");
    assert!(rule_2(&seen(&kept, "default")).is_empty());
}

#[test]
fn proof_rule_3_a_bar_shorter_than_its_ground_breaks_it_and_a_full_bar_keeps_it() {
    let ground = Rect::new(2, 3, 20, 2);
    let mut broken = canvas(80, 24);
    lay(&mut broken, ground, Token::Panel);
    put(&mut broken, 2, 3, "\u{2503}");
    assert_eq!(rule_3(&seen(&broken, "default")).len(), 1);
    let mut kept = broken.clone();
    put(&mut kept, 2, 4, "\u{2503}");
    assert!(rule_3(&seen(&kept, "default")).is_empty());
}

#[test]
fn proof_rule_4_two_ends_of_ground_break_it_and_one_end_keeps_it() {
    let mut broken = canvas(80, 24);
    lay(&mut broken, Rect::new(2, 3, 20, 1), Token::Panel);
    lay(&mut broken, Rect::new(2, 4, 10, 1), Token::Panel);
    assert_eq!(rule_4(&seen(&broken, "default")).len(), 1);
    let mut kept = canvas(80, 24);
    lay(&mut kept, Rect::new(2, 3, 20, 2), Token::Panel);
    assert!(rule_4(&seen(&kept, "default")).is_empty());
}

#[test]
fn proof_rule_5_a_running_row_one_column_off_breaks_it_and_the_same_columns_keep_it() {
    let mut ended = canvas(80, 24);
    put(&mut ended, 4, 3, "\u{25cf} Read  src/http/retry.rs  64 lines");
    let mut broken = canvas(80, 24);
    put(&mut broken, 3, 3, "\u{25d0} Read  src/http/retry.rs  1s");
    let mut kept = canvas(80, 24);
    put(&mut kept, 4, 3, "\u{25d0} Read  src/http/retry.rs  1s");
    let ended = seen(&ended, "default");
    assert!(!rule_5(&seen(&broken, "default"), &ended).is_empty());
    assert!(rule_5(&seen(&kept, "default"), &ended).is_empty());
}

#[test]
fn proof_rule_6_three_list_rows_at_60x15_break_it_and_five_keep_it() {
    let labels = ["Models", "Work", "Git", "Context", "Screen", "Changed"];
    let draw = |shown: usize| {
        let mut buf = canvas(60, 15);
        for (i, label) in labels.iter().take(shown).enumerate() {
            put(&mut buf, 4, u16::try_from(3 + i).unwrap_or(3), label);
        }
        let mut shot = seen(&buf, "default");
        shot.list = labels.iter().map(|l| (*l).to_owned()).collect();
        shot
    };
    assert_eq!(rule_6(&draw(3)).len(), 1);
    assert!(rule_6(&draw(5)).is_empty());
}

#[test]
fn proof_rule_7_text_in_column_6_breaks_it_and_column_4_keeps_it() {
    let mut broken = canvas(80, 24);
    put(&mut broken, 6, 3, "Fix the retry client");
    assert_eq!(rule_7(&seen(&broken, "default")).len(), 1);
    let mut kept = canvas(80, 24);
    put(&mut kept, 4, 3, "Fix the retry client");
    assert!(rule_7(&seen(&kept, "default")).is_empty());
    let mut plus = canvas(80, 24);
    put(&mut plus, 2, 3, "+ Open a terminal");
    assert!(rule_7(&seen(&plus, "default")).is_empty());
    let mut tight = canvas(80, 24);
    put(&mut tight, 2, 3, "+Open a terminal");
    assert_eq!(rule_7(&seen(&tight, "default")).len(), 1);
}

#[test]
fn proof_rule_8_a_raw_key_a_raw_list_and_a_zero_of_an_unknown_window_break_it() {
    let mut key = canvas(80, 24);
    put(&mut key, 4, 3, "model.worker_budget  high");
    assert_eq!(rule_8(&seen(&key, "default")).len(), 1);
    let mut list = canvas(80, 24);
    put(&mut list, 4, 3, "one of: low, medium, high");
    assert_eq!(rule_8(&seen(&list, "default")).len(), 1);
    let mut zero = canvas(80, 24);
    put(&mut zero, 4, 3, "Context  0% used");
    assert_eq!(rule_8(&seen(&zero, "unknown window")).len(), 1);
    assert!(rule_8(&seen(&zero, "default")).is_empty());
    let mut kept = canvas(80, 24);
    put(&mut kept, 4, 3, "Worker budget  high");
    assert!(rule_8(&seen(&kept, "default")).is_empty());
}

// ---- what is drawn ----

#[test]
fn every_view_size_and_profile_is_drawn() {
    let drawn = screens();
    let missing: Vec<String> = views().into_iter().filter(|v| !SKIPPED.contains(&v.as_str()) && !drawn.contains(v)).collect();
    assert!(missing.is_empty(), "views not drawn: {missing:?}");
    for (cols, rows) in SIZES {
        assert!(shots().iter().any(|s| s.cols == usize::from(cols) && s.rows == usize::from(rows)), "nothing drawn at {cols}x{rows}");
    }
    for profile in PROFILES {
        assert!(shots().iter().any(|s| s.profile == profile), "nothing drawn in the profile {profile}");
    }
}
