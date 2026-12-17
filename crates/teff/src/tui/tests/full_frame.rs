//! Full-frame twins of the inline frame, resize and chrome tests, run at the four sizes of `WIDTHS`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use teff_core::protocol::{Event, Op, PermissionMode, Role, TextKind};

use super::h43::{H43, WIDTHS};
use super::vt::numbered;
use super::{key, sample_events, started, text, tool, usage};
use crate::transcript::{Line, LineKind, Span};
use crate::tui::block::Block;
use crate::tui::blocks::GUTTER;
use crate::tui::frame;

/// The visible rows of the transcript column, at the width the frame lays it out for, without the outer margin.
fn body_rows(screen: &H43) -> Vec<String> {
    let (width, rows) = screen.size();
    let area = Rect::new(0, 0, width, rows);
    let (left, cols) = frame::geometry(area).map_or((0, usize::from(width)), |g| (usize::from(g.body.x), usize::from(g.body.width)));
    screen
        .rows()
        .into_iter()
        .map(|row| row.chars().skip(left).take(cols).collect::<String>().trim_end().to_owned())
        .collect()
}

/// The stream rows below the top margin row, up to the first blank row.
fn stream_lines(screen: &H43) -> Vec<String> {
    body_rows(screen)
        .into_iter()
        .skip(1)
        .take_while(|row| !row.is_empty())
        .collect()
}

/// Every word the stream shows, in order.
fn stream_words(screen: &H43) -> Vec<String> {
    stream_lines(screen)
        .iter()
        .flat_map(|row| row.split_whitespace().map(str::to_owned))
        .collect()
}

/// One transcript line of plain status text.
fn status_line(body: &str) -> Line {
    Line::new(LineKind::Status, vec![Span::plain(body)])
}

#[test]
fn the_top_row_is_the_outer_margin_at_four_widths() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("feat/refresh-tokens"), PermissionMode::Manual));
        screen.event(&usage(38, 62, 0.18, 0.41, "provider/model-x"));
        screen.draw();
        let all = screen.rows();
        assert_eq!(all.len(), usize::from(rows), "{width}x{rows}");
        assert!(all[0].is_empty(), "{width}x{rows}: no header row, the first row is the margin: {:?}", all[0]);
        // the project shows only in the foot row (`shop-api:{branch}`), never as a header
        assert!(all.iter().filter(|r| r.contains("shop-api")).all(|r| r.contains("/ commands")), "{width}x{rows}: the project is not drawn as a header: {all:?}");
        assert!(all[all.len() - 1].is_empty(), "{width}x{rows}: the last row is the margin: {all:?}");
    }
}

#[test]
fn the_foot_row_is_above_the_bottom_margin_at_four_widths() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        // the first screen centres its foot row: one block of text puts the conversation layout on screen
        screen.event(&text(TextKind::Finding, "a reply", true));
        screen.draw();
        let all = screen.rows();
        assert_eq!(all.len(), usize::from(rows), "{width}x{rows}");
        let foot = &all[all.len() - 2];
        assert!(foot.contains("/ commands"), "{width}x{rows}: the foot row names the command key: {foot:?}");
        assert!(foot.chars().count() <= usize::from(width), "{width}x{rows}: {foot:?}");
    }
}

#[test]
fn transcript_fills_from_row_two_down() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        for n in 0..3 {
            screen.event(&text(TextKind::Finding, &format!("row {n:03}"), true));
        }
        screen.draw();
        let body = body_rows(&screen);
        // each block stands 3 columns in, with one blank row between two blocks
        let want = ["   row 000", "", "   row 001", "", "   row 002"];
        assert_eq!(body[1..6], want, "{width}x{rows}: {body:?}");
        assert_eq!(body[6], "", "{width}x{rows}: the gap sits below the stream: {body:?}");
    }
}

/// The plan 17 sample as the frame draws it: text 3 columns in, a tool dot in the gutter, one blank row between two blocks except two tool calls.
const SAMPLE_ROWS: [&str; 14] = [
    "   \u{203a} add refresh tokens to auth",
    "",
    "   plan  4 tasks  gate yes 0.88",
    "",
    " \u{25cf} T1 worker  Edit(src/auth/refresh.ts)",
    " \u{25cf} T2 impl    Edit(src/auth/session.ts)",
    "",
    "   T1 review  (refresh.ts:42 failed typecheck)",
    "",
    " \u{25cf} T1 impl    Edit(src/auth/refresh.ts)",
    "",
    "   T1 review  approved",
    "",
    "   commit     feat: add refresh token rotation",
];

