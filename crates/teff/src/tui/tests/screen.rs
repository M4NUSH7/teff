//! The inline screen (ADR 0007): scrollback, live area, the framed input, the mode line and the
//! event loop, on a `TestBackend`.

use std::time::{Duration, Instant};

use crossterm::event::{Event as CtEvent, KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use teff_core::protocol::{Event, Op, OutputStyle, PermissionMode, Role, TextKind, channel};
use tokio::sync::mpsc;

use super::*;
use crate::transcript::{Line, LineKind, Span, Style};
use crate::tui::app::App;
use crate::tui::theme::{self, Token};
use crate::tui::{Screen, ShellInfo, drive, view};

fn info(prompt: Option<&str>) -> ShellInfo {
    ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: prompt.map(str::to_owned),
        clear_on_start: false,
        resize_settle_ms: 0,
    }
}

fn rgb(token: Token) -> Color {
    let (r, g, b) = theme::rgb(token);
    Color::Rgb(r, g, b)
}

/// The three rows of the empty input box at `width` columns.
fn input_box(width: usize) -> [String; 3] {
    [
        format!("╭{}╮", "─".repeat(width - 2)),
        format!("│ ›{}│", " ".repeat(width - 4)),
        format!("╰{}╯", "─".repeat(width - 2)),
    ]
}

fn mode_text(app: &App, width: usize) -> String {
    view::mode_line(app, width)
        .iter()
        .map(|s| s.text.as_str())
        .collect()
}

fn usage_app() -> App {
    let mut app = App::new(&info(None));
    app.on_event(&started(
        "shop-api",
        Some("feat/refresh-tokens"),
        PermissionMode::Manual,
    ));
    app.on_event(&usage(12, 88, 0.42, 0.31, "anthropic/sonnet-5-5"));
    app
}

#[test]
fn the_mode_line_has_the_mode_at_the_left_and_the_usage_at_the_right() {
    let app = usage_app();
    let line = mode_text(&app, 80);
    assert_eq!(line.chars().count(), 80, "{line:?}");
    assert!(
        line.starts_with(" ● manual · shift+tab to cycle"),
        "{line:?}"
    );
    assert!(line.ends_with("ctx 31% · cache 88% · $0.42 "), "{line:?}");
    let spans = view::mode_line(&app, 80);
    let style_of = |text: &str| spans.iter().find(|s| s.text == text).unwrap().style;
    assert_eq!(style_of("● manual"), Style::ModeManual);
    assert_eq!(style_of(" · shift+tab to cycle"), Style::Dim);
    assert_eq!(style_of("ctx "), Style::Dim);
    assert_eq!(style_of("31%"), Style::Plain, "numbers are not coloured");
    assert_eq!(style_of("$0.42"), Style::Plain);
}

#[test]
fn a_narrow_mode_line_drops_the_hint_then_the_usage() {
    let app = usage_app();
    let at45 = mode_text(&app, 45);
    assert!(
        at45.starts_with(" ● manual ") && at45.ends_with("$0.42 "),
        "{at45:?}"
    );
    assert!(!at45.contains("shift+tab"));
    assert_eq!(
        mode_text(&app, 32).trim_end(),
        " ● manual · shift+tab to cycle"
    );
    assert_eq!(mode_text(&app, 10), " ● manual");
}

#[test]
fn the_mode_is_ok_warn_or_black_on_err() {
    let mut app = usage_app();
    for (mode, style) in [
        (PermissionMode::Manual, Style::ModeManual),
        (PermissionMode::Auto, Style::ModeAuto),
        (PermissionMode::Yolo, Style::ModeYolo),
    ] {
        app.on_event(&Event::ModeChanged { mode });
        assert_eq!(view::mode_line(&app, 80)[1].style, style);
    }
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    for (mode, fg, bg) in [
        (PermissionMode::Manual, rgb(Token::Ok), Color::Reset),
        (PermissionMode::Auto, rgb(Token::Warn), Color::Reset),
        (PermissionMode::Yolo, rgb(Token::OnColour), rgb(Token::Err)),
    ] {
        app.on_event(&Event::ModeChanged { mode });
        screen.draw(&app, Instant::now()).unwrap();
        let backend = screen.backend();
        let rows = screen_rows(&backend);
        let row = rows.iter().position(|r| r.starts_with(" ● ")).unwrap();
        let cell = &backend.buffer()[(1, row as u16)];
        assert_eq!((cell.fg, cell.bg), (fg, bg), "{mode:?}");
    }
}

