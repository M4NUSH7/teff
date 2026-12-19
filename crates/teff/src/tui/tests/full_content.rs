//! Full-frame twins of the inline content tests, run at the four sizes of `WIDTHS`.

use std::path::PathBuf;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Rect, Size};
use serde_json::json;
use tempfile::TempDir;
use teff_core::facts::codec::to_blocks;
use teff_core::protocol::{
    AgentId, CommandInfo, CommandKind, Event, Op, OrchestratorInfo, OrchestratorState,
    PermissionMode, Role, SessionId, TextKind,
};
use teff_provider::Part;
use teff_store::Db;
use teff_store::rows::{self, Message, Session, ToolCall};

use super::context_grid::report;
use super::h43::{H43, WIDTHS};
use super::vt::has;
use super::{frame_time, key, plain_key, row as menu_row, sample_events, started, text as text_event};
use crate::tui::block::Keyed;
use crate::tui::blocks::GUTTER;
use crate::tui::dialog::Dialog;
use crate::tui::full::finish_to;
use crate::tui::replay;
use crate::tui::term::{SYNC_BEGIN, SYNC_END};
use crate::tui::welcome::Welcome;
use crate::tui::{alt, frame, space};

/// The transcript column of the frame at the size the screen holds.
fn cols(screen: &H43) -> u16 {
    let (width, rows) = screen.size();
    let area = Rect::new(0, 0, width, rows);
    frame::geometry(area).map_or(width, |g| g.body.width)
}

/// Columns of the outer margin on the left at the size the screen holds.
fn left(screen: &H43) -> usize {
    let (width, rows) = screen.size();
    frame::geometry(Rect::new(0, 0, width, rows)).map_or(0, |g| usize::from(g.body.x))
}

/// The rows from the top of the transcript to the end of the agent rows: no margin, no prompt, no foot row.
fn body(screen: &H43) -> Vec<String> {
    let (width, rows) = screen.size();
    let all = screen.rows();
    let Some(g) = frame::geometry(Rect::new(0, 0, width, rows)) else {
        return all;
    };
    let bottom = frame::bottom_height(&screen.app, &screen.state.activity, g.body.width, rows);
    let (_, laid) = frame::arrange(&screen.app, g.body, bottom, false, frame_time());
    all[usize::from(laid.transcript.y)..usize::from(laid.agents.bottom())].to_vec()
}

/// The transcript column of every body row, trailing spaces trimmed.
fn stream(screen: &H43) -> Vec<String> {
    let width = usize::from(cols(screen));
    let skip = left(screen);
    body(screen)
        .into_iter()
        .map(|row| row.chars().skip(skip).take(width).collect::<String>().trim_end().to_owned())
        .collect()
}

/// The transcript column of every body row without the gutter the markers stand in.
fn plain(screen: &H43) -> Vec<String> {
    stream(screen).into_iter().map(|row| row.chars().skip(usize::from(GUTTER)).collect()).collect()
}

