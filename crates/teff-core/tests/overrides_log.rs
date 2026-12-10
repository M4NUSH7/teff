//! The user-input log (phase 13 unit 03): turns, truncation, sessions.

use teff_core::overrides::{InputKind, UserInputLog};

fn texts(log: &UserInputLog, session: Option<&str>) -> Vec<String> {
    log.current_turn(session).into_iter().map(|e| e.text).collect()
}

#[test]
fn a_prompt_replaces_the_turn_and_override_text_appends_after_it() {
    let log = UserInputLog::new();
    log.record_prompt_for_test("s", "first prompt");
    log.record_override_text_for_test("s", "first override");
    assert_eq!(texts(&log, Some("s")), ["first prompt", "first override"]);
    log.record_prompt_for_test("s", "second prompt");
    assert_eq!(texts(&log, Some("s")), ["second prompt"]);
    log.record_override_text_for_test("s", "a");
    log.record_override_text_for_test("s", "b");
    let turn = log.current_turn(Some("s"));
    assert_eq!(turn.iter().map(|e| e.text.as_str()).collect::<Vec<_>>(), ["second prompt", "a", "b"]);
    assert_eq!(turn[0].kind, InputKind::Prompt);
    assert_eq!(turn[1].kind, InputKind::OverrideCommand);
    assert!(turn[0].seq < turn[1].seq && turn[1].seq < turn[2].seq);
    assert!(turn.iter().all(|e| e.session == "s"));
}

#[test]
fn long_text_is_cut_to_8000_characters() {
    let log = UserInputLog::new();
    log.record_prompt_for_test("s", &"x".repeat(9_000));
    assert_eq!(log.current_turn(Some("s"))[0].text.chars().count(), 8_000);
    log.record_override_text_for_test("s", &"\u{e9}".repeat(8_500));
    assert_eq!(log.current_turn(Some("s"))[1].text.chars().count(), 8_000);
    log.record_prompt_for_test("s", &"y".repeat(8_000));
    assert_eq!(log.current_turn(Some("s"))[0].text.chars().count(), 8_000);
}

#[test]
fn sessions_are_kept_apart_and_none_means_the_latest() {
    let log = UserInputLog::new();
    assert!(log.current_turn(None).is_empty());
    assert_eq!(log.last_session(), None);
    log.record_prompt_for_test("a", "from a");
    log.record_prompt_for_test("b", "from b");
    log.record_prompt_for_test("a", "from a again");
    assert_eq!(texts(&log, Some("b")), ["from b"]);
    assert_eq!(texts(&log, Some("a")), ["from a again"]);
    assert_eq!(log.last_session().as_deref(), Some("a"));
    assert_eq!(texts(&log, None), ["from a again"]);
    assert!(texts(&log, Some("zzz")).is_empty());
}

#[test]
fn at_most_twenty_sessions_are_kept() {
    let log = UserInputLog::new();
    for i in 0..25 {
        log.record_prompt_for_test(&format!("s{i}"), &format!("text {i}"));
    }
    assert!(texts(&log, Some("s0")).is_empty());
    assert!(texts(&log, Some("s4")).is_empty());
    assert_eq!(texts(&log, Some("s5")), ["text 5"]);
    assert_eq!(texts(&log, Some("s24")), ["text 24"]);
    assert_eq!(log.last_session().as_deref(), Some("s24"));
}