#[test]
fn plan_17_sample_renders_line_for_line() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        let echo = screen.app.submit("add refresh tokens to auth".into());
        screen.state.store.push(Block::Lines(echo.lines));
        for ev in sample_events() {
            screen.event(&ev);
        }
        screen.draw();
        let body = body_rows(&screen);
        assert_eq!(&body[1..1 + SAMPLE_ROWS.len()], SAMPLE_ROWS, "{width}x{rows}: {body:?}");
    }
}

#[test]
fn resize_between_frames_relays_out() {
    for (width, rows) in WIDTHS {
        for (width2, rows2) in WIDTHS {
            if (width, rows) == (width2, rows2) {
                continue;
            }
            let mut moved = H43::new(width, rows);
            for ev in sample_events() {
                moved.event(&ev);
            }
            moved.draw();
            moved.resize(width2, rows2);
            moved.draw();
            let mut fresh = H43::new(width2, rows2);
            for ev in sample_events() {
                fresh.event(&ev);
            }
            fresh.draw();
            assert!(fresh.rows().iter().any(|r| r.contains("Edit(src/auth/refresh.ts)")), "{width}x{rows} -> {width2}x{rows2}: the sample is on screen");
            assert_eq!(moved.rows(), fresh.rows(), "{width}x{rows} -> {width2}x{rows2}");
        }
    }
}

#[test]
fn resize_keeps_every_block_once() {
    let expected: Vec<String> = (0..30).map(|i| format!("block {i:02}")).collect();
    let push = |screen: &mut H43| {
        for block in &expected {
            screen.state.store.push(Block::Lines(vec![status_line(block)]));
        }
    };
    let mut screen = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    push(&mut screen);
    screen.draw();
    for (width, rows) in [WIDTHS[1], WIDTHS[2], WIDTHS[3], WIDTHS[0]] {
        screen.resize(width, rows);
        screen.draw();
        let mut fresh = H43::new(width, rows);
        push(&mut fresh);
        fresh.draw();
        assert_eq!(screen.rows(), fresh.rows(), "{width}x{rows}: the rows after the resize are a fresh draw");
    }
    // a page at a time from the first row to the end: each block once, in order
    let ctrl_home = KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL);
    screen.key(ctrl_home);
    screen.draw();
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..64 {
        for row in body_rows(&screen).into_iter().filter_map(|r| r.strip_prefix("   ").filter(|t| t.starts_with("block ")).map(str::to_owned)) {
            if !seen.contains(&row) {
                seen.push(row);
            }
        }
        if screen.state.scroll.top.is_none() {
            break;
        }
        screen.key(key(KeyCode::PageDown));
        screen.draw();
    }
    assert!(screen.state.scroll.top.is_none(), "the last page follows the end");
    assert_eq!(seen, expected);
}

#[test]
fn resize_never_grows_the_scrollback() {
    let mut screen = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    for ev in sample_events() {
        screen.event(&ev);
    }
    screen.state.store.push(Block::Lines(numbered(0, 80)));
    screen.draw();
    // the 12 ordered pairs, then back through the four sizes twice
    let mut moves: Vec<(u16, u16)> = Vec::new();
    for from in WIDTHS {
        for to in WIDTHS {
            if from != to {
                moves.push(to);
            }
        }
    }
    moves.extend((0..8).map(|step| WIDTHS[step % 4]));
    for (i, (width, rows)) in moves.into_iter().enumerate() {
        screen.resize(width, rows);
        screen.draw();
        assert_eq!(screen.scrollback_len(), 0, "resize {i} to {width}x{rows}");
    }
}

#[test]
fn below_the_floor_and_back_keeps_the_transcript() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        for ev in sample_events() {
            screen.event(&ev);
        }
        screen.draw();
        let before = screen.rows();
        screen.resize(59, 14);
        screen.draw();
        let notice = screen.rows();
        assert_eq!(notice[0], "Terminal too small: 59x14, needs 60x15", "{width}x{rows}: {notice:?}");
        assert_eq!(notice[1], "Ctrl+C quits", "{width}x{rows}: {notice:?}");
        assert!(notice[2..].iter().all(String::is_empty), "{width}x{rows}: {notice:?}");
        screen.resize(width, rows);
        screen.draw();
        assert_eq!(screen.rows(), before, "{width}x{rows}: the transcript came back unchanged");
    }
}