/// Every word of the rows, in order.
fn words(rows: &[String]) -> Vec<String> {
    rows.iter().flat_map(|row| row.split_whitespace().map(str::to_owned)).collect()
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn typed(screen: &mut H43, text: &str) {
    for c in text.chars() {
        screen.key(key(KeyCode::Char(c)));
    }
}

/// One markdown block per row: `count` findings of `row NNN`.
fn feed_rows(screen: &mut H43, count: usize) {
    for i in 0..count {
        screen.event(&text_event(TextKind::Finding, &format!("row {i:03}"), true));
    }
}

fn welcome() -> Welcome {
    Welcome {
        version: "0.3.1".into(),
        model: Some("provider/model-x".into()),
        effort: None,
        cwd: "/work/shop-api".into(),
        git: None,
    }
}

fn primaries() -> Vec<CommandInfo> {
    vec![
        CommandInfo::new("model", "Choose the model"),
        CommandInfo::new("help", "Show the commands"),
        CommandInfo::new("new", "Start a fresh session"),
        CommandInfo::new("context", "Show what the context holds"),
    ]
}

/// The visible primaries, one hidden alias and one child: the palette lists only the first two.
fn catalogue() -> Vec<CommandInfo> {
    vec![
        CommandInfo::new("model", "Choose the model"),
        CommandInfo::new("help", "Show the commands"),
        CommandInfo { hidden: true, canonical: Some("model".into()), ..CommandInfo::new("oldname", "Old alias") },
        CommandInfo { kind: CommandKind::Child, parent: Some("model".into()), ..CommandInfo::new("set", "Set the model") },
    ]
}

fn config_menu() -> Event {
    Event::Menu {
        menu: "config".into(),
        title: "Config".into(),
        columns: vec!["key".into(), "value".into(), "source".into()],
        rows: vec![
            menu_row("context.compact_at", &["context.compact_at", "0.6", "default"]),
            menu_row("general.output_style", &["general.output_style", "efficient", "default"]),
            menu_row("subagents.max", &["subagents.max", "3", "global"]),
        ],
        keys: vec![plain_key("e", "edit"), plain_key("space", "toggle"), plain_key("esc", "close")],
        footer: Some("edits go to the global file".into()),
        selected: None,
        search: None,
        empty: None,
        tabs: vec![],
        tab: 0,
    }
}

fn stacked_diff() -> Event {
    Event::Diff {
        path: "src/auth/refresh.ts".into(),
        old: "const t = sign(user)\nreturn { token: t }\n}".into(),
        new: "const t = sign(user)\nreturn { token: t, refresh: r }\n}".into(),
    }
}

fn orchestrator(n: u32) -> OrchestratorInfo {
    OrchestratorInfo {
        agent: AgentId::from(format!("orchestrator-{n}").as_str()),
        n,
        session: SessionId::from(format!("s{n}").as_str()),
        state: OrchestratorState::Working,
        started: "2026-01-01T00:00:00Z".into(),
        stopped: None,
        expires: None,
    }
}

fn position(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn count(hay: &[u8], needle: &[u8]) -> usize {
    hay.windows(needle.len()).filter(|w| *w == needle).count()
}

#[test]
fn markdown_message_reflows_on_resize() {
    let src = "alpha one beta two gamma three delta four epsilon five zeta six eta seven theta eight\n\nsecond paragraph with the refresh path in it\n\n- first item\n- second item\n- third item";
    let want: Vec<String> = src.split_whitespace().map(str::to_owned).collect();
    let paragraphs = |rows: &[String]| {
        rows.iter()
            .filter(|row| ["alpha", "epsilon", "theta"].iter().any(|w| row.contains(*w)))
            .count()
    };
    let mut screen = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    screen.event(&text_event(TextKind::Finding, src, true));
    screen.draw();
    assert_eq!(words(&stream(&screen)), want, "the message wraps word for word at 60 columns");
    assert_eq!(paragraphs(&stream(&screen)), 2, "the first paragraph needs two rows at 60 columns");
    for (width, rows) in WIDTHS {
        screen.resize(width, rows);
        screen.draw();
        let shown = stream(&screen);
        let width = usize::from(cols(&screen));
        assert_eq!(words(&shown), want, "{width}x{rows}: every word still wraps inside the width");
        for row in &shown {
            assert!(row.chars().count() <= width, "{width}x{rows}: {row:?} passes the column");
        }
    }
    let mut fresh = H43::new(WIDTHS[3].0, WIDTHS[3].1);
    fresh.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    fresh.event(&text_event(TextKind::Finding, src, true));
    fresh.draw();
    assert_eq!(paragraphs(&stream(&fresh)), 1, "the first paragraph is one row at 200 columns");
}

#[test]
fn code_fence_header_follows_the_width() {
    let src = "```rust src/auth/refresh.rs\nfn f() {}\n```\n";
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&text_event(TextKind::Finding, src, true));
        screen.draw();
        let header = stream(&screen)
            .into_iter()
            .find(|row| row.contains("src/auth/refresh.rs"))
            .expect("the fence header");
        assert!(header.ends_with("rust"), "{width}x{rows}: the language at the right edge: {header:?}");
        // 3 columns stay free at the right, and a row is never wider than the text column allows
        let want = usize::from(cols(&screen) - space::GAP_R).min(usize::from(space::TEXT + space::PROSE));
        assert_eq!(header.chars().count(), want, "{width}x{rows}: the header is the width");
    }
    let mut screen = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    screen.event(&text_event(TextKind::Finding, src, true));
    screen.draw();
    screen.resize(WIDTHS[3].0, WIDTHS[3].1);
    screen.draw();
    let header = stream(&screen)
        .into_iter()
        .find(|row| row.contains("src/auth/refresh.rs"))
        .expect("the fence header after the resize");
    assert!(header.ends_with("rust"), "the language follows the resize: {header:?}");
    let want = usize::from(cols(&screen) - space::GAP_R).min(usize::from(space::TEXT + space::PROSE));
    assert_eq!(header.chars().count(), want, "the header follows the resize");
}