#[test]
fn the_input_sits_in_a_primary_frame_with_the_mode_line_under_it() {
    let app = usage_app();
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let backend = screen.backend();
    let rows = screen_rows(&backend);
    let top = rows.iter().position(|r| r.starts_with('╭')).unwrap();
    assert_eq!(rows[top..top + 3], input_box(60));
    assert!(rows[top + 3].starts_with(" ● manual"), "{rows:?}");
    assert!(rows[top + 3].ends_with("$0.42"), "{rows:?}");
    let buffer = backend.buffer();
    assert_eq!(buffer[(0, top as u16)].fg, rgb(Token::Primary), "the frame");
    assert_eq!(
        buffer[(2, top as u16 + 1)].fg,
        rgb(Token::Primary),
        "the › marker"
    );
    // no status bar and no rule any more
    assert!(!rows.iter().any(|r| r.starts_with("teff")));
}

#[tokio::test(flavor = "current_thread")]
async fn the_plan_17_sample_renders_line_for_line() {
    let (front, engine) = channel(64);
    let (_keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut screen = Screen::new(TestBackend::new(90, 24)).unwrap();
    for event in sample_events() {
        engine.events.send(event).await.unwrap();
    }
    let mut ops = engine.ops;
    drop(engine.events);
    drive(
        &mut screen,
        front,
        info(Some("add refresh tokens to auth")),
        keys,
    )
    .await
    .unwrap();

    assert_eq!(
        ops.recv().await,
        Some(Op::UserPrompt {
            images: Vec::new(),
            text: "add refresh tokens to auth".into()
        })
    );
    let rows = screen_rows(&screen.backend());
    for (i, row) in rows.iter().enumerate() {
        println!("{i:>2} {row}");
    }
    // the transcript starts on row 1, the input box and the mode line are the last rows, the gap between
    let chrome = rows.len() - 4;
    assert_eq!(&rows[..SAMPLE.len()], SAMPLE);
    assert!(rows[SAMPLE.len()..chrome].iter().all(String::is_empty), "blank below the transcript");
    assert_eq!(rows[chrome..chrome + 3], input_box(90));
    assert!(rows[chrome + 3].starts_with(" ● manual · shift+tab to cycle"));
}

#[tokio::test(flavor = "current_thread")]
async fn typing_draws_in_the_input_and_enter_sends_it() {
    let (front, engine) = channel(64);
    let (keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    for c in "hello".chars() {
        keys_tx
            .send(CtEvent::Key(KeyEvent::new(
                KeyCode::Char(c),
                KeyModifiers::NONE,
            )))
            .unwrap();
    }
    keys_tx
        .send(CtEvent::Key(KeyEvent::new(
            KeyCode::Enter,
            KeyModifiers::NONE,
        )))
        .unwrap();
    let mut ops = engine.ops;
    let events = engine.events;
    let task = async {
        let op = ops.recv().await.unwrap();
        assert_eq!(
            op,
            Op::UserPrompt {
                images: Vec::new(),
                text: "hello".into()
            }
        );
        drop(events);
    };
    let (result, ()) = tokio::join!(drive(&mut screen, front, info(None), keys), task);
    result.unwrap();
    let rows = screen_rows(&screen.backend());
    let chrome = rows.len() - 4;
    assert_eq!(rows[0], "› hello", "the echo is the first stream row");
    assert_eq!(rows[1], "");
    assert!(rows[2..chrome].iter().all(String::is_empty), "the gap sits above the input box: {rows:?}");
    assert!(rows[chrome].starts_with('╭'));
}

fn long_text(n: usize) -> String {
    (1..=n)
        .map(|i| format!("row {i}"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_live_area_shows_the_newest_wrapped_open_prose_rows() {
    let mut app = App::new(&info(None));
    let open = format!("{}newest", "x".repeat(40 * 29));
    app.on_event(&text(TextKind::Finding, &open, false));
    let rows = view::live_rows(&app, 40, 24, Instant::now());
    assert_eq!(rows.len(), 8);
    let last: String = rows
        .last()
        .unwrap()
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(last, "newest");
}

#[test]
fn the_live_area_preserves_running_tools_beside_long_open_prose() {
    let mut app = App::new(&info(None));
    app.on_event(&tool("c1", Role::Orchestrator, None, "shell", "cargo test"));
    let open = format!("{}newest", "x".repeat(40 * 29));
    app.on_event(&text(TextKind::Finding, &open, false));
    let rows = view::live_rows(&app, 40, 24, Instant::now());
    let text: Vec<String> = rows
        .iter()
        .map(|row| row.spans.iter().map(|span| span.content.as_ref()).collect())
        .collect();
    assert_eq!(text.len(), 8);
    assert!(text[0].contains("Shell(cargo test)"), "{text:?}");
    assert_eq!(text.last().unwrap(), "newest");
}

#[test]
fn descriptive_reasoning_keeps_its_newest_live_rows() {
    let mut shell = info(None);
    shell.style = OutputStyle::Descriptive;
    let mut app = App::new(&shell);
    app.on_event(&text(TextKind::Reasoning, &long_text(20), false));
    let rows = view::live_rows(&app, 40, 24, Instant::now());
    let last: String = rows
        .last()
        .unwrap()
        .spans
        .iter()
        .map(|s| s.content.as_ref())
        .collect();
    assert_eq!(rows.len(), 8);
    assert_eq!(last, "row 20");
}

#[test]
fn a_running_tool_shows_in_the_live_area_with_its_time_until_it_finishes() {
    let mut app = App::new(&info(None));
    assert!(
        app.on_event(&tool("c1", Role::Orchestrator, None, "shell", "cargo test"))
            .is_empty()
    );
    let later = Instant::now() + Duration::from_secs(4);
    let rows = view::running_rows(&app, 60, later);
    let text: String = rows[0].iter().map(|s| s.text.as_str()).collect();
    assert_eq!(text, "◐ Shell(cargo test)  4s");
    assert_eq!(rows[0][0].style, Style::Agent);
    assert_eq!(view::live_rows(&app, 60, 24, later).len(), 1);
    let done = app.on_event(&finished("c1", teff_core::protocol::ToolStatus::Ok, None));
    assert_eq!(texts(&done), ["● Shell(cargo test)"]);
    assert!(view::running_rows(&app, 60, later).is_empty());
}

#[test]
fn the_chrome_never_exceeds_six_input_rows_the_frame_the_mode_line_and_six_agent_lines() {
    let mut app = App::new(&info(None));
    let now = Instant::now();
    assert_eq!(view::height(&app, 80, 24, now), 2 + 1 + 1);
    // open text is part of the stream, not of the chrome
    app.on_event(&text(TextKind::Finding, &"x".repeat(80 * 30), false));
    assert_eq!(view::height(&app, 80, 24, now), 2 + 1 + 1);
    for _ in 0..12 {
        app.input.newline();
    }
    assert_eq!(view::height(&app, 80, 24, now), 2 + 6 + 1);
    for i in 0..9 {
        app.on_event(&Event::SubagentStarted {
            agent: teff_core::protocol::AgentId::from(format!("a{i}").as_str()),
            role: Role::Worker,
            task: Some(format!("T{i}").as_str().into()),
            session: None,
        });
    }
    assert_eq!(view::height(&app, 80, 24, now), 2 + 6 + 1 + 4 + 1 + 1);
    // a very long approval question is clipped too
    let mut app = App::new(&info(None));
    app.on_event(&Event::ApprovalRequested {
        request: "r1".into(),
        call: None,
        action: "x ".repeat(400),
        reason: "y".into(),
    });
    assert_eq!(view::height(&app, 40, 24, now), 8 + 2 + 1 + 1);
}

#[test]
fn a_long_input_line_wraps_inside_six_rows() {
    let mut app = App::new(&info(None));
    app.input.insert_str(&"word ".repeat(100));
    let now = Instant::now();
    assert_eq!(view::height(&app, 40, 24, now), 2 + 6 + 1);
}

#[test]
fn the_approval_prompt_shows_the_question_and_the_keys() {
    let mut app = App::new(&info(None));
    app.on_event(&started("p", None, PermissionMode::Manual));
    for (id, action) in [("r1", "git push origin main"), ("r2", "rm -rf target")] {
        app.on_event(&Event::ApprovalRequested {
            request: id.into(),
            call: None,
            action: action.into(),
            reason: "pushes outside the machine".into(),
        });
    }
    let mut screen = Screen::new(TestBackend::new(80, 15)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let backend = screen.backend();
    let rows = screen_rows(&backend);
    assert!(rows.contains(&"ask  git push origin main (pushes outside the machine)".to_owned()));
    let keys = rows
        .iter()
        .position(|r| r == "[y] once  [a] always  [n] deny  (+1 waiting)")
        .unwrap();
    assert_eq!(
        backend.buffer()[(0, keys as u16)].fg,
        rgb(Token::Primary),
        "key hints"
    );
}

#[test]
fn live_text_shows_above_the_input_which_never_moves() {
    let mut app = App::new(&info(None));
    app.on_event(&started("p", None, PermissionMode::Manual));
    let mut screen = Screen::new(TestBackend::new(60, 16)).unwrap();
    let now = Instant::now();
    screen.draw(&app, now).unwrap();
    let idle = screen_rows(&screen.backend());
    assert_eq!(idle[12..15], input_box(60));
    // live text follows the last stream row: the first row of an empty stream
    app.on_event(&text(TextKind::Finding, "streaming a", false));
    screen.draw(&app, now).unwrap();
    let rows = screen_rows(&screen.backend());
    assert_eq!(rows[0], "streaming a", "{rows:?}");
    assert_eq!(rows[12..15], input_box(60), "the input stays on the last rows");
    let lines = app.on_event(&text(TextKind::Finding, " line", true));
    screen.insert(&lines).unwrap();
    screen.draw(&app, now).unwrap();
    let rows = screen_rows(&screen.backend());
    assert_eq!(rows[0], "streaming a line");
    assert_eq!(rows[12..15], input_box(60));
    assert!(rows[15].starts_with(" ● manual"), "{rows:?}");
    assert!(rows[1..12].iter().all(String::is_empty), "{rows:?}");
}

#[test]
fn finished_lines_fill_the_stream_area_and_the_oldest_go_to_the_scrollback_in_order() {
    let mut app = App::new(&info(None));
    app.on_event(&started("p", None, PermissionMode::Manual));
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    let now = Instant::now();
    screen.draw(&app, now).unwrap();
    for i in 0..20 {
        let lines = vec![Line::new(
            LineKind::Status,
            vec![Span::plain(format!("line {i:02}"))],
        )];
        screen.insert(&lines).unwrap();
        screen.draw(&app, now).unwrap();
        if i == 2 {
            // fewer rows than the area: they sit on the first rows, the gap above the input
            let rows = screen_rows(&screen.backend());
            assert_eq!(rows[..3], ["line 00", "line 01", "line 02"]);
            assert!(rows[3..11].iter().all(String::is_empty), "{rows:?}");
        }
    }
    // the stream area (11 rows) is full from its first row
    let rows = screen_rows(&screen.backend());
    let newest: Vec<String> = (9..20).map(|i| format!("line {i:02}")).collect();
    assert_eq!(rows[..11], newest[..]);
    assert_eq!(rows[11..14], input_box(60));
    assert!(rows[14].starts_with(" ● manual"));
    // what left the stream area is in the terminal's scrollback, once and in order
    let scrollback = scrollback_rows(&screen.backend());
    let pushed: Vec<&String> = scrollback.iter().filter(|r| !r.is_empty()).collect();
    let oldest: Vec<String> = (0..9).map(|i| format!("line {i:02}")).collect();
    assert_eq!(pushed, oldest.iter().collect::<Vec<_>>(), "{scrollback:?}");
}

#[test]
fn a_long_line_wraps_at_the_terminal_width_with_its_indent() {
    let line = Line::new(
        LineKind::Finding,
        vec![Span::plain(
            "- the quick brown fox jumps over the lazy dog again and again, then the dog runs off",
        )],
    );
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    screen.insert(&[line]).unwrap();
    screen.draw(&App::new(&info(None)), Instant::now()).unwrap();
    let rows = screen_rows(&screen.backend());
    assert_eq!(rows[0], "- the quick brown fox jumps over the lazy dog again and");
    assert_eq!(rows[1], "  again, then the dog runs off");
    assert_eq!(rows[2], "");
}

#[tokio::test(flavor = "current_thread")]
async fn ctrl_c_twice_sends_shutdown_through_the_loop() {
    let (front, engine) = channel(64);
    let (keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut screen = Screen::new(TestBackend::new(60, 12)).unwrap();
    let ctrl_c = CtEvent::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    keys_tx.send(ctrl_c.clone()).unwrap();
    keys_tx.send(ctrl_c).unwrap();
    let mut ops = engine.ops;
    let events = engine.events;
    let task = async {
        assert_eq!(ops.recv().await, Some(Op::Shutdown));
        events.send(Event::SessionEnded).await.unwrap();
    };
    let (result, ()) = tokio::join!(drive(&mut screen, front, info(None), keys), task);
    result.unwrap();
}

#[tokio::test(flavor = "current_thread")]
async fn shift_tab_shows_the_mode_the_engine_reports() {
    let (front, engine) = channel(64);
    let (keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    engine
        .events
        .send(started("p", None, PermissionMode::Manual))
        .await
        .unwrap();
    keys_tx
        .send(CtEvent::Key(KeyEvent::new(
            KeyCode::BackTab,
            KeyModifiers::SHIFT,
        )))
        .unwrap();
    let mut ops = engine.ops;
    let events = engine.events;
    let task = async {
        assert_eq!(
            ops.recv().await,
            Some(Op::SetMode {
                mode: PermissionMode::Auto
            })
        );
        events
            .send(Event::ModeChanged {
                mode: PermissionMode::Auto,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        drop(events);
    };
    let (result, ()) = tokio::join!(drive(&mut screen, front, info(None), keys), task);
    result.unwrap();
    let rows = screen_rows(&screen.backend());
    assert!(rows.iter().any(|r| r.starts_with(" ● auto ")), "{rows:?}");
}

#[test]
fn a_clipped_diff_is_drawn_in_the_live_area_with_its_numbers() {
    let mut app = usage_app();
    app.set_width(60);
    let old: String = (0..30).map(|i| format!("word{i} ")).collect();
    let new = old.replace("word20", "changed20");
    app.on_event(&Event::Diff {
        path: "src/a.txt".into(),
        old: format!("a\n{old}\nz\n"),
        new: format!("a\n{new}\nz\n"),
    });
    let mut screen = Screen::new(TestBackend::new(60, 40)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let backend = screen.backend();
    let rows = screen_rows(&backend);
    // 60 columns stack: the old line above the new one, both clipped
    let old_row = rows
        .iter()
        .position(|r| r.starts_with("2 - word0"))
        .expect("the old line");
    assert!(rows[old_row + 1].starts_with("2 + word0"), "{rows:#?}");
    for row in [old_row, old_row + 1] {
        assert_eq!(rows[row].chars().count(), 60, "rows are exactly the width");
        assert!(rows[row].ends_with('…'));
    }
    // each row has its line background
    let buffer = backend.buffer();
    assert_eq!(buffer[(0, old_row as u16)].bg, rgb(Token::DiffDelBg));
    assert_eq!(buffer[(30, old_row as u16)].bg, rgb(Token::DiffDelBg));
    assert_eq!(buffer[(30, old_row as u16 + 1)].bg, rgb(Token::DiffAddBg));
    assert!(
        rows.iter().any(|r| r.starts_with(" ● manual")),
        "the mode line stays"
    );
}

#[test]
fn a_windows_path_in_a_finding_renders_byte_for_byte() {
    let path = r"E:\Builds\teff-e2e\.teff\workflow.json";
    let mut app = App::new(&info(None));
    let lines = app.on_event(&text(TextKind::Finding, &format!("saved {path}"), true));
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    screen.insert(&lines).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let rows = screen_rows(&screen.backend());
    assert!(
        rows.iter().any(|r| r == &format!("saved {path}")),
        "{rows:?}"
    );
}

#[test]
fn the_prompt_echo_has_the_primary_marker() {
    let mut app = App::new(&info(None));
    let out = app.submit("make it rotate".into());
    assert_eq!(texts(&out.lines), ["› make it rotate", ""]);
    assert_eq!(out.lines[0].spans[0].style, Style::Primary);
    assert_eq!(out.lines[0].spans[1].style, Style::Plain);
}

#[test]
fn the_mode_line_names_the_active_model_and_follows_a_fallback() {
    // before any call: the model the session started with
    let mut app = App::new(&info(None));
    app.on_event(&started_with(
        Some("openrouter/qwen/qwen3-coder:free"),
        None,
    ));
    assert!(
        mode_text(&app, 120).contains("qwen3-coder:free · ctx 0%"),
        "{:?}",
        mode_text(&app, 120)
    );
    // a call answered by another model (a fallback, a /model pick, a reload) takes over
    app.on_event(&usage(10, 0, 0.01, 0.1, "anthropic/sonnet-5-5"));
    let line = mode_text(&app, 120);
    assert!(line.contains("sonnet-5-5 · ctx 10%"), "{line:?}");
    assert!(!line.contains("qwen"), "{line:?}");
    // nothing known at all
    let mut bare = App::new(&info(None));
    bare.on_event(&started("p", None, PermissionMode::Manual));
    assert!(mode_text(&bare, 120).contains("no model · ctx 0%"));
}

#[test]
fn the_mode_line_shows_a_non_orchestrator_role_and_running_subagents() {
    let mut app = usage_app();
    assert!(
        !mode_text(&app, 120).contains("orch"),
        "no role for the orchestrator"
    );
    app.on_event(&status(
        Role::Implementor,
        Some("T1"),
        "editing",
        "a.rs",
        None,
    ));
    let spans = view::mode_line(&app, 120);
    let role = spans.iter().find(|s| s.text == "impl ").expect("the role");
    assert_eq!(role.style, Style::Dim);
    assert!(mode_text(&app, 120).contains("impl sonnet-5-5 · ctx 31%"));
    assert!(!mode_text(&app, 120).contains("sub "), "no subagent yet");
    app.on_event(&Event::SubagentStarted {
        agent: teff_core::protocol::AgentId::from("a1"),
        role: Role::Worker,
        task: None,
        session: None,
    });
    assert!(
        mode_text(&app, 120).ends_with("$0.42 · sub 1/3 "),
        "{:?}",
        mode_text(&app, 120)
    );
    app.on_event(&Event::SubagentStopped {
        agent: teff_core::protocol::AgentId::from("a1"),
        ok: true,
        summary: String::new(),
    });
    assert!(!mode_text(&app, 120).contains("sub "));
}

#[test]
fn a_narrow_mode_line_drops_the_hint_role_model_and_sub_in_that_order() {
    let mut app = usage_app();
    app.on_event(&status(
        Role::Implementor,
        Some("T1"),
        "editing",
        "a.rs",
        None,
    ));
    app.on_event(&Event::SubagentStarted {
        agent: teff_core::protocol::AgentId::from("a1"),
        role: Role::Worker,
        task: None,
        session: None,
    });
    let marks = ["shift+tab", "impl ", "sonnet-5-5", "sub 1/3", "ctx"];
    let mut gone_at = [None; 5];
    for width in (8..=130).rev() {
        let line = mode_text(&app, width);
        assert!(line.chars().count() <= width.max(9), "{width}: {line:?}");
        assert!(line.starts_with(" ● manual"));
        for (i, mark) in marks.iter().enumerate() {
            let shown = line.contains(mark);
            match gone_at[i] {
                None if !shown => gone_at[i] = Some(width),
                Some(_) => assert!(!shown || i == 0, "{mark} came back at {width}: {line:?}"),
                None => {}
            }
        }
    }
    let gone: Vec<usize> = gone_at.iter().map(|w| w.expect("dropped")).collect();
    assert!(gone[0] > gone[1], "the hint goes before the role: {gone:?}");
    assert!(gone[1] > gone[2], "the role before the model: {gone:?}");
    assert!(gone[2] > gone[3], "the model before sub: {gone:?}");
    assert!(gone[3] > gone[4], "sub before ctx, cache and $: {gone:?}");
}
