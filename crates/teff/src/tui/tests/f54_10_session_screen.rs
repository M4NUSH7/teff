//! Frozen tests of unit 54-10: the screen after `/new`, queued commands, short pauses and a lone `/`.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::KeyCode;
use teff_core::commands::format_time;
use teff_core::protocol::{CommandInfo, Event, Op, OutputStyle, PermissionMode, SessionId, TextKind};
use teff_core::trouble;

use super::h43::H43;
use super::{app, key, started, text, texts, turn_ended, turn_started};
use crate::tui::dialog::Dialog;
use crate::tui::welcome::Welcome;

const QUEUED: &str = "queued, runs when this answer ends";

fn welcome() -> Welcome {
    Welcome { version: "0.3.3".into(), model: None, effort: None, cwd: "~/shop-api".into(), git: None }
}

fn session(id: &str) -> Event {
    Event::SessionStarted {
        session: SessionId::from(id),
        project: "shop-api".into(),
        branch: Some("main".into()),
        mode: PermissionMode::Manual,
        output_style: OutputStyle::Efficient,
        model: None,
        effort: None,
    }
}

fn commands() -> Event {
    let list = ["model", "new", "compact", "quit"].map(|name| CommandInfo::new(name, "a command"));
    Event::CommandList { commands: list.to_vec() }
}

/// A started full screen with its commands.
fn screen(width: u16, rows: u16) -> H43 {
    let mut h = H43::new(width, rows);
    h.app.full = true;
    h.app.set_welcome(Some(welcome()));
    h.event(&session("s1"));
    h.event(&commands());
    h
}

/// Types `words` and presses enter; every op of it.
fn send(h: &mut H43, words: &str) -> Vec<Op> {
    let mut ops: Vec<Op> = words.chars().flat_map(|c| h.key(key(KeyCode::Char(c)))).collect();
    ops.extend(h.key(key(KeyCode::Enter)));
    ops
}

fn drawn(h: &mut H43) -> Vec<String> {
    h.draw();
    h.rows()
}

fn slash(name: &str) -> Op {
    Op::SlashCommand { name: name.into(), args: String::new() }
}

#[test]
fn new_keeps_the_full_frame() {
    for (width, height) in [(80, 24), (120, 36)] {
        let mut h = screen(width, height);
        let first = drawn(&mut h);
        send(&mut h, "hello");
        h.event(&turn_started());
        h.event(&text(TextKind::Finding, "Hello to you", true));
        h.event(&turn_ended());
        h.draw();
        assert_eq!(send(&mut h, "/new"), [slash("new")]);
        h.event(&session("s2"));
        h.event(&commands());
        let after = drawn(&mut h);
        assert!(
            !after.iter().any(|r| r.contains(['\u{256d}', '\u{256e}', '\u{2570}', '\u{256f}'])),
            "{width}x{height}: no rounded card: {after:#?}"
        );
        assert_eq!(after, first, "{width}x{height}: the first screen, as at start");
    }
}

#[test]
fn the_inline_screen_keeps_its_card() {
    let mut a = app();
    a.set_width(80);
    a.set_welcome(Some(welcome()));
    a.on_event(&commands());
    a.on_event(&started("shop-api", Some("main"), PermissionMode::Manual));
    assert_eq!(a.submit("/new".into()).ops, [slash("new")]);
    let shown = texts(&a.on_event(&session("s2")));
    let has = |corner: char| shown.iter().any(|l| l.contains(corner));
    assert!(has('\u{256d}') && has('\u{2570}'), "the card: {shown:#?}");
}

#[test]
fn a_command_during_a_stream_is_queued() {
    let mut h = screen(80, 24);
    h.event(&turn_started());
    h.event(&text(TextKind::Finding, "The answer so far", true));
    assert_eq!(send(&mut h, "/compact"), [slash("compact")]);
    assert_eq!(send(&mut h, "/new"), [slash("new")]);
    send(&mut h, "and then this");
    let rows = drawn(&mut h);
    assert_eq!(rows.iter().filter(|r| r.contains(QUEUED)).count(), 2, "a queued block for each command: {rows:#?}");
    let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap_or_else(|| panic!("{needle:?}: {rows:#?}"));
    assert!(at("The answer so far") < at("/compact"), "under the answer: {rows:#?}");
    assert!(at("/compact") < at("/new") && at("/new") < at("and then this"), "in the order sent: {rows:#?}");

    h.event(&turn_ended());
    let rows = drawn(&mut h);
    assert!(!rows.iter().any(|r| r.contains(QUEUED)), "the answer has ended, no command waits: {rows:#?}");
}

#[test]
fn quit_is_never_queued() {
    let mut h = screen(80, 24);
    h.event(&turn_started());
    h.event(&text(TextKind::Finding, "The answer so far", true));
    assert_eq!(send(&mut h, "/quit"), [slash("quit")], "sent at once");
    let rows = drawn(&mut h);
    assert!(!rows.iter().any(|r| r.contains("queued")), "{rows:#?}");
    h.event(&Event::SessionEnded);
    assert!(h.app.ended, "the program ends");
}

/// The time `secs` from now as the engine writes the end of a pause, in UTC.
fn in_secs(secs: u64) -> String {
    let at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + secs;
    let minute = format_time(i64::try_from(at * 1000).unwrap());
    let (date, clock) = minute.split_once(' ').expect("a date and a clock");
    format!("{date}T{clock}:{:02}Z", at % 60)
}

fn paused(secs: u64) -> H43 {
    let mut h = screen(80, 24);
    h.event(&turn_started());
    let what = "Acme allows no more requests before then. teff goes on by itself.";
    let reason = trouble::build(what, "", "wait, or /model to use another model");
    h.event(&Event::Paused { reason, until: Some(in_secs(secs)) });
    h
}

/// The seconds of the `Paused for N s` row.
fn seconds(rows: &[String]) -> u64 {
    let found = rows.iter().find_map(|r| r.split_once("Paused for "));
    let after = found.unwrap_or_else(|| panic!("no `Paused for`: {rows:#?}")).1;
    let (number, rest) = after.split_once(' ').expect("a number and a unit");
    assert!(rest.starts_with('s'), "seconds: {after:?}");
    number.parse().expect("a number")
}

#[test]
fn a_short_pause_is_in_seconds() {
    let mut h = paused(31);
    let rows = drawn(&mut h);
    let first = seconds(&rows);
    assert!((29..=31).contains(&first), "{first}: {rows:#?}");
    std::thread::sleep(Duration::from_millis(2100));
    h.app.tick(Instant::now());
    let rows = drawn(&mut h);
    let second = seconds(&rows);
    assert!(second < first, "it counts down: {first} then {second}: {rows:#?}");

    let mut h = paused(300);
    let rows = drawn(&mut h);
    assert!(rows.iter().any(|r| r.contains("Paused until ")), "a long pause shows the clock: {rows:#?}");
    assert!(!rows.iter().any(|r| r.contains("Paused for ")), "{rows:#?}");
}

#[test]
fn a_lone_slash_opens_the_list() {
    let mut h = screen(80, 24);
    let ops = send(&mut h, "/");
    assert!(ops.is_empty(), "nothing is sent: {ops:?}");
    assert!(matches!(h.state.dialogs.top(), Some(Dialog::Palette(_))), "the list ctrl+p opens");
    assert!(h.app.input.is_empty(), "{:?}", h.app.input.text());
    let rows = drawn(&mut h);
    assert!(!rows.iter().any(|r| r.contains("unknown command")), "{rows:#?}");
}