#[test]
fn stacked_diff_restacks_on_resize() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&stacked_diff());
        screen.draw();
        let shown = stream(&screen);
        let removed = shown
            .iter()
            .position(|row| row.contains("- return { token: t }"))
            .unwrap_or_else(|| panic!("{width}x{rows}: the old line: {shown:?}"));
        let added = shown
            .iter()
            .position(|row| row.contains("+ return { token: t, refresh: r }"))
            .unwrap_or_else(|| panic!("{width}x{rows}: the new line: {shown:?}"));
        assert!(removed < added, "{width}x{rows}: the old line sits above the new one");
        assert!(!shown[removed].contains("refresh"), "{width}x{rows}: the old line is not beside the new one");
        let column = usize::from(cols(&screen));
        for row in &shown {
            assert!(row.chars().count() <= column, "{width}x{rows}: {row:?} passes the column");
        }
    }
    let mut moved = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    moved.event(&stacked_diff());
    moved.draw();
    moved.resize(WIDTHS[3].0, WIDTHS[3].1);
    moved.draw();
    let mut fresh = H43::new(WIDTHS[3].0, WIDTHS[3].1);
    fresh.event(&stacked_diff());
    fresh.draw();
    assert_eq!(stream(&moved), stream(&fresh), "the diff restacks as a fresh draw at 200 columns");
}

#[test]
fn shell_run_rule_spans_the_width_after_resize() {
    let run = "! echo hi\nexit 0\nhi\n";
    // the block draws a panel with a bar in its first column; the rule belongs to the inline rows
    let panel = |screen: &H43| {
        let shown = stream(screen);
        let at = shown.iter().position(|row| row.starts_with("\u{2503}  ! echo hi")).expect("the shell panel");
        let mut rows = vec!["\u{2503}  ! echo hi".to_owned()];
        let body = shown[at + 1..].iter().take_while(|row| row.starts_with('\u{2503}'));
        rows.extend(body.filter(|row| row.trim() != "\u{2503}" && row.as_str() != "\u{2503}  exit 0").cloned());
        rows
    };
    let want = ["\u{2503}  ! echo hi", "\u{2503}  hi"];
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&text_event(TextKind::Shell, run, true));
        screen.draw();
        assert_eq!(panel(&screen), want, "{width}x{rows}: the panel rows");
    }
    let mut screen = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    screen.event(&text_event(TextKind::Shell, run, true));
    screen.draw();
    for (width, rows) in [WIDTHS[2], WIDTHS[3]] {
        screen.resize(width, rows);
        screen.draw();
        assert_eq!(panel(&screen), want, "after a resize to {width}x{rows}");
    }
}

