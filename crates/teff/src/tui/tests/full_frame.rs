//! Full-frame twins of the inline frame, resize and chrome tests, run at the four sizes of `WIDTHS`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use teff_core::protocol::{Event, Op, PermissionMode, Role, TextKind};

use super::h43::{H43, WIDTHS};
use super::vt::numbered;
use super::{SAMPLE, key, sample_events, started, text, tool, usage};
use crate::transcript::{Line, LineKind, Span};
use crate::tui::block::Block;
use crate::tui::frame;

/// The visible rows of the transcript column, at the width the frame lays it out for.
fn body_rows(screen: &H43) -> Vec<String> {
    let (width, rows) = screen.size();
    let area = Rect::new(0, 0, width, rows);
    let cols = frame::geometry(area, screen.state.sidebar.mode(width))
        .map_or(usize::from(width), |g| usize::from(g.transcript.width));
    screen
        .rows()
        .into_iter()
        .map(|row| row.chars().take(cols).collect::<String>().trim_end().to_owned())
        .collect()
}

/// The stream rows below the header, up to the first blank row.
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
fn header_is_row_one_at_four_widths() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("feat/refresh-tokens"), PermissionMode::Manual));
        screen.event(&usage(38, 62, 0.18, 0.41, "provider/model-x"));
        screen.draw();
        let header = screen.rows().into_iter().next().expect("a header row");
        assert!(header.starts_with("shop-api"), "{width}x{rows}: {header:?}");
        if width >= 120 {
            assert!(header.contains("41% ctx · $0.18"), "{width}x{rows}: {header:?}");
        } else {
            assert!(header.ends_with("41% · $0.18"), "{width}x{rows}: {header:?}");
        }
        assert!(header.chars().count() <= usize::from(width), "{width}x{rows}: {header:?}");
    }
}

#[test]
fn footer_is_the_last_row_at_four_widths() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.draw();
        let all = screen.rows();
        assert_eq!(all.len(), usize::from(rows), "{width}x{rows}");
        let footer = all.last().expect("a footer row");
        assert!(footer.starts_with("ctrl+p"), "{width}x{rows}: {footer:?}");
        assert_eq!(footer.contains("palette"), width >= 120, "{width}x{rows}: the long hint from 120 columns: {footer:?}");
        assert!(footer.chars().count() <= usize::from(width), "{width}x{rows}: {footer:?}");
    }
}

#[test]
fn prompt_box_sits_above_the_footer_at_four_widths() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.draw();
        let all = screen.rows();
        let last = all.len();
        assert_eq!(last, usize::from(rows), "{width}x{rows}");
        assert!(all[last - 2].starts_with('╰') && all[last - 2].contains('╯'), "{width}x{rows}: the bottom border on the row above the footer: {all:?}");
        assert!(!all[last - 1].starts_with('╰'), "{width}x{rows}: the footer is the last row: {all:?}");
        assert!(all[last - 3].starts_with('│') && all[last - 3].contains('›'), "{width}x{rows}: the text row: {all:?}");
        assert!(all[last - 4].starts_with('╭') && all[last - 4].contains("manual"), "{width}x{rows}: the titled top border: {all:?}");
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
        assert_eq!(body[1..4], ["row 000", "row 001", "row 002"], "{width}x{rows}: {body:?}");
        assert_eq!(body[4], "", "{width}x{rows}: the gap sits below the stream: {body:?}");
    }
}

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
        assert_eq!(&body[1..1 + SAMPLE.len()], SAMPLE, "{width}x{rows}: {body:?}");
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
        for row in body_rows(&screen).into_iter().filter(|r| r.starts_with("block ")) {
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
        // the sidebar's clock would move between the two frames
        screen.state.sidebar.pinned = Some(false);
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
        let typed = screen.rows().into_iter().find(|r| r.starts_with('│'));
        assert!(typed.is_some_and(|r| r.contains("hello")), "{width}x{rows}: the typed text in the prompt");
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
        ops.extend(screen.key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        assert!(ops.contains(&Op::Shutdown), "{width}x{rows}: {ops:?}");
        screen.draw();
        assert!(screen.rows()[0].starts_with("shop-api"), "{width}x{rows}: the frame is still drawn");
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
        assert!(body.iter().any(|r| r == &want), "{width}x{rows}: {body:?}");
    }
}

#[test]
fn input_rows_follow_the_height() {
    // the prompt is laid out for the transcript area, two rows under the header and footer
    let cases = WIDTHS
        .iter()
        .map(|&(width, rows)| (width, rows, if rows - 2 < 24 { 3usize } else { 6 }))
        .chain([(60, 20, 3), (80, 23, 3), (80, 26, 6)]);
    for (width, rows, want) in cases {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        for _ in 0..10 {
            screen.app.input.newline();
        }
        screen.draw();
        let all = screen.rows();
        let top = all.iter().position(|r| r.starts_with('╭')).expect("the input frame");
        let text_rows = all.len() - 3 - top;
        assert_eq!(text_rows, want, "{width}x{rows}: {all:?}");
        assert!(all.last().is_some_and(|r| r.starts_with("ctrl+p")), "{width}x{rows}: the footer stays the last row");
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
        let top = all.iter().position(|r| r.starts_with('╭')).expect("the input frame");
        let ask = all.iter().position(|r| r.contains("ask  git push origin main (pushes outside the machine)"));
        let keys = all.iter().position(|r| r.contains("[y] once  [a] always  [n] deny"));
        assert!(ask.is_some_and(|at| at < top), "{width}x{rows}: the question above the prompt: {all:?}");
        assert!(keys.is_some_and(|at| at < top), "{width}x{rows}: the keys above the prompt: {all:?}");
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
        let top = all.iter().position(|r| r.starts_with('╭')).expect("the input frame");
        let live = all.iter().position(|r| r.contains("Shell(cargo test)")).expect("the running call is a live row");
        assert!(live < top, "{width}x{rows}: the live row above the prompt: {all:?}");
        screen.key(key(KeyCode::PageUp));
        screen.draw();
        assert!(!screen.rows().iter().any(|r| r.contains("Shell(cargo test)")), "{width}x{rows}: no live row while scrolled back: {:?}", screen.rows());
    }
}

#[test]
fn sidebar_shows_from_120_and_not_below() {
    for (width, rows) in WIDTHS {
        let mut screen = H43::new(width, rows);
        screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
        screen.draw();
        let shown = screen.rows().iter().any(|r| r.contains("context"));
        assert_eq!(shown, width >= 120, "{width}x{rows}: the sidebar sections: {:?}", screen.rows());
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
        assert!(all[0].starts_with('x'), "{width}x{rows}: the header keeps its left side: {:?}", all[0]);
        for row in &all {
            assert!(row.chars().count() <= usize::from(width), "{width}x{rows}: {row:?} passes the right edge");
        }
    }
}