#[test]
fn typing_and_enter_send_the_prompt() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        for c in "hello".chars() {
            screen.key(key(KeyCode::Char(c)));
        }
        screen.draw();
        assert!(screen.rows().iter().any(|r| r.contains("hello")), "{width}x{rows}: the typed text in the prompt");
        let ops = screen.key(key(KeyCode::Enter));
        assert_eq!(ops, vec![Op::UserPrompt { images: Vec::new(), text: "hello".into() }], "{width}x{rows}");
        screen.draw();
        assert!(screen.rows().iter().any(|r| r.contains("› hello")), "{width}x{rows}: the echo: {:?}", screen.rows());
    }
}

#[test]
fn ctrl_c_twice_shuts_down() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.draw();
        let mut ops = screen.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
        screen.draw();
        assert!(screen.rows().iter().any(|r| r.contains("press ctrl+c again to quit")), "{width}x{rows}: the notice is drawn: {:?}", screen.rows());
        ops.extend(screen.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        assert!(ops.contains(&Op::Shutdown), "{width}x{rows}: {ops:?}");
        screen.draw();
        assert!(!screen.rows().iter().any(|r| r.contains("press ctrl+c again to quit")), "{width}x{rows}: the frame is still drawn, the notice gone");
    }
}

#[test]
fn long_line_wraps_at_the_terminal_width_and_rewraps() {
    let words: Vec<String> = (0..61).map(|i| format!("#{i:03}")).collect();
    let long = words.join(" ");
    let mut screen = H43::new(WIDTHS[0].0, WIDTHS[0].1);
    screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    screen.state.store.push(Block::Lines(vec![status_line(&long)]));
    screen.draw();
    let narrow_rows = stream_lines(&screen).len();
    assert_eq!(stream_words(&screen), words, "wrapped at 60 columns");
    assert!(narrow_rows > 1, "the line takes more than one row at 60 columns");
    let (width, rows) = WIDTHS[3];
    screen.resize(width, rows);
    screen.draw();
    let wide_rows = stream_lines(&screen).len();
    assert_eq!(stream_words(&screen), words, "{width}x{rows}: no stale break after the rewrap");
    assert!(wide_rows < narrow_rows, "{width}x{rows}: {wide_rows} rows after the rewrap, {narrow_rows} before");
    for row in body_rows(&screen) {
        assert!(row.chars().count() <= usize::from(width), "{width}x{rows}: {row:?}");
    }
}

#[test]
fn windows_path_renders_byte_for_byte() {
    let path = r"E:\Builds\teff-e2e\.teff\workflow.json";
    let want = format!("saved {path}");
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&text(TextKind::Finding, &want, true));
        screen.draw();
        let body = body_rows(&screen);
        let shown = format!("{}{want}", " ".repeat(usize::from(GUTTER)));
        assert!(body.iter().any(|r| r == &shown), "{width}x{rows}: {body:?}");
    }
}

#[test]
fn approval_prompt_shows_the_question_and_keys() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.event(&Event::ApprovalRequested {
            request: "r1".into(),
            call: None,
            action: "git push origin main".into(),
            reason: "pushes outside the machine".into(),
        });
        screen.draw();
        let all = screen.rows();
        let title = all.iter().position(|r| r.contains("Permission required"));
        let action = all.iter().position(|r| r.contains("git push origin main"));
        assert!(title.is_some_and(|at| at > usize::from(rows) / 2), "{width}x{rows}: the question in the prompt's place: {all:?}");
        assert!(action.is_some_and(|at| at > usize::from(rows) / 2), "{width}x{rows}: the action in the prompt's place: {all:?}");
    }
}

#[test]
fn running_tool_shows_above_the_prompt() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.state.store.push(Block::Lines(numbered(0, 80)));
        screen.event(&tool("c1", Role::Orchestrator, None, "shell", "cargo test"));
        screen.draw();
        let all = screen.rows();
        let live = all.iter().position(|r| r.contains("Shell(cargo test)")).expect("the running call is a live row");
        assert!(live < all.len() - 2, "{width}x{rows}: the live row above the foot row: {all:?}");
        screen.key(key(KeyCode::PageUp));
        screen.draw();
        assert!(!screen.rows().iter().any(|r| r.contains("Shell(cargo test)")), "{width}x{rows}: no live row while scrolled back: {:?}", screen.rows());
    }
}

#[test]
fn status_rows_never_pass_the_right_edge() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.app.project = "x".repeat(200);
        screen.draw();
        let all = screen.rows();
        assert_eq!(all.len(), usize::from(rows), "{width}x{rows}");
        for row in &all {
            assert!(row.chars().count() <= usize::from(width), "{width}x{rows}: {row:?} passes the right edge");
        }
    }
}