#[test]
fn masked_shell_keeps_the_hidden_label() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&text_event(TextKind::ShellMasked, "! echo x\nexit 0\nx\n", true));
        screen.draw();
        let shown = plain(&screen);
        assert!(shown.iter().any(|row| row.starts_with("! echo x")), "{width}x{rows}: the command: {shown:?}");
        assert!(shown.iter().any(|row| row == "hidden from agent"), "{width}x{rows}: the label: {shown:?}");
        let column = usize::from(cols(&screen));
        for row in &stream(&screen) {
            assert!(row.chars().count() <= column, "{width}x{rows}: {row:?} passes the column");
        }
    }
}

#[test]
fn welcome_is_one_frame_at_every_width() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.app.full = true;
        screen.app.set_welcome(Some(welcome()));
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.draw();
        let corners = |c: char| stream(&screen).iter().map(|row| row.matches(c).count()).sum::<usize>();
        assert_eq!((corners('\u{256d}'), corners('\u{2570}')), (0, 0), "{width}x{rows}: no box, the welcome block has no rows");
    }
    let mut screen = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    screen.app.full = true;
    screen.app.set_welcome(Some(welcome()));
    screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    screen.draw();
    for (width, rows) in WIDTHS {
        screen.resize(width, rows);
        screen.draw();
        let corners = |c: char| stream(&screen).iter().map(|row| row.matches(c).count()).sum::<usize>();
        assert_eq!((corners('\u{256d}'), corners('\u{2570}')), (0, 0), "after a resize to {width}x{rows}");
    }
}

#[test]
fn context_grid_keeps_one_hundred_cells() {
    // the bar is one unbroken run of full cells: the longest run of each row that has one
    let bars = |screen: &H43| -> Vec<usize> {
        let wide = screen.rows().into_iter().map(|row| {
            let (mut best, mut run) = (0, 0);
            for c in row.chars().skip(left(screen)) {
                run = if c == '\u{2588}' { run + 1 } else { 0 };
                best = best.max(run);
            }
            best
        });
        wide.filter(|n| *n >= 10).collect()
    };
    let one_bar = |screen: &H43, what: &str| {
        let grid = bars(screen);
        assert_eq!(grid.len(), 1, "{what}: one bar row: {grid:?}");
        assert!((20..=usize::from(cols(screen))).contains(&grid[0]), "{what}: the bar fills its width: {grid:?}");
        let squares = screen.rows().iter().any(|row| row.contains(['\u{25a1}', '\u{22a0}']));
        assert!(!squares, "{what}: no grid of squares is left");
    };
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&Event::ContextReport { report: report() });
        screen.draw();
        screen.key(KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL));
        screen.draw();
        one_bar(&screen, &format!("{width}x{rows}"));
    }
    let mut screen = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    screen.event(&Event::ContextReport { report: report() });
    screen.draw();
    for (width, rows) in [WIDTHS[1], WIDTHS[2], WIDTHS[3]] {
        screen.resize(width, rows);
        screen.draw();
        screen.key(KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL));
        screen.draw();
        one_bar(&screen, &format!("after a resize to {width}x{rows}"));
    }
}

#[test]
fn slash_list_fits_at_four_widths() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&Event::CommandList { commands: primaries() });
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        typed(&mut screen, "/");
        screen.draw();
        let shown = stream(&screen);
        for name in ["model", "help", "new", "context"] {
            let label = format!("/{name}");
            assert!(
                shown.iter().any(|row| row.contains(label.as_str())),
                "{width}x{rows}: /{name} is above the prompt: {shown:?}"
            );
        }
        let column = usize::from(cols(&screen));
        for row in &shown {
            assert!(row.chars().count() <= column, "{width}x{rows}: {row:?} passes the column");
        }
    }
}

