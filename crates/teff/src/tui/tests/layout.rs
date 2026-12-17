//! Layout (unit 08; ADR 0035, ADR 0036 rules 1 and 4, ADR 0039): the launch clear, the header on
//! row 1, the top-aligned stream, the 60x15 floor and the compact density, through the byte-stream
//! harness of `vt.rs`.

use std::io::Write;

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use teff_core::protocol::{CommandInfo, Event, MenuKey, MenuRow, Op, PermissionMode, channel};
use tokio::sync::mpsc;

use super::vt::{Rig, Vt, assert_fits, assert_no_erase_all, assert_pinned, expected, has, input_box, numbered, transcript};
use super::*;
use crate::tui::app::App;
use crate::tui::term::{self, LAUNCH_ERASE, SYNC_BEGIN};
use crate::tui::view::{self, Density, floor};
use crate::tui::welcome::{self, LOGO, Welcome};
use crate::tui::{Screen, ShellInfo, drive};

const ED2: &[u8] = b"\x1b[2J";
const ED3: &[u8] = b"\x1b[3J";

fn shell() -> ShellInfo {
    super::vt::info()
}

fn count(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

/// Text that was on the terminal before teff started: `n` lines, the oldest scrolled away.
fn old_output(vt: &Vt, n: usize) {
    let mut out = vt.clone();
    for i in 0..n {
        write!(out, "old {i:02}\r\n").unwrap();
    }
}

fn welcome_info() -> Welcome {
    Welcome {
        version: "0.3.1".into(),
        model: Some("anthropic/sonnet-5-5:thinking".into()),
        effort: Some("high".into()),
        cwd: "~/shop-api".into(),
        git: None,
    }
}

/// A rig whose app printed the welcome box at `SessionStarted`, like the loop does.
fn with_header(width: u16, height: u16) -> Rig {
    let mut rig = Rig::new(width, height);
    let mut app = App::new(&shell());
    app.set_welcome(Some(welcome_info()));
    app.set_width(width);
    let lines = app.on_event(&started("p", None, PermissionMode::Manual));
    rig.app = app;
    rig.insert(&lines);
    rig
}

fn command(name: &str) -> CommandInfo {
    CommandInfo { name: name.into(), summary: "x".into(), ..CommandInfo::default() }
}

/// The rows of the screen above the chrome (the stream area, whatever the popup does to it).
fn above_chrome(rows: &[String]) -> &[String] {
    &rows[..rows.len() - 4]
}

// ---- the launch clear ----

#[test]
fn launch_erases_the_scrollback_once_in_one_write_before_the_first_frame() {
    for (w, h) in [(80, 24), (120, 40)] {
        let label = format!("{w}x{h}");
        let vt = Vt::new(w, h);
        old_output(&vt, usize::from(h) + 10);
        let before = vt.writes().len();
        assert!(term::erase_for_launch(&mut vt.clone(), true, true, true).unwrap(), "{label}");
        let mut rig = Rig::on(vt.clone(), w, h);
        rig.draw();
        let writes = vt.writes();
        assert_eq!(writes[before], LAUNCH_ERASE, "{label}: erase scrollback, home, erase below, in one write");
        assert_eq!(LAUNCH_ERASE, b"\x1b[3J\x1b[H\x1b[J");
        let first_frame = writes.iter().position(|w| has(w, SYNC_BEGIN)).expect("a frame");
        assert!(before < first_frame, "{label}: the erase comes before the first frame");
        let stream = vt.stream();
        assert_eq!(count(&stream, ED3), 1, "{label}: the scrollback is erased once");
        assert!(!has(&stream, ED2), "{label}: never an erase-all");
        assert!(!rig.rows().iter().any(|r| r.starts_with("old ")), "{label}: the old screen is gone: {:?}", rig.rows());
    }
}

#[test]
fn launch_writes_nothing_unless_both_keys_ask_and_the_terminal_takes_escapes() {
    for (clear_on_start, clear_scrollback, ansi) in [(true, false, true), (false, true, true), (false, false, true), (true, true, false)] {
        let vt = Vt::new(80, 24);
        let wrote = term::erase_for_launch(&mut vt.clone(), clear_on_start, clear_scrollback, ansi).unwrap();
        assert!(!wrote, "{clear_on_start} {clear_scrollback} {ansi}");
        assert!(vt.writes().is_empty(), "{clear_on_start} {clear_scrollback} {ansi}: no bytes");
    }
}

#[test]
fn without_clear_scrollback_the_visible_screen_is_cleared_and_the_history_stays() {
    let (w, h) = (80, 24);
    let vt = Vt::new(w, h);
    old_output(&vt, usize::from(h) + 10);
    assert!(!term::erase_for_launch(&mut vt.clone(), true, false, true).unwrap());
    let mut rig = Rig::on(vt.clone(), w, h);
    // what the loop does when `clear_on_start` is true: the visible screen only
    rig.screen.clear_screen().unwrap();
    rig.draw();
    assert!(!rig.rows().iter().any(|r| r.starts_with("old ")), "the visible screen is clear: {:?}", rig.rows());
    let scrollback = vt.scrollback();
    assert!(scrollback.iter().any(|r| r == "old 00"), "the earlier history is still there: {scrollback:?}");
    assert!(!has(&vt.stream(), ED3), "no scrollback erase");
    assert!(!has(&vt.stream(), ED2), "no erase-all");
}

#[test]
fn new_clear_and_a_resize_never_write_the_scrollback_erase_and_the_header_returns_to_row_one() {
    let (w, h) = (100, 30);
    let mut rig = with_header(w, h);
    rig.app.on_event(&Event::CommandList { commands: vec![command("new"), command("clear")] });
    rig.insert(&numbered(0, 60));
    rig.draw();
    let history = rig.vt.scrollback();
    assert!(!history.is_empty());

    // /new and /clear: the loop clears the visible screen (never the scrollback), then prints the new box
    for cmd in ["/new", "/clear"] {
        rig.app.submit(cmd.into());
        rig.app.set_width(w);
        let lines = rig.app.on_event(&started("p", None, PermissionMode::Manual));
        assert!(rig.app.take_fresh_screen(), "{cmd}");
        rig.screen.clear_screen().unwrap();
        rig.insert(&lines);
        rig.draw();
        let rows = rig.rows();
        assert!(rows[0].starts_with('╭') && rows[0].ends_with('╮'), "{cmd}: the header is on row 1: {rows:?}");
        assert_eq!(rig.vt.scrollback(), history, "{cmd}: the scrollback is untouched");
        assert!(!rows.iter().any(|r| r.starts_with("row ")), "{cmd}: the old rows left the screen: {rows:?}");
    }
    // a resize and a rebuild
    for (w2, h2) in [(80, 24), (140, 40), (100, 30)] {
        rig.resize(w2, h2);
        rig.draw();
        rig.refresh();
        rig.draw();
    }
    assert!(!has(&rig.vt.stream(), ED3), "no scrollback erase after launch");
    assert_no_erase_all(&rig.vt, "after /new, /clear and resizes");
}

// ---- the header ----

#[test]
fn the_header_is_on_row_one_and_spans_the_whole_width() {
    for w in [100u16, 120, 160] {
        let label = format!("{w} columns");
        let mut rig = with_header(w, 30);
        rig.draw();
        let rows = rig.rows();
        let width = usize::from(w);
        assert!(rows[0].starts_with('╭') && rows[0].ends_with('╮'), "{label}: {rows:?}");
        assert!(rows[7].starts_with('╰') && rows[7].ends_with('╯'), "{label}: {rows:?}");
        assert!(rows[..8].iter().all(|r| r.chars().count() == width), "{label}: every box row is the full width: {rows:?}");
        assert!(rows[2].contains("Teff v0.3.1"), "{label}: {rows:?}");
        assert!(above_chrome(&rows)[8..].iter().all(String::is_empty), "{label}: nothing but the box above the input: {rows:?}");
        assert_fits(&rig.vt, &label);
    }
}

#[test]
fn the_header_keeps_its_stacked_and_plain_forms() {
    let stacked = texts(&welcome::lines(&welcome_info(), 40));
    assert!(stacked[0].starts_with('╭') && stacked[0].chars().count() == 40, "{stacked:?}");
    let logo = stacked.iter().position(|r| r.contains(LOGO[0])).expect("the logo");
    let title = stacked.iter().position(|r| r.contains("Teff")).expect("the title");
    assert!(title > logo + 3, "the text is under the logo: {stacked:?}");
    let plain = texts(&welcome::lines(&welcome_info(), 12));
    assert!(!plain[0].contains('╭') && plain.iter().all(|r| r.chars().count() <= 12), "{plain:?}");
}

// ---- the stream ----

#[test]
fn the_stream_rows_sit_on_the_first_rows_with_the_gap_above_the_popup_and_the_input() {
    for (w, h) in [(80, 24), (120, 40)] {
        let label = format!("{w}x{h}");
        let mut rig = Rig::new(w, h);
        rig.app.on_event(&Event::CommandList { commands: ["help", "clear", "model", "new"].map(command).to_vec() });
        rig.insert(&numbered(0, 3));
        rig.draw();
        let rows = rig.rows();
        assert_eq!(rows[..3], expected(3), "{label}: rows 1 to 3");
        assert!(above_chrome(&rows)[3..].iter().all(String::is_empty), "{label}: the gap sits between the stream and the input: {rows:?}");
        assert_pinned(&rows, w, &label);

        rig.app.input.insert_str("/");
        rig.draw();
        let open = rig.rows();
        let last = usize::from(h);
        assert_eq!(open[..3], expected(3), "{label}: the stream stays on rows 1 to 3 with the list open: {open:?}");
        assert!(open[3].is_empty(), "{label}: the gap is above the popup: {open:?}");
        assert!(open[last - 5].contains("matches"), "{label}: the popup's hint row sits directly above the input: {open:?}");
        assert!(open[last - 6].contains('/'), "{label}: the popup rows sit on the hint: {open:?}");
        assert!(open[last - 4].starts_with('╭'), "{label}: {open:?}");
    }
}

#[test]
fn overflow_reaches_the_scrollback_once_and_in_order_once_the_area_is_full() {
    for (w, h) in [(60, 15), (99, 29), (100, 30)] {
        let label = format!("{w}x{h}");
        let mut rig = Rig::new(w, h);
        let mut sent = 0;
        for (i, n) in [2, 5, 9, 30, 4, 50].into_iter().enumerate() {
            rig.insert(&numbered(sent, sent + n));
            sent += n;
            if i % 2 == 1 {
                rig.draw();
            }
        }
        rig.draw();
        let rows = rig.rows();
        assert_eq!(transcript(&rig.vt), expected(sent), "{label}");
        assert_pinned(&rows, w, &label);
        let room = usize::from(h) - 4;
        assert!(rows[..room].iter().all(|r| r.starts_with("row ")), "{label}: the stream area is full from row 1: {rows:?}");
        assert_eq!(rows[room - 1], format!("row {:03}", sent - 1), "{label}");
        assert_fits(&rig.vt, &label);
        assert_no_erase_all(&rig.vt, &label);
    }
}

#[test]
fn the_input_and_the_mode_line_are_on_the_last_rows_from_the_floor_up() {
    for (w, h) in [(60, 15), (80, 24), (99, 29), (100, 30), (140, 40)] {
        let label = format!("{w}x{h}");
        for n in [0, 3, 80] {
            let mut rig = Rig::new(w, h);
            rig.insert(&numbered(0, n));
            rig.draw();
            let rows = rig.rows();
            assert_eq!(rows.len(), usize::from(h), "{label}");
            assert_pinned(&rows, w, &format!("{label}, {n} rows"));
            assert_fits(&rig.vt, &label);
            assert_no_erase_all(&rig.vt, &label);
        }
    }
}

// ---- the floor ----

#[test]
fn the_floor_and_the_density_follow_the_stated_sizes() {
    for (w, h) in [(59, 30), (80, 14), (52, 12), (0, 0), (60, 14), (59, 15)] {
        assert_eq!(floor(w, h), Some(format!("Terminal too small: {w}x{h}, needs 60x15")), "{w}x{h}");
    }
    for (w, h) in [(60, 15), (80, 24), (200, 60)] {
        assert_eq!(floor(w, h), None, "{w}x{h}");
    }
    assert_eq!(Density::of(100, 30), Density::Comfortable);
    assert_eq!(Density::of(200, 60), Density::Comfortable);
    for (w, h) in [(99, 30), (100, 29), (60, 15), (99, 29)] {
        assert_eq!(Density::of(w, h), Density::Compact, "{w}x{h}");
    }
    assert_eq!(view::MIN_WIDTH, 60);
    assert_eq!(view::MIN_ROWS, 15);
}

#[test]
fn below_the_floor_only_the_size_notice_and_the_quit_hint_are_drawn() {
    for (w, h) in [(59, 30), (80, 14), (52, 12)] {
        let label = format!("{w}x{h}");
        let mut rig = Rig::new(w, h);
        rig.app.input.insert_str("typed");
        rig.insert(&numbered(0, 30));
        rig.draw();
        let rows = rig.rows();
        assert_eq!(rows[0], format!("Terminal too small: {w}x{h}, needs 60x15"), "{label}: {rows:?}");
        assert_eq!(rows[1], "Ctrl+C quits", "{label}: {rows:?}");
        assert!(rows[2..].iter().all(String::is_empty), "{label}: no input and no stream: {rows:?}");
        assert_fits(&rig.vt, &label);
        assert_no_erase_all(&rig.vt, &label);

        // a resize back to a usable size draws the whole frame again: every row once, the typed text kept
        rig.resize(80, 24);
        rig.draw();
        let rows = rig.rows();
        let last = rows.len();
        assert!(rows[last - 4].starts_with('╭') && rows[last - 1].starts_with(" ● manual"), "{label}: {rows:?}");
        assert!(rows[last - 3].starts_with("│ › typed"), "{label}: typing was not lost: {rows:?}");
        assert_eq!(transcript(&rig.vt), expected(30), "{label}: every transcript row once");
        assert_fits(&rig.vt, &label);
        assert_no_erase_all(&rig.vt, &label);
    }
}

#[test]
fn a_shrink_below_the_floor_and_back_keeps_every_row_once() {
    let mut rig = Rig::new(100, 30);
    // the rows fit the stream area: the terminal may pull earlier scrollback back into view when it
    // grows (and the rebuild erases that), so the rows under test are the ones the screen holds
    rig.insert(&numbered(0, 20));
    rig.draw();
    for (w, h) in [(50, 30), (100, 12), (100, 30)] {
        rig.resize(w, h);
        rig.draw();
        assert_fits(&rig.vt, &format!("{w}x{h}"));
    }
    let rows = rig.rows();
    assert_pinned(&rows, 100, "back at 100x30");
    assert_eq!(rows[..20], expected(20), "the rows are back, on the first rows");
    assert_eq!(transcript(&rig.vt), expected(20));
    assert_no_erase_all(&rig.vt, "shrink and back");
}

#[tokio::test(flavor = "current_thread")]
async fn ctrl_c_still_quits_through_the_loop_under_the_notice() {
    let (front, engine) = channel(64);
    let (keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut screen = Screen::new(TestBackend::new(52, 12)).unwrap();
    let ctrl_c = CtEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    keys_tx.send(ctrl_c.clone()).unwrap();
    keys_tx.send(ctrl_c).unwrap();
    let mut ops = engine.ops;
    let events = engine.events;
    let task = async {
        assert_eq!(ops.recv().await, Some(Op::Shutdown));
        events.send(Event::SessionEnded).await.unwrap();
    };
    let (result, ()) = tokio::join!(drive(&mut screen, front, shell(), keys), task);
    result.unwrap();
    let rows = screen_rows(&screen.backend());
    assert_eq!(rows[0], "Terminal too small: 52x12, needs 60x15", "{rows:?}");
}

// ---- the compact density ----

#[test]
fn a_compact_terminal_caps_the_slash_list_at_six_rows_and_a_comfortable_one_does_not() {
    for (w, h, comfortable) in [(60, 15, false), (80, 24, false), (99, 29, false), (100, 30, true)] {
        let label = format!("{w}x{h}");
        let mut rig = Rig::new(w, h);
        let commands = (0..20).map(|i| command(&format!("cmd{i:02}"))).collect();
        rig.app.on_event(&Event::CommandList { commands });
        rig.app.input.insert_str("/");
        rig.draw();
        let rows = rig.rows();
        // nothing is in the stream, so every row above the input is the list (the `+N more` row of unit 02 included)
        let listed = above_chrome(&rows).iter().filter(|r| !r.is_empty()).count();
        if comfortable {
            assert!(listed > 6, "{label}: {rows:?}");
        } else {
            assert!((1..=6).contains(&listed), "{label}: at most 6 rows, header and more-row included: {rows:?}");
        }
        assert_pinned_chrome(&rows, w, &label);
        assert_fits(&rig.vt, &label);
    }
}

/// The input box and the mode line are the last rows (the box may hold typed text).
fn assert_pinned_chrome(rows: &[String], width: u16, label: &str) {
    let last = rows.len();
    assert!(rows[last - 4].starts_with('╭') && rows[last - 2].starts_with('╰'), "{label}: {rows:?}");
    assert_eq!(rows[last - 4].chars().count(), usize::from(width), "{label}");
    assert!(rows[last - 1].starts_with(" ● manual"), "{label}: {rows:?}");
}

fn long_menu(n: usize) -> Event {
    Event::Menu {
        menu: "config".into(),
        title: "Config".into(),
        columns: vec!["key".into(), "value".into(), "source".into()],
        rows: (0..n).map(|i| row(&format!("k{i}"), &[&format!("key{i}"), "v", "default"])).collect::<Vec<MenuRow>>(),
        keys: vec![MenuKey { key: "esc".into(), label: "close".into(), prompt: None }],
        footer: Some("3 settings".into()),
        selected: None,
        search: None,
        empty: None,
        tabs: vec![],
        tab: 0,
    }
}

#[test]
fn a_menu_keeps_its_title_header_footer_and_legend_and_shows_what_fits() {
    // (columns, rows, lines the menu gets: the room above the input, at most the 14 of a comfortable one)
    for (w, h, lines) in [(60, 15, 10), (70, 20, 14), (80, 24, 14), (99, 29, 14), (100, 30, 14)] {
        let label = format!("{w}x{h}");
        let mut rig = Rig::new(w, h);
        rig.app.on_event(&long_menu(40));
        rig.draw();
        let rows = rig.rows();
        let last = usize::from(h);
        let top = last - 4 - lines;
        assert_eq!(rows[top], "Config", "{label}: the title: {rows:?}");
        assert!(rows[top + 1].ends_with("source"), "{label}: the column header: {rows:?}");
        let data = lines - 4;
        assert!(rows[top + 2..top + 2 + data].iter().all(|r| r.starts_with(" key")), "{label}: {data} data rows: {rows:?}");
        assert!(rows[last - 6].starts_with("3 settings") && rows[last - 6].ends_with(&format!("{} more", 40 - data)), "{label}: the footer counts the cut rows: {rows:?}");
        assert_eq!(rows[last - 5], "[esc] close", "{label}: the key legend: {rows:?}");
        assert_pinned_chrome(&rows, w, &label);
        assert_fits(&rig.vt, &label);
    }
}

#[test]
fn the_input_shows_three_text_rows_below_24_rows_and_six_from_24() {
    for (h, text_rows) in [(15u16, 3usize), (23, 3), (24, 6), (40, 6)] {
        let label = format!("80x{h}");
        let mut rig = Rig::new(80, h);
        for _ in 0..10 {
            rig.app.input.newline();
        }
        rig.draw();
        let rows = rig.rows();
        let top = rows.iter().position(|r| r.starts_with('╭')).expect("the input box");
        // the frame's top border, the text rows, its bottom border, the mode line
        assert_eq!(rows.len() - top - 3, text_rows, "{label}: {rows:?}");
        assert!(rows[rows.len() - 1].starts_with(" ● manual"), "{label}");
        assert_fits(&rig.vt, &label);
    }
    // an empty input keeps its one text row at the floor
    let mut rig = Rig::new(60, 15);
    rig.draw();
    assert_eq!(rig.rows()[11..14], input_box(60));
}
