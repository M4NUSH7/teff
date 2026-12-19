//! Frozen tests of the full-frame screen and its loop: one synchronized block per pass, resize as one redraw, key routing, replay and exit.

use std::time::Duration;

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Size;
use teff_core::protocol::{CommandInfo, Event, Op, PermissionMode, Role, ToolStatus, channel};
use tokio::sync::mpsc;

use super::h43::{H43, WIDTHS};
use super::vt::{has, info, numbered};
use super::{SAMPLE, finished, key, sample_events, started, tool};
use crate::tui::alt;
use crate::tui::block::Block;
use crate::tui::dialog::Dialog;
use crate::tui::full::{drive_full, finish_to};
use crate::tui::term::{SYNC_BEGIN, SYNC_END};
use crate::tui::welcome::Welcome;
use crate::transcript::{Line, LineKind, Span};

/// The sizes the five resizing passes of the first test move to, by index into `WIDTHS`.
const MOVES: [usize; 5] = [2, 3, 0, 2, 3];

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn count(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

fn position(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn play(h: &mut H43) {
    for ev in sample_events() {
        h.event(&ev);
    }
}

fn line(text: &str) -> Line {
    Line::new(LineKind::Status, vec![Span::plain(text)])
}

fn notice() -> Dialog {
    Dialog::Notice { title: "Note".into(), rows: vec!["hello".into()] }
}

#[test]
fn one_synchronized_block_per_pass() {
    let mut h = H43::new(80, 24);
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    for pass in 0..10usize {
        if pass % 2 == 1 {
            let (width, rows) = WIDTHS[MOVES[pass / 2]];
            h.resize(width, rows);
        }
        // a typed character changes the frame, so a pass that is not a resize still writes
        h.key(key(KeyCode::Char('a')));
        let before = h.writes();
        h.draw();
        let writes = h.vt.writes();
        assert_eq!(writes.len(), before + 1, "pass {pass}: one write");
        let block = &writes[before];
        assert!(block.starts_with(SYNC_BEGIN) && block.ends_with(SYNC_END), "pass {pass}: framed by the sync pair");
        assert_eq!(count(block, SYNC_BEGIN), 1, "pass {pass}: one SYNC_BEGIN");
        assert_eq!(count(block, SYNC_END), 1, "pass {pass}: one SYNC_END");
    }
}

#[test]
fn resized_rows_equal_a_fresh_draw() {
    for (width, rows) in WIDTHS {
        for (width2, rows2) in WIDTHS {
            if (width, rows) == (width2, rows2) {
                continue;
            }
            let label = format!("{width}x{rows} -> {width2}x{rows2}");
            let mut moved = H43::new(width, rows);
            play(&mut moved);
            moved.draw();
            moved.resize(width2, rows2);
            moved.draw();
            let mut fresh = H43::new(width2, rows2);
            play(&mut fresh);
            fresh.draw();
            assert!(fresh.rows().iter().any(|r| r.contains("Edit  src/auth/refresh.ts")), "{label}: the sample is on screen");
            assert_eq!(moved.rows(), fresh.rows(), "{label}");
        }
    }
}

#[test]
fn no_scrollback_growth_and_no_erase_all() {
    let mut h = H43::new(60, 24);
    play(&mut h);
    h.state.store.push(Block::Lines(numbered(0, 80)));
    h.draw();
    for i in 0..20usize {
        let (width, rows) = WIDTHS[(i + 1) % 4];
        h.resize(width, rows);
        h.draw();
        assert_eq!(h.scrollback_len(), 0, "resize {i} to {width}x{rows}");
    }
    let bytes = h.vt.stream();
    assert!(!has(&bytes, b"\x1b[2J"), "erase-all reached the terminal");
    assert!(!has(&bytes, b"\x1b[3J"), "erase-scrollback reached the terminal");
}

#[test]
fn settle_time_is_ignored() {
    let mut shell = info();
    shell.resize_settle_ms = 400;
    let mut h = H43::with_info(80, 24, &shell);
    play(&mut h);
    h.draw();
    h.resize(120, 40);
    h.draw();
    let mut fresh = H43::new(120, 40);
    play(&mut fresh);
    fresh.draw();
    assert_eq!(h.rows().len(), 40, "the emulator is at the new size");
    assert_eq!(h.rows(), fresh.rows(), "the pass that saw the new size redrew it");
}

#[test]
fn events_become_blocks_in_order() {
    let mut h = H43::new(80, 24);
    play(&mut h);
    let rows = h.state.store.plain(80);
    // the gutter holds the tool dot, so the plain rows carry none; one blank row stands between two blocks except two tool calls
    // the sample is the inline screen's; here two blank columns stand between the name of a tool and its target
    let want: Vec<String> = SAMPLE[2..]
        .iter()
        .enumerate()
        .flat_map(|(i, row)| {
            let tool = row.starts_with('\u{25cf}');
            let after_tool = i > 0 && SAMPLE[1 + i].starts_with('\u{25cf}');
            let blank = (i > 0 && !(tool && after_tool)).then(String::new);
            let text = row.trim_start_matches('\u{25cf}').trim_start();
            let text = if tool { text.replacen('(', "  ", 1).trim_end_matches(')').to_owned() } else { text.to_owned() };
            blank.into_iter().chain([text])
        })
        .collect();
    assert_eq!(rows, want, "the blocks in order");
}

#[test]
fn keys_route_dialog_then_find_then_copy_then_scroll_then_app() {
    let mut h = H43::new(80, 24);
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    h.state.store.push(Block::Lines(numbered(0, 100)));

    // a notice over an open find: the notice takes the keys
    h.state.dialogs.push(notice());
    h.state.find.open();
    h.key(key(KeyCode::PageUp));
    h.key(key(KeyCode::Char('x')));
    assert_eq!(h.state.scroll.top, None, "PageUp did not scroll under a notice");
    assert!(h.app.input.is_empty(), "x did not reach the input under a notice");
    assert_eq!(h.state.find.query, "", "x did not reach find under a notice");
    h.key(key(KeyCode::Esc));
    assert!(h.state.dialogs.is_empty(), "Esc closed the notice");

    // find takes every key while it is open
    h.key(key(KeyCode::PageUp));
    assert_eq!(h.state.scroll.top, None, "PageUp did not scroll under find");
    h.key(key(KeyCode::Char('x')));
    assert_eq!(h.state.find.query, "x", "x reached find");
    assert!(h.app.input.is_empty(), "x did not reach the input under find");
    h.key(key(KeyCode::Esc));
    assert!(!h.state.find.is_open(), "Esc closed find");

    // copy mode takes every key while it is open
    h.state.copy.open(5);
    h.key(key(KeyCode::Char('x')));
    assert!(h.app.input.is_empty(), "x did not reach the input under copy mode");
    h.key(key(KeyCode::Esc));
    assert!(!h.state.copy.is_open(), "Esc closed copy mode");

    // closed: PageUp scrolls and x reaches the input
    h.state.scroll.top = None;
    h.key(key(KeyCode::PageUp));
    assert!(h.state.scroll.top.is_some(), "PageUp scrolled");
    h.key(key(KeyCode::Char('x')));
    assert_eq!(h.app.input.text(), "x", "x reached the input");
}

#[test]
fn ctrl_p_opens_the_palette_and_run_sends_the_op() {
    let mut h = H43::new(100, 30);
    h.event(&Event::CommandList {
        commands: vec![
            CommandInfo::new("help", "Show the commands"),
            CommandInfo::new("model", "Choose the model"),
            CommandInfo::new("new", "Start a new session"),
        ],
    });
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    h.key(ctrl('p'));
    assert_eq!(h.state.dialogs.len(), 1, "ctrl+p opened one dialog");
    assert!(matches!(h.state.dialogs.top(), Some(Dialog::Palette(_))), "the dialog is the palette");
    for c in "/mod".chars() {
        h.key(key(KeyCode::Char(c)));
    }
    let ops = h.key(key(KeyCode::Enter));
    assert_eq!(ops, vec![Op::SlashCommand { name: "model".into(), args: String::new() }]);
    assert!(h.state.dialogs.is_empty(), "running a row closed the palette");
}

#[test]
fn replay_follows_the_welcome() {
    let mut h = H43::new(80, 24);
    h.app.full = true;
    h.app.set_welcome(Some(Welcome {
        version: "0.3.1".into(),
        model: None,
        effort: None,
        cwd: "/work/shop-api".into(),
        git: None,
    }));
    h.replay = vec![Block::Lines(vec![line("replayed one")]), Block::Lines(vec![line("replayed two")])];
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    h.event(&tool("c1", Role::Worker, Some("T1"), "edit", "src/live.rs"));
    h.event(&finished("c1", ToolStatus::Ok, None));
    assert!(matches!(h.state.store.blocks().first(), Some(Block::Welcome(_))), "the welcome block comes first");
    let rows = h.state.store.plain(80);
    let at = |needle: &str| rows.iter().position(|r| r.contains(needle)).unwrap_or_else(|| panic!("{needle:?} is not in {rows:?}"));
    assert!(at("replayed one") < at("replayed two"), "the replay keeps its order");
    assert!(at("replayed two") < at("Edit  src/live.rs"), "the replay is before the first live line");
    assert!(h.replay.is_empty(), "the replay was pushed once");
}

#[tokio::test(flavor = "current_thread")]
async fn session_end_ends_the_loop() {
    let (front, engine) = channel(16);
    let (keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut h = H43::new(80, 24);
    engine.events.send(started("shop-api", Some("main"), PermissionMode::Manual)).await.unwrap();
    engine.events.send(Event::SessionEnded).await.unwrap();
    let ended = tokio::time::timeout(Duration::from_secs(10), drive_full(&mut h.screen, front, info(), keys, None, Vec::new())).await;
    assert!(ended.expect("the loop ended").is_ok(), "an ended session is Ok");
    drop(keys_tx);
    drop(engine);
}

#[test]
fn below_the_floor_draws_the_notice() {
    let mut h = H43::new(59, 14);
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    assert!(h.try_draw().is_ok(), "draw returns Ok below the floor");
    let rows = h.rows();
    assert_eq!(rows[0], "Terminal too small: 59x14, needs 60x15");
    assert_eq!(rows[1], "Ctrl+C quits");
    assert!(rows[2..].iter().all(String::is_empty), "{rows:?}");
    h.resize(60, 15);
    h.draw();
    let rows = h.rows();
    // the first screen at 60x15: the logo, a 2-row prompt, a blank row and the foot row, one row above the edge
    assert!(rows[13].contains("/ commands"), "the foot row is drawn under the prompt: {rows:?}");
    assert!(!rows.iter().any(|r| r.contains("Terminal too small")), "{rows:?}");
}

#[test]
fn fresh_screen_clears_the_store() {
    let mut h = H43::new(80, 24);
    h.event(&Event::CommandList { commands: vec![CommandInfo::new("new", "Start a new session")] });
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    h.event(&tool("c1", Role::Worker, Some("T1"), "edit", "src/old_one.rs"));
    h.event(&finished("c1", ToolStatus::Ok, None));
    assert!(h.state.store.plain(80).iter().any(|r| r.contains("src/old_one.rs")), "the old line is in the store");
    for c in "/new".chars() {
        h.key(key(KeyCode::Char(c)));
    }
    let ops = h.key(key(KeyCode::Enter));
    assert_eq!(ops, vec![Op::SlashCommand { name: "new".into(), args: String::new() }]);
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    h.event(&tool("c2", Role::Worker, Some("T1"), "edit", "src/fresh_one.rs"));
    h.event(&finished("c2", ToolStatus::Ok, None));
    let rows = h.state.store.plain(80);
    assert!(rows.iter().any(|r| r.contains("src/fresh_one.rs")), "what follows is in the store: {rows:?}");
    assert!(!rows.iter().any(|r| r.contains("src/old_one.rs") || r.contains("/new")), "what came before is gone: {rows:?}");
}

#[test]
fn exit_prints_the_whole_transcript_after_leaving() {
    let mut h = H43::new(80, 24);
    play(&mut h);
    let rows = h.state.store.plain(80);
    let mut out = Vec::new();
    finish_to(&mut out, &mut h.state.store, Size::new(80, 24), false).unwrap();
    let leave = position(&out, alt::LEAVE).expect("the alternate screen is left");
    let first = position(&out, b"plan  4 tasks").expect("a transcript row is printed");
    assert!(leave < first, "the screen is left before the first transcript row");
    let text = String::from_utf8(out).unwrap();
    let mut at = leave;
    for row in rows.iter().filter(|r| !r.is_empty()) {
        let found = text[at..].find(row.as_str()).unwrap_or_else(|| panic!("{row:?} is missing or out of order after the leave"));
        at += found + row.len();
    }
}