#[test]
fn skills_show_only_after_three_characters() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&Event::CommandList {
            commands: vec![
                CommandInfo::new("skills", "Show and hide skills"),
                CommandInfo { kind: CommandKind::Skill, ..CommandInfo::new("deploy", "Deploy the app") },
            ],
        });
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        typed(&mut screen, "/de");
        screen.draw();
        assert!(
            !stream(&screen).iter().any(|row| row.contains("/deploy") || row.contains("/skills")),
            "{width}x{rows}: two characters show no skill"
        );
        typed(&mut screen, "p");
        screen.draw();
        let shown = stream(&screen);
        assert!(shown.iter().any(|row| row.contains("/skills")), "{width}x{rows}: three characters show the skills row: {shown:?}");
        assert!(!shown.iter().any(|row| row.contains("/deploy")), "{width}x{rows}: a skill has no row of its own: {shown:?}");
    }
}

#[test]
fn menu_table_fits_at_four_widths() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.event(&config_menu());
        screen.draw();
        let shown = stream(&screen);
        // the overlay: the title at the left and `esc` at the right of one row
        assert!(shown.iter().any(|row| row.trim().starts_with("Config") && row.trim().ends_with("esc")), "{width}x{rows}: the title: {shown:?}");
        // the name is whole, or cut with an ellipsis where the room is short (60 columns); it is never cut without one
        let data = shown.iter().find(|row| row.contains("context.compact") && row.contains("default"));
        let data = data.unwrap_or_else(|| panic!("{width}x{rows}: a data row: {shown:?}"));
        let name = data[data.find("context.compact").unwrap_or(0)..].split_whitespace().next().unwrap_or("");
        let whole = name == "context.compact_at";
        let cut = name.ends_with('\u{2026}') && "context.compact_at".starts_with(name.trim_end_matches('\u{2026}'));
        assert!(whole || (width < 80 && cut), "{width}x{rows}: the name: {name:?} in {data:?}");
        // the word before its key; the panel may reach over the prompt, so the whole screen is read
        let whole_screen: Vec<String> = screen.rows();
        assert!(
            whole_screen.iter().any(|row| row.contains("edit ctrl+e") && row.contains("toggle space")),
            "{width}x{rows}: the key legend: {whole_screen:?}"
        );
        assert!(
            // the prompt box may stand at the left of the same row
            whole_screen.iter().any(|row| row.trim_end().ends_with("edits go to the global file")),
            "{width}x{rows}: the footer: {shown:?}"
        );
        let column = usize::from(cols(&screen));
        for row in &shown {
            assert!(row.chars().count() <= column, "{width}x{rows}: {row:?} passes the column");
        }
    }
}

#[test]
fn palette_opens_with_ctrl_p_and_closes_with_esc() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&Event::CommandList { commands: primaries() });
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.event(&text_event(TextKind::Finding, "the transcript behind the palette", true));
        screen.draw();
        let before = stream(&screen);
        screen.key(ctrl('p'));
        screen.draw();
        assert!(matches!(screen.state.dialogs.top(), Some(Dialog::Palette(_))), "{width}x{rows}: ctrl+p opens the palette");
        let open = stream(&screen);
        assert!(open.iter().any(|row| row.contains("Commands")), "{width}x{rows}: the box is on screen: {open:?}");
        let column = usize::from(cols(&screen));
        for row in &open {
            assert!(row.chars().count() <= column, "{width}x{rows}: {row:?} passes the column");
        }
        screen.key(key(KeyCode::Esc));
        screen.draw();
        assert!(screen.state.dialogs.is_empty(), "{width}x{rows}: Esc closes the palette");
        assert_eq!(stream(&screen), before, "{width}x{rows}: the rows come back as before");
    }
}

#[test]
fn palette_lists_the_primaries() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&Event::CommandList { commands: catalogue() });
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.key(ctrl('p'));
        let Some(Dialog::Palette(state)) = screen.state.dialogs.top() else {
            panic!("{width}x{rows}: the palette is open")
        };
        let labels: Vec<String> = state.rows.iter().map(|item| item.label.clone()).collect();
        assert_eq!(labels[..2].to_vec(), ["/model", "/help"], "{width}x{rows}: the visible primaries only, first");
        assert_eq!(
            labels[2..].to_vec(),
            ["Find in transcript", "Copy mode", "Scroll to top", "Scroll to bottom", "Cycle mode", "Open a terminal", "Activity"],
            "{width}x{rows}: then the seven screen actions"
        );
    }
}

#[test]
fn palette_enter_sends_the_command() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&Event::CommandList { commands: primaries() });
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.key(ctrl('p'));
        typed(&mut screen, "/mod");
        let ops = screen.key(key(KeyCode::Enter));
        assert_eq!(ops, vec![Op::SlashCommand { name: "model".into(), args: String::new() }], "{width}x{rows}");
        assert!(screen.state.dialogs.is_empty(), "{width}x{rows}: the palette closed after the run");
    }
}

#[test]
fn scroll_pin_survives_a_resize() {
    let mut screen = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    feed_rows(&mut screen, 400);
    screen.draw();
    // far enough up that the tallest screen of the list has rows to fill it under the pin
    for _ in 0..4 {
        screen.key(key(KeyCode::PageUp));
    }
    screen.draw();
    let Some((pinned, _)) = screen.state.scroll.top else {
        panic!("the page key pins the window")
    };
    let want = format!("row {pinned:03}");
    for (width, rows) in WIDTHS {
        screen.resize(width, rows);
        screen.draw();
        let Some((block, _)) = screen.state.scroll.top else {
            panic!("{width}x{rows}: the pin stays")
        };
        assert_eq!(block, pinned, "{width}x{rows}: the pin stays on its block");
        let shown = plain(&screen);
        assert_eq!(shown.first().map(String::as_str), Some(want.as_str()), "{width}x{rows}: the pinned block is the first row");
    }
}

#[test]
fn find_reaches_a_match_across_a_resize() {
    let mut screen = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    for i in 0..60 {
        let row = if matches!(i, 10 | 20 | 30) { format!("row {i:03} needle") } else { format!("row {i:03}") };
        screen.event(&text_event(TextKind::Finding, &row, true));
    }
    screen.draw();
    screen.key(ctrl('f'));
    typed(&mut screen, "needle");
    assert_eq!(screen.state.find.query, "needle");
    screen.draw();
    assert!(
        plain(&screen).iter().any(|row| row == "row 010 needle"),
        "the first match is on screen: {:?}",
        plain(&screen)
    );
    for (width, rows) in WIDTHS {
        screen.resize(width, rows);
        screen.draw();
        assert!(
            plain(&screen).iter().any(|row| row == "row 010 needle"),
            "{width}x{rows}: the match is still found: {:?}",
            plain(&screen)
        );
    }
}

#[test]
fn copy_mode_copies_the_rows_on_screen() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        feed_rows(&mut screen, 40);
        screen.draw();
        screen.key(ctrl('y'));
        assert!(screen.state.copy.is_open(), "{width}x{rows}: ctrl+y opens copy mode");
        screen.key(key(KeyCode::Char('v')));
        screen.key(key(KeyCode::Up));
        let at = screen.state.copy.cursor;
        let column = cols(&screen);
        let plain = screen.state.store.plain(column);
        let mut copied: Vec<String> = Vec::new();
        let mut clip = |text: &str| -> Result<(), String> {
            copied.push(text.to_owned());
            Ok(())
        };
        let keyed = screen.state.copy.on_key(
            key(KeyCode::Char('y')),
            &mut screen.state.store,
            column,
            rows,
            &mut screen.state.scroll,
            &mut clip,
        );
        assert_eq!(keyed, Keyed::Taken, "{width}x{rows}: copy mode takes the key");
        assert_eq!(copied.len(), 1, "{width}x{rows}: one clipboard write");
        let want = format!("{}\n{}", plain[at], plain[at + 1]);
        assert_eq!(copied[0], want, "{width}x{rows}: exactly the rows on screen");
    }
}

#[test]
fn agent_rows_and_strip_fit_the_width() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        for (agent, role) in [("worker-1", Role::Worker), ("reviewer-1", Role::Reviewer)] {
            screen.event(&Event::SubagentStarted { agent: AgentId::from(agent), role, task: None, session: None });
        }
        screen.event(&Event::Orchestrators {
            list: vec![orchestrator(1), orchestrator(2)],
            current: AgentId::from("orchestrator-1"),
        });
        screen.draw();
        let shown = plain(&screen);
        let agent_row = |label: &str| shown.iter().any(|row| row.starts_with(label) && row.contains("started"));
        assert!(agent_row("worker"), "{width}x{rows}: the worker row: {shown:?}");
        assert!(agent_row("review"), "{width}x{rows}: the reviewer row: {shown:?}");
        assert!(shown.iter().any(|row| row.contains("1 working O-S1")), "{width}x{rows}: the strip: {shown:?}");
        assert!(shown.iter().any(|row| row.contains("2 working O-S2")), "{width}x{rows}: the strip: {shown:?}");
        let column = usize::from(cols(&screen));
        for row in &stream(&screen) {
            assert!(row.chars().count() <= column, "{width}x{rows}: {row:?} passes the column");
        }
        for row in screen.rows() {
            assert!(row.chars().count() <= usize::from(width), "{width}x{rows}: {row:?} passes the screen");
        }
    }
}

#[test]
fn synchronized_output_wraps_every_frame() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.event(&text_event(TextKind::Finding, "a frame of text", true));
        let mut seen = screen.writes();
        screen.draw();
        for (width2, rows2) in WIDTHS {
            screen.resize(width2, rows2);
            screen.draw();
            let writes = screen.vt.writes();
            assert!(writes.len() > seen, "{width}x{rows} -> {width2}x{rows2}: the draw wrote a frame");
            for write in &writes[seen..] {
                assert!(
                    write.starts_with(SYNC_BEGIN) && write.ends_with(SYNC_END),
                    "{width}x{rows} -> {width2}x{rows2}: a write outside the sync pair: {write:?}"
                );
            }
            seen = writes.len();
        }
    }
}

/// A project folder holding a `teff.db` with the session `s1`.
struct Project {
    dir: TempDir,
    db: Db,
}

impl Project {
    fn new() -> Project {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("teff.db")).unwrap();
        db.write(|tx| {
            rows::insert_session(
                tx,
                &Session {
                    id: "s1".into(),
                    parent_id: None,
                    role: "orchestrator".into(),
                    agent_name: None,
                    provider: None,
                    model: None,
                    title: None,
                    mode: "manual".into(),
                    output_style: "efficient".into(),
                    created_at: 1000,
                    updated_at: 1000,
                    ended_at: None,
                    handoff_from: None,
                    handoff_doc: None,
                },
            )
        })
        .unwrap();
        Project { dir, db }
    }

    fn message(&self, seq: i64, role: &str, content: Option<&str>, blocks: Option<String>) {
        let message = Message {
            id: format!("m{seq}"),
            session_id: "s1".into(),
            turn: 1,
            seq,
            role: role.into(),
            content: content.map(str::to_owned),
            blocks,
            tokens: None,
            created_at: 1000 + seq,
        };
        self.db.write(move |tx| rows::insert_message(tx, &message)).unwrap();
    }

    fn user(&self, seq: i64, text: &str) {
        self.message(seq, "user", Some(text), None);
    }

    fn assistant(&self, seq: i64, parts: &[Part]) {
        self.message(seq, "assistant", None, Some(to_blocks(parts)));
    }

    fn call(&self, id: &str, seq: i64, status: &str) {
        let call = ToolCall {
            id: id.into(),
            session_id: "s1".into(),
            message_id: Some(format!("m{seq}")),
            turn: 1,
            tool: "edit".into(),
            server: None,
            input: "{}".into(),
            output: None,
            blob: None,
            status: status.into(),
            approval: None,
            exit_code: None,
            duration_ms: None,
            created_at: 2000,
        };
        self.db.write(move |tx| rows::insert_tool_call(tx, &call)).unwrap();
    }

    fn load(self, session: &str) -> Result<Vec<crate::tui::block::Block>, String> {
        let Project { dir, db } = self;
        drop(db);
        let path: PathBuf = dir.path().join("teff.db");
        replay::load(&path, session, dir.path())
    }
}

fn text_part(text: &str) -> Part {
    Part::Text(text.into())
}

fn call_part(id: &str, path: &str) -> Part {
    Part::ToolCall { id: id.into(), name: "edit".into(), args: json!({ "path": path }) }
}

#[test]
fn resume_replay_shows_the_earlier_conversation() {
    let answer = "an earlier answer that is long enough that sixty columns wraps it";
    let project = Project::new();
    project.user(1, "add tokens");
    project.assistant(2, &[text_part(answer), call_part("call1", "src/auth/refresh.ts")]);
    project.call("call1", 2, "ok");
    let blocks = project.load("s1").unwrap();
    let mut screen = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    screen.app.set_welcome(Some(welcome()));
    screen.replay = blocks;
    screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    screen.draw();
    let shown = stream(&screen);
    assert!(!shown.iter().any(|row| row.contains("Teff v0.3.1")), "the conversation has no welcome box: {shown:?}");
    let prompt_at = shown.iter().position(|row| row.contains("add tokens")).expect("the stored prompt");
    let tool_at = shown.iter().position(|row| row.contains("Edit  src/auth/refresh.ts")).expect("the stored tool call");
    assert!(prompt_at < tool_at, "the replay keeps its order: {shown:?}");
    let narrow = tool_at - prompt_at;
    for (width, rows) in WIDTHS {
        screen.resize(width, rows);
        screen.draw();
        let shown = stream(&screen);
        let prompt_at = shown.iter().position(|row| row.contains("add tokens")).expect("the stored prompt");
        let tool_at = shown.iter().position(|row| row.contains("Edit  src/auth/refresh.ts")).expect("the stored tool call");
        assert!(tool_at - prompt_at <= narrow, "{width}x{rows}: the answer wraps inside the width");
        let column = usize::from(cols(&screen));
        for row in &shown {
            assert!(row.chars().count() <= column, "{width}x{rows}: {row:?} passes the column");
        }
    }
    assert!(narrow > 4, "the answer needs more rows at 60 columns than at 200: {narrow}");
}

#[test]
fn exit_prints_the_transcript_to_the_normal_screen() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        for ev in sample_events() {
            screen.event(&ev);
        }
        let written = screen.state.store.plain(width);
        let mut out = Vec::new();
        finish_to(&mut out, &mut screen.state.store, Size::new(width, rows), false).unwrap();
        let leave = position(&out, alt::LEAVE).expect("the alternate screen is left");
        assert!(!has(&out, b"\x1b[2J") && !has(&out, b"\x1b[3J"), "{width}x{rows}: the print erases nothing");
        let text = String::from_utf8(out).unwrap();
        let mut at = leave;
        for row in written.iter().filter(|row| !row.is_empty()) {
            let found = text[at..].find(row.as_str()).unwrap_or_else(|| panic!("{width}x{rows}: {row:?} is missing or out of order"));
            at += found + row.len();
            assert_eq!(count(text.as_bytes(), row.as_bytes()), 1, "{width}x{rows}: {row:?} is printed once");
        }
    }
}