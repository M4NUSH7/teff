//! Frozen tests of the prompt box, the working line, the questions, the foot row and the first screen of the full screen.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use teff_core::protocol::{
    ActivityPhase, AgentId, ApprovalDecision, Event, MessageInfo, MessageKind, MessageStatus, Op, PermissionMode, RequestId,
};
use unicode_width::UnicodeWidthStr;

use super::h43::H43;
use super::{app, started, started_with, turn_ended, turn_started, type_text, usage};
use crate::tui::activity::ActivityState;
use crate::tui::app::App;
use crate::tui::block::FooterState;
use crate::tui::frame::{self, FrameParts};
use crate::tui::git;
use crate::tui::prompt_box::{self, Question, QuestionKey, question_key};
use crate::tui::space::{self, Logo, Size};
use crate::tui::theme::{self, Token};
use crate::tui::welcome::Welcome;

const BAR: &str = "\u{2503}";
const COMMANDS: &str = "/ commands";
const HINT: &str = "ctrl+c to stop";
const NOTICE: &str = "press ctrl+c again to quit";
const LOGO_TOKENS: [Token; 7] =
    [Token::Logo1, Token::Logo2, Token::Logo3, Token::Logo4, Token::Logo5, Token::Logo6, Token::LogoShade];
const NAME: &str = "payments-service-team";
const PATH: &str = "~/work/clients/acme-corp/projects/shop-api-service";
const BRANCH: &str = "feature/refresh-token-rotation-v2";

fn fg_of(token: Token) -> Color {
    theme::color_at(token, theme::depth(), true).unwrap_or(Color::Reset)
}

fn bg_of(token: Token) -> Color {
    theme::color_at(token, theme::depth(), false).unwrap_or(Color::Reset)
}

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn cells(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn rows_of(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height).map(|y| cells(buf, y).trim_end().to_owned()).collect()
}

/// The column where `needle` starts in `row`, counting characters.
fn col_of(row: &str, needle: &str) -> Option<u16> {
    row.find(needle).map(|at| row[..at].chars().count() as u16)
}

/// The first row of `buf` that holds `needle`.
fn row_of(buf: &Buffer, needle: &str) -> Option<u16> {
    (0..buf.area.height).find(|&y| cells(buf, y).contains(needle))
}

/// The rows that carry the bar of a block in column `x`.
fn bar_rows_at(buf: &Buffer, x: u16) -> Vec<u16> {
    (0..buf.area.height).filter(|&y| buf[(x, y)].symbol() == BAR).collect()
}

fn is_logo(buf: &Buffer, x: u16, y: u16) -> bool {
    let cell = &buf[(x, y)];
    matches!(cell.symbol(), "\u{2588}" | "\u{2580}" | "\u{2584}") || LOGO_TOKENS.iter().any(|t| cell.bg == bg_of(*t))
}

/// The first and last row that hold a piece of the logo.
fn logo_span(buf: &Buffer) -> Option<(u16, u16)> {
    let rows: Vec<u16> = (0..buf.area.height).filter(|&y| (0..buf.area.width).any(|x| is_logo(buf, x, y))).collect();
    Some((*rows.first()?, *rows.last()?))
}

/// `HOME_W`: the smaller of the table's 76 and the width inside the outer margin less 4.
fn home_w(size: Size) -> u16 {
    space::HOME_W_MAX.min(size.area_w() - space::HOME_W_LESS)
}

/// The column where the prompt of the first screen starts.
fn home_x(size: Size) -> u16 {
    size.outer_x() + (size.area_w() - home_w(size)) / 2
}

fn parts(home: bool) -> FrameParts {
    FrameParts {
        tail: Vec::new(),
        following: true,
        scrolled: false,
        below: 0,
        home,
        activity: ActivityState::default(),
        footer: FooterState::Keys,
    }
}

/// One draw of the whole frame on a terminal of `width` x `height` at `now`.
fn frame_buf(app: &App, parts: &FrameParts, width: u16, height: u16, now: Instant) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| frame::draw(f, app, parts, now)).unwrap();
    terminal.backend().buffer().clone()
}

/// One draw of the box into `area` on a terminal of 80 columns and `rows` rows at `now`.
fn render_box(app: &App, rows: u16, area: Rect, now: Instant) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(80, rows)).unwrap();
    terminal.draw(|f| prompt_box::draw(f, area, app, now)).unwrap();
    terminal.backend().buffer().clone()
}

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn code(name: &str) -> KeyCode {
    match name {
        "enter" => KeyCode::Enter,
        "esc" => KeyCode::Esc,
        "left" => KeyCode::Left,
        "right" => KeyCode::Right,
        other => KeyCode::Char(other.chars().next().unwrap_or(' ')),
    }
}

fn welcome(cwd: &str) -> Welcome {
    Welcome { version: "0.3.2".into(), model: None, effort: None, cwd: cwd.into(), git: None }
}

/// An app whose input holds `n` rows of text.
fn typed_rows(n: usize) -> App {
    let mut a = app();
    for _ in 1..n {
        a.input.newline();
    }
    a
}

/// An app on the first screen with `~/acme-api` as its folder and `n` rows of text.
fn homed(n: usize) -> App {
    let mut a = app();
    a.set_welcome(Some(welcome("~/acme-api")));
    a.on_event(&started("shop-api", Some("main"), PermissionMode::Manual));
    for _ in 1..n {
        a.input.newline();
    }
    a
}

/// An app that shows `cwd` on `branch`, with a session name when given.
fn footed(cwd: &str, branch: &str, name: Option<&str>) -> App {
    let mut a = app();
    a.set_welcome(Some(welcome(cwd)));
    a.on_event(&started("shop-api", Some(branch), PermissionMode::Manual));
    if let Some(name) = name {
        a.on_event(&Event::StatusNote { key: "session.name".into(), text: name.into() });
    }
    a
}

/// A welcomed app after one turn that used `input` and `cache` tokens, with the context share `ctx`.
fn after_a_turn(input: u64, cache: u64, ctx: f32) -> App {
    let mut a = app();
    a.set_welcome(Some(welcome("~/shop-api")));
    a.on_event(&started_with(Some("acme/model-large1"), Some("very-high")));
    a.on_event(&turn_started());
    a.on_event(&turn_ended());
    a.on_event(&usage(input, cache, 0.18, ctx, "acme/model-large1"));
    a
}

/// An app with a permission question of its own.
fn asking(action: &str, reason: &str) -> App {
    let mut a = app();
    a.on_event(&Event::ApprovalRequested {
        request: RequestId::from("q1"),
        call: None,
        action: action.into(),
        reason: reason.into(),
    });
    a
}

fn three_buttons() -> Vec<(char, String)> {
    vec![('y', "Once".into()), ('a', "Always".into()), ('n', "No".into())]
}

fn trust_buttons() -> Vec<(char, String)> {
    vec![('y', "Trust".into()), ('n', "Not now".into())]
}

/// An app that holds a question of the screen itself.
fn hand(title: &str, subject: &str, reason: &str, accent: Token, due: Option<Instant>) -> App {
    let mut a = app();
    a.asking = Some(Question {
        title: title.into(),
        subject: subject.into(),
        reason: reason.into(),
        buttons: three_buttons(),
        due,
        accent,
    });
    a
}

fn trusting(reason: &str) -> App {
    let mut a = homed(1);
    a.asking = Some(Question {
        title: "Trust this project?".into(),
        subject: "~/acme-api/.teff".into(),
        reason: reason.into(),
        buttons: trust_buttons(),
        due: None,
        accent: Token::Warn,
    });
    a
}

/// An app whose turn works on `detail`.
fn working(detail: &str) -> App {
    let mut a = app();
    a.on_event(&turn_started());
    a.on_event(&Event::Activity { phase: ActivityPhase::Reading, detail: Some(detail.to_owned()) });
    a
}

/// The rows of the box as letters: `t` the text, `m` the model line, `.` a blank row.
fn kinds(buf: &Buffer, h: u16) -> String {
    (0..h)
        .map(|y| {
            let row = cells(buf, y);
            if row.contains("Manual") {
                'm'
            } else if row.contains("hello") {
                't'
            } else {
                '.'
            }
        })
        .collect()
}

#[test]
fn box_rows_by_height() {
    let mut one = app();
    type_text(&mut one, "hello");
    let many = typed_rows(30);
    for (rows, shape, tall) in [(15u16, "tm", 3u16), (19, "tm", 3), (20, ".t.m", 9), (22, ".t.m.", 11), (24, ".t.m.", 12), (45, ".t.m.", 19)] {
        let h = prompt_box::height(&one, 80, rows);
        assert_eq!(usize::from(h), shape.len(), "{rows} rows: the rows of one line of text");
        let buf = render_box(&one, rows, Rect::new(0, 0, 80, h), Instant::now());
        assert_eq!(kinds(&buf, h), shape, "{rows} rows: {:?}", rows_of(&buf));
        let text = shape.find('t').unwrap() as u16;
        let model = shape.find('m').unwrap() as u16;
        assert_eq!(col_of(&cells(&buf, text), "hello"), Some(space::TEXT), "{rows} rows: the text column");
        assert_eq!(col_of(&cells(&buf, model), "Manual"), Some(space::TEXT), "{rows} rows: the model line column");
        assert_eq!(prompt_box::height(&many, 80, rows), tall, "{rows} rows: the most rows of text");
    }

    // a placeholder is shortened by words, never in the middle of a word
    let mut empty = app();
    empty.turns = 1;
    let full = "Ask anything\u{2026} \"What is the tech stack of this project?\"";
    let words: Vec<&str> = full.split_whitespace().collect();
    let h = prompt_box::height(&empty, 54, 24);
    let rows = rows_of(&render_box(&empty, 24, Rect::new(0, 0, 54, h), Instant::now()));
    let row = rows.iter().find(|r| r.contains("Ask anything")).unwrap_or_else(|| panic!("no placeholder: {rows:?}"));
    assert!(width_of(row) <= 54 - usize::from(space::GAP_R), "the placeholder stays in the box: {row:?}");
    assert!(!row.contains("project?"), "the placeholder is shortened: {row:?}");
    for word in row.split_whitespace().skip(1) {
        let whole = words.contains(&word) || word.strip_suffix('\u{2026}').is_some_and(|w| words.contains(&w));
        assert!(whole, "{word:?} is part of a word in {row:?}");
    }
}

#[test]
fn bar_is_one_sign() {
    let mut auto = app();
    auto.mode = PermissionMode::Auto;
    let mut yolo = app();
    yolo.mode = PermissionMode::Yolo;
    let mut shell = app();
    type_text(&mut shell, "!ls");
    let mut agent = app();
    agent.on_event(&Event::FocusAgent { agent: AgentId::from("worker-1") });
    let mut helper = app();
    helper.on_event(&Event::Agent {
        agent: AgentId::from("worker-1"),
        event: Box::new(Event::ApprovalRequested {
            request: RequestId::from("h1"),
            call: None,
            action: "cargo test".into(),
            reason: "runs the tests".into(),
        }),
    });
    let cases = [
        ("manual", app(), Token::Ok),
        ("auto", auto, Token::Warn),
        ("yolo", yolo, Token::Err),
        ("shell", shell, Token::Shell),
        ("agent", agent, Token::Agent),
        ("question", asking("edit src/a.rs", "writes outside the project"), Token::Warn),
        ("helper", helper, Token::Agent),
    ];
    for rows in [24u16, 15] {
        for (name, a, token) in &cases {
            let h = prompt_box::height(a, 80, rows);
            let buf = render_box(a, rows, Rect::new(0, 0, 80, h), Instant::now());
            for y in 0..h {
                assert_eq!(buf[(0, y)].symbol(), BAR, "{name} at {rows} rows: the bar of row {y}: {:?}", rows_of(&buf));
                assert_eq!(buf[(0, y)].fg, fg_of(*token), "{name} at {rows} rows: the colour of the bar of row {y}");
                let row = cells(&buf, y);
                // a button of a question has its own ground; every other cell has the ground of the box
                let buttons: Vec<std::ops::Range<u16>> = [" Once y ", " Always a ", " No n "]
                    .iter()
                    .filter_map(|b| col_of(&row, b).map(|at| at..at + b.len() as u16))
                    .collect();
                for x in 0..80 {
                    if buttons.iter().any(|b| b.contains(&x)) {
                        assert!([bg_of(Token::Line), bg_of(Token::Select)].contains(&buf[(x, y)].bg), "{name} at {rows} rows: a button at ({x}, {y})");
                    } else {
                        assert_eq!(buf[(x, y)].bg, bg_of(Token::Raised), "{name} at {rows} rows: ({x}, {y})");
                    }
                }
            }
        }
    }
}

#[test]
fn foot_row_place() {
    let a = footed("~/acme-api", "main", None);
    for (cols, rows) in [(60u16, 15u16), (80, 20), (80, 22), (80, 24), (100, 30), (188, 50)] {
        let size = Size::of(cols, rows);
        let at = format!("{cols}x{rows}");
        let buf = frame_buf(&a, &parts(false), cols, rows, Instant::now());
        let foot = row_of(&buf, COMMANDS).unwrap_or_else(|| panic!("{at}: no foot row: {:?}", rows_of(&buf)));
        assert_eq!(foot, rows - size.outer_y() - 1, "{at}: the foot row is the last row of the body");
        let row = cells(&buf, foot);
        assert_eq!(col_of(&row, "~/acme-api"), Some(size.outer_x() + space::TEXT), "{at}: the foot row starts at the text column: {row:?}");
        let end = col_of(&row, COMMANDS).unwrap() + COMMANDS.len() as u16;
        assert_eq!(end, cols - size.outer_x() - space::GAP_R, "{at}: the label ends at the text limit");
        assert_eq!(buf[(size.outer_x() + space::TEXT, foot)].fg, fg_of(Token::Dim), "{at}: the folder is dim");
        let bars = bar_rows_at(&buf, size.outer_x());
        let last = *bars.last().unwrap_or_else(|| panic!("{at}: no prompt box: {:?}", rows_of(&buf)));
        assert_eq!(foot - last - 1, size.foot_gap(), "{at}: the blank rows above the foot row: {:?}", rows_of(&buf));
        assert!((last + 1..foot).all(|y| cells(&buf, y).trim().is_empty()), "{at}: the rows above the foot row are blank");
    }
}

#[test]
fn foot_row_shrinks_in_order() {
    let a = footed(PATH, BRANCH, Some(NAME));
    let mut cut_path_only = false;
    for cols in 60..=140u16 {
        let size = Size::of(cols, 24);
        let buf = frame_buf(&a, &parts(false), cols, 24, Instant::now());
        let row = cells(&buf, 24 - size.outer_y() - 1);
        let at = format!("{cols} columns: {row:?}");
        assert!(row.contains(COMMANDS), "the label is never dropped, {at}");
        assert!(width_of(row.trim_end()) <= usize::from(cols - size.outer_x() - space::GAP_R), "the row stays inside the text limit, {at}");
        let (name, branch, path) = (row.contains(NAME), row.contains(&format!(":{BRANCH}")), row.contains(PATH));
        if !name {
            assert!(!branch, "the branch is cut before the name, {at}");
            assert!(!path, "the path is cut before the name, {at}");
        }
        if !branch {
            assert!(!path, "the path is cut before the branch, {at}");
        }
        cut_path_only |= name && branch && !path && row.contains("\u{2026}/");
        if cols == 140 {
            assert!(name && branch && path, "everything fits, {at}");
        }
        if cols == 60 {
            assert!(!name, "the name is the first to go when nothing else is left to cut, {at}");
        }
    }
    assert!(cut_path_only, "somewhere the path loses its front parts while the name and the branch stay");
}

/// Runs `git args` in `dir`; its output when it succeeds.
fn git_out(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

#[test]
fn commit_instead_of_a_branch() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    if git_out(&repo, &["init", "-q", "-b", "main"]).is_none() {
        // no git on PATH: nothing to read
        return;
    }
    std::fs::write(repo.join("a.txt"), "a").unwrap();
    assert!(git_out(&repo, &["add", "."]).is_some());
    assert!(git_out(&repo, &["commit", "-q", "-m", "one"]).is_some());
    assert_eq!(git::read(&repo).map(|s| s.branch), Some("main".to_owned()), "a branch shows its name");
    let sha = git_out(&repo, &["rev-parse", "HEAD"]).expect("a commit");
    assert!(git_out(&repo, &["checkout", "-q", "--detach"]).is_some());
    let state = git::read(&repo).expect("a detached worktree has a git state");
    assert_eq!(state.branch, sha[..7], "no branch: the first 7 characters of the commit");
}

#[test]
fn unknown_window_in_tokens() {
    let unknown = after_a_turn(20_000, 11_000, -1.0);
    let known = after_a_turn(20_000, 11_000, 0.05);
    for (name, a, tail) in [("unknown", &unknown, "31k tokens \u{b7} $0.18"), ("known", &known, "5% context \u{b7} $0.18")] {
        let h = prompt_box::height(a, 80, 24);
        let rows = rows_of(&render_box(a, 24, Rect::new(0, 0, 80, h), Instant::now()));
        let model = rows.iter().find(|r| r.contains("Manual")).unwrap_or_else(|| panic!("{name}: no model line: {rows:?}"));
        assert!(model.ends_with(tail), "{name}: the context and the cost at the right: {model:?}");
        assert_eq!(width_of(model), 80 - usize::from(space::GAP_R), "{name}: the right part ends at the text limit: {model:?}");
        if name == "unknown" {
            assert!(!rows.iter().any(|r| r.contains('%')), "an unknown window shows no percent: {rows:?}");
        }
    }
}

#[test]
fn working_line_columns() {
    let detail = "src/http/retry.rs";
    let a = working(detail);
    let since = a.turn.as_ref().expect("a turn runs").since;
    let (cols, rows) = (100u16, 30u16);
    let x0 = Size::of(cols, rows).outer_x();
    let buf = frame_buf(&a, &parts(false), cols, rows, since + Duration::from_secs(14));
    let y = row_of(&buf, "eading").unwrap_or_else(|| panic!("no working line: {:?}", rows_of(&buf)));
    let row = cells(&buf, y);
    let phase = col_of(&row, "eading").unwrap() - 1;
    assert_eq!(phase, x0 + space::TEXT, "the phase stands at the text column: {row:?}");
    let mark = buf[(x0 + space::MARK, y)].symbol().chars().next().unwrap_or(' ');
    assert!(('\u{2800}'..='\u{28ff}').contains(&mark), "the moving mark stands in the mark column: {row:?}");
    assert_eq!(buf[(phase - 1, y)].symbol(), " ", "a blank column follows the mark: {row:?}");
    assert!(buf[(phase, y)].modifier.contains(Modifier::BOLD), "the phase is bold");
    let at = col_of(&row, detail).expect("the detail");
    assert_eq!(at, phase + 8, "one blank column between the phase and the detail: {row:?}");
    assert_eq!(buf[(at, y)].fg, fg_of(Token::Dim), "the detail is dim");
    assert!(row.contains(&format!("{detail}   14s")), "the time follows the detail: {row:?}");
    let hint = col_of(&row, HINT).unwrap_or_else(|| panic!("no hint: {row:?}"));
    assert_eq!(hint + HINT.len() as u16, cols - x0 - space::GAP_R, "the hint ends at the text limit: {row:?}");
    let top = bar_rows_at(&buf, x0)[0];
    assert_eq!(y + 2, top, "one blank row between the working line and the prompt: {:?}", rows_of(&buf));
}

#[test]
fn working_line_is_never_cut() {
    let (cols, rows) = (60u16, 24u16);
    let x0 = Size::of(cols, rows).outer_x();

    // when the row is short the hint goes first
    let short = "src/transport/retry_policy.rs";
    let a = working(short);
    let now = a.turn.as_ref().expect("a turn runs").since + Duration::from_secs(14);
    let buf = frame_buf(&a, &parts(false), cols, rows, now);
    let row = cells(&buf, row_of(&buf, "eading").unwrap_or_else(|| panic!("no working line: {:?}", rows_of(&buf))));
    assert!(row.contains(short) && row.contains("14s"), "the detail and the time stay: {row:?}");
    assert!(!row.contains(HINT), "the hint goes first: {row:?}");

    // the longest detail wraps once and is shown whole
    let long = "the retry policy and the backoff settings of the http2 transport layer";
    let a = working(long);
    let now = a.turn.as_ref().expect("a turn runs").since + Duration::from_secs(14);
    let buf = frame_buf(&a, &parts(false), cols, rows, now);
    let first = row_of(&buf, "eading").unwrap_or_else(|| panic!("no working line: {:?}", rows_of(&buf)));
    let top = bar_rows_at(&buf, x0)[0];
    let line: Vec<String> = (first..top).map(|y| cells(&buf, y)).collect();
    let flat: String = line.concat().split_whitespace().collect();
    let want: String = long.split_whitespace().collect();
    assert!(flat.contains(&want), "the whole detail is shown: {line:?}");
    assert!(!line.iter().any(|r| r.contains('\u{2026}')), "nothing is cut with a sign: {line:?}");
    assert!(!flat.contains("ctrl+c"), "no hint on a row this short: {line:?}");
    assert!(line.iter().filter(|r| !r.trim().is_empty()).count() <= 2, "the detail wraps once: {line:?}");
}

#[test]
fn question_has_buttons() {
    let t0 = Instant::now();
    let mut a = asking("git push origin main", "pushes outside the machine");
    a.ask_choice = Some(1);
    a.ask_since = None;
    let h = prompt_box::height(&a, 80, 24);
    let buf = render_box(&a, 24, Rect::new(0, 0, 80, h), t0);
    let rows = rows_of(&buf);
    let text = rows.join("\n");
    for want in ["Allow this?", "git push origin main", "pushes outside the machine", " Once y ", " Always a ", " No n"] {
        assert!(text.contains(want), "{want:?} in {rows:?}");
    }
    assert!(!text.contains("Permission required") && !text.contains("Allow once"), "the old words are gone: {rows:?}");
    assert_eq!(rows.iter().position(|r| r.contains("Allow this?")), Some(1), "the padding row, then the title: {rows:?}");
    assert_eq!(col_of(&cells(&buf, 1), "Allow this?"), Some(space::TEXT), "the title at the text column");
    assert!(buf[(space::TEXT, 1)].modifier.contains(Modifier::BOLD), "the title is bold");
    assert_eq!(buf[(0, 1)].fg, fg_of(Token::Warn), "the bar is yellow");
    let buttons = h - 2;
    assert!(rows[usize::from(buttons)].contains(" Once y "), "the buttons are the last row but the padding: {rows:?}");
    assert!(rows[usize::from(h - 3)].trim_start_matches(BAR).is_empty(), "a blank row before the buttons: {rows:?}");
    assert!(rows[usize::from(h - 1)].trim_start_matches(BAR).is_empty(), "the padding row below: {rows:?}");
    assert!(rows[2..usize::from(h - 3)].iter().any(|r| r.contains("git push origin main")), "the command is in the text rows: {rows:?}");
    assert!(rows[2..usize::from(h - 3)].iter().any(|r| r.contains("pushes outside the machine")), "the reason is in the text rows: {rows:?}");

    // three buttons two columns apart, the chosen one on its tint
    let row = cells(&buf, buttons);
    let (once, always, no) = (col_of(&row, " Once y "), col_of(&row, " Always a "), col_of(&row, " No n "));
    assert_eq!(once, Some(space::TEXT), "the first button starts at the text column: {row:?}");
    assert_eq!(always, Some(space::TEXT + 8 + space::BUTTON), "two columns between the buttons: {row:?}");
    assert_eq!(no, Some(space::TEXT + 8 + space::BUTTON + 10 + space::BUTTON), "two columns between the buttons: {row:?}");
    assert_eq!(buf[(always.unwrap() + 1, buttons)].bg, bg_of(Token::Select), "the chosen one is on the tint");
    assert_eq!(buf[(once.unwrap() + 1, buttons)].bg, bg_of(Token::Line), "the others are on the line ground");
    assert_eq!(buf[(no.unwrap() + 1, buttons)].bg, bg_of(Token::Line), "the others are on the line ground");
    assert_eq!(buf[(once.unwrap() + 8, buttons)].bg, bg_of(Token::Raised), "the gap between two buttons is the ground of the box");

    // the first button counts as chosen only after 300 ms
    a.ask_choice = None;
    a.ask_since = Some(t0);
    let early = render_box(&a, 24, Rect::new(0, 0, 80, h), t0 + Duration::from_millis(100));
    assert_eq!(early[(once.unwrap() + 1, buttons)].bg, bg_of(Token::Line), "no button is chosen in the first 300 ms");
    let late = render_box(&a, 24, Rect::new(0, 0, 80, h), t0 + Duration::from_millis(400));
    assert_eq!(late[(once.unwrap() + 1, buttons)].bg, bg_of(Token::Select), "the first button is chosen after 300 ms");

    // a second question waits behind the first
    a.on_event(&Event::ApprovalRequested {
        request: RequestId::from("q2"),
        call: None,
        action: "edit src/b.rs".into(),
        reason: "writes".into(),
    });
    let rows = rows_of(&render_box(&a, 24, Rect::new(0, 0, 80, prompt_box::height(&a, 80, 24)), t0));
    assert!(rows.iter().any(|r| r.contains("Allow this?") && r.contains("+1 waiting")), "{rows:?}");

    // a command of many rows is shown whole as far as six rows, the last one ends in the key to read it
    let command = (0..120).map(|i| format!("word{i:03}")).collect::<Vec<_>>().join(" ");
    let long = asking(&command, "");
    let h = prompt_box::height(&long, 80, 24);
    assert_eq!(h, 11, "padding, title, six rows, blank, buttons, padding");
    let rows = rows_of(&render_box(&long, 24, Rect::new(0, 0, 80, h), t0));
    assert!(rows[2].contains("word000 word001"), "the command wraps: {rows:?}");
    assert!(rows[7].ends_with("ctrl+o read all"), "the sixth row ends in the key: {rows:?}");
    assert!(!rows.iter().any(|r| r.contains('\u{2026}')), "nothing is cut with a sign: {rows:?}");
}

#[test]
fn question_at_60x15() {
    let command = "cargo test --workspace --all-features --no-fail-fast -- --nocapture retry::stops_at_the_limit";
    let a = asking(command, "runs a command that can change files");
    let (cols, rows) = (60u16, 15u16);
    let size = Size::of(cols, rows);
    let buf = frame_buf(&a, &parts(false), cols, rows, Instant::now());
    let at = rows_of(&buf);
    let title = row_of(&buf, "Allow this?").unwrap_or_else(|| panic!("no title: {at:?}"));
    let buttons = row_of(&buf, " Once y ").unwrap_or_else(|| panic!("no buttons: {at:?}"));
    let foot = row_of(&buf, COMMANDS).unwrap_or_else(|| panic!("no foot row: {at:?}"));
    let bars = bar_rows_at(&buf, size.outer_x());
    assert_eq!(bars.first(), Some(&title), "no padding above the title in under 20 rows: {at:?}");
    assert_eq!(bars.last(), Some(&buttons), "no padding below the buttons in under 20 rows: {at:?}");
    assert_eq!(foot, buttons + 1, "the foot row follows the box: {at:?}");
    let text: Vec<String> = (title + 1..buttons).map(|y| cells(&buf, y).replace(BAR, " ")).filter(|r| !r.trim().is_empty()).collect();
    assert!(text.len() >= 2, "the command wraps over rows: {at:?}");
    let flat: String = text.concat().split_whitespace().collect();
    assert!(flat.contains(&command.split_whitespace().collect::<String>()), "the whole command is shown: {text:?}");
    assert!(flat.contains(&"runs a command that can change files".split_whitespace().collect::<String>()), "and the reason: {text:?}");
    assert!(!text.iter().any(|r| r.contains('\u{2026}')), "nothing is cut with a sign: {text:?}");
    for row in &text {
        let first = row.chars().position(|c| c != ' ').unwrap() as u16;
        assert!(first >= size.outer_x() + space::TEXT, "the text starts at the text column or after it: {row:?}");
    }
}

#[test]
fn question_keys() {
    let q = Question {
        title: "Allow this?".into(),
        subject: "git push".into(),
        reason: "pushes".into(),
        buttons: three_buttons(),
        due: None,
        accent: Token::Warn,
    };
    let t0 = Instant::now();
    let later = t0 + Duration::from_millis(400);
    // after the first 300 ms: the letters, the arrows and enter; the first button counts as chosen
    for (name, choice, want) in [
        ("y", None, QuestionKey::Press('y')),
        ("Y", Some(2), QuestionKey::Press('y')),
        ("a", None, QuestionKey::Press('a')),
        ("n", Some(0), QuestionKey::Press('n')),
        ("x", Some(1), QuestionKey::Ignored),
        ("esc", Some(1), QuestionKey::Ignored),
        ("esc", None, QuestionKey::Ignored),
        ("right", None, QuestionKey::Move(1)),
        ("left", None, QuestionKey::Move(2)),
        ("right", Some(2), QuestionKey::Move(0)),
        ("left", Some(0), QuestionKey::Move(2)),
        ("right", Some(0), QuestionKey::Move(1)),
        ("enter", None, QuestionKey::Press('y')),
        ("enter", Some(1), QuestionKey::Press('a')),
        ("enter", Some(2), QuestionKey::Press('n')),
    ] {
        for since in [None, Some(t0)] {
            assert_eq!(question_key(&q, choice, since, press(code(name)), later), want, "{name} with the choice {choice:?} since {since:?}");
        }
    }
    // in the first 300 ms every key is ignored
    for ms in [0u64, 100, 299] {
        for name in ["y", "a", "n", "enter", "right", "left"] {
            for choice in [None, Some(1)] {
                let key = question_key(&q, choice, Some(t0), press(code(name)), t0 + Duration::from_millis(ms));
                assert_eq!(key, QuestionKey::Ignored, "{name} with the choice {choice:?} after {ms} ms");
            }
        }
    }

    // on the screen: a key right after the question came up answers nothing
    let mut screen = H43::new(80, 24);
    screen.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    screen.event(&Event::ApprovalRequested {
        request: RequestId::from("q1"),
        call: None,
        action: "git push origin main".into(),
        reason: "pushes outside the machine".into(),
    });
    assert!(screen.app.ask_since.is_some(), "the question knows when it came up");
    assert!(screen.key(press(code("y"))).is_empty(), "a key in the first 300 ms answers nothing");
    assert_eq!(screen.app.approvals.len(), 1, "the question still waits");
    screen.app.ask_since = None;
    assert!(screen.key(press(code("esc"))).is_empty(), "esc never answers");
    assert_eq!(screen.app.approvals.len(), 1, "the question still waits after esc");
    let ops = screen.key(press(code("enter")));
    assert!(matches!(ops.as_slice(), [Op::Approval { decision: ApprovalDecision::AllowOnce, .. }]), "enter presses the first button: {ops:?}");
    screen.event(&Event::ApprovalRequested {
        request: RequestId::from("q2"),
        call: None,
        action: "rm -rf build".into(),
        reason: "deletes files".into(),
    });
    screen.app.ask_since = None;
    let ops = screen.key(press(code("n")));
    assert!(matches!(ops.as_slice(), [Op::Approval { decision: ApprovalDecision::Deny, .. }]), "the letter answers: {ops:?}");
}

#[test]
fn helper_question_has_time_left() {
    let t0 = Instant::now();
    let a = hand("worker-1 asks", "cargo test --workspace", "runs the tests", Token::Agent, Some(t0 + Duration::from_secs(100)));
    let h = prompt_box::height(&a, 80, 24);
    for (secs, left) in [(0u64, "1:40 left"), (95, "0:05 left")] {
        let buf = render_box(&a, 24, Rect::new(0, 0, 80, h), t0 + Duration::from_secs(secs));
        let rows = rows_of(&buf);
        let title = rows.iter().position(|r| r.contains("worker-1 asks")).unwrap_or_else(|| panic!("no title: {rows:?}"));
        assert!(rows[title].ends_with(left), "{left:?} at the right of the title: {:?}", rows[title]);
        assert_eq!(width_of(&rows[title]), 80 - usize::from(space::GAP_R), "the time ends at the text limit: {:?}", rows[title]);
        let at = col_of(&rows[title], left).unwrap();
        let fg = buf[(at, title as u16)].fg;
        if secs == 0 {
            assert_ne!(fg, fg_of(Token::Warn), "plenty of time is not yellow");
        } else {
            assert_eq!(fg, fg_of(Token::Warn), "the last seconds are yellow");
        }
        assert_eq!(buf[(0, title as u16)].fg, fg_of(Token::Agent), "the bar of a helper is purple");
    }

    // the title and the deadline come from the helper's events
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64;
    let mut e = app();
    e.on_event(&Event::Agent {
        agent: AgentId::from("worker-1"),
        event: Box::new(Event::ApprovalRequested {
            request: RequestId::from("h1"),
            call: None,
            action: "cargo test".into(),
            reason: "runs the tests".into(),
        }),
    });
    e.on_event(&Event::AgentMessage {
        message: MessageInfo {
            id: 7,
            from: AgentId::from("worker-1"),
            to: "orchestrator".into(),
            kind: MessageKind::Question,
            task: None,
            subject: "which file".into(),
            blocking: true,
            status: MessageStatus::Open,
            decision: None,
            decided_by: None,
            default_applied: false,
            due_ms: None,
        },
    });
    let q = e.question().expect("a question");
    assert_eq!(q.title, "worker-1 asks");
    assert_eq!(q.due, None, "no deadline before the event that carries it");
    e.on_event(&Event::ReplyDeadline { id: "7".into(), until_ms: now_ms + 30_000 });
    let due = e.question().and_then(|q| q.due);
    assert!(due.is_some(), "the deadline of the helper comes with its event");
    let left = due.unwrap().saturating_duration_since(Instant::now());
    assert!(left > Duration::from_secs(20) && left <= Duration::from_secs(31), "about 30 seconds left: {left:?}");
}

#[test]
fn trust_question() {
    let items = ["2 hooks that run commands", "1 server that can run commands", "3 skills"];
    let a = trusting(&items.join("\n"));
    let (cols, rows) = (100u16, 30u16);
    let size = Size::of(cols, rows);
    let px = home_x(size);
    let buf = frame_buf(&a, &parts(true), cols, rows, Instant::now());
    let at = rows_of(&buf);
    let bars = bar_rows_at(&buf, px);
    let top = *bars.first().unwrap_or_else(|| panic!("no box where the prompt stands: {at:?}"));
    assert!(!at.iter().any(|r| r.contains("Ask anything")), "the question stands in the place of the prompt: {at:?}");
    let title = row_of(&buf, "Trust this project?").unwrap_or_else(|| panic!("no title: {at:?}"));
    assert_eq!(title, top + size.prompt_top(), "the title is the first row inside the padding: {at:?}");
    assert_eq!(col_of(&cells(&buf, title), "Trust this project?"), Some(px + space::TEXT), "the title is at the text column of the box");
    let rows_at: Vec<u16> = items.iter().map(|w| row_of(&buf, w).unwrap_or_else(|| panic!("no row for {w:?}: {at:?}"))).collect();
    assert!(title < rows_at[0] && rows_at[0] < rows_at[1] && rows_at[1] < rows_at[2], "one row for each thing the project adds, in order: {at:?}");
    let buttons = row_of(&buf, " Trust y ").unwrap_or_else(|| panic!("no buttons: {at:?}"));
    assert!(rows_at[2] < buttons && buttons <= *bars.last().unwrap(), "the buttons are in the box, under the rows: {at:?}");
    let row = cells(&buf, buttons);
    let trust = col_of(&row, " Trust y ").unwrap();
    assert_eq!(trust, px + space::TEXT, "the first button starts at the text column: {row:?}");
    assert_eq!(col_of(&row, " Not now n "), Some(trust + 9 + space::BUTTON), "two columns between the two buttons: {row:?}");
    assert_eq!(buf[(trust + 1, buttons)].bg, bg_of(Token::Select), "the first button is chosen");
    assert_eq!(buf[(trust + 9 + space::BUTTON + 1, buttons)].bg, bg_of(Token::Line), "the other is not");
    assert_eq!(buf[(px, top)].symbol(), BAR, "the bar of the box");
    assert_eq!(buf[(px, top)].fg, fg_of(Token::Warn), "a question has the yellow bar");
    let foot = row_of(&buf, COMMANDS).unwrap_or_else(|| panic!("no foot row: {at:?}"));
    assert!(foot > *bars.last().unwrap(), "the foot row stays under the question: {at:?}");
}

/// One first screen at `cols` x `rows`: the logo, the prompt and the foot row as the table places them.
fn check_home(a: &App, cols: u16, rows: u16, want: Logo) {
    let size = Size::of(cols, rows);
    let at = format!("{cols}x{rows}");
    let buf = frame_buf(a, &parts(true), cols, rows, Instant::now());
    let px = home_x(size);
    let bars = bar_rows_at(&buf, px);
    let top = *bars.first().unwrap_or_else(|| panic!("{at}: no prompt: {:?}", rows_of(&buf)));
    let bottom = *bars.last().unwrap();
    let height = bottom - top + 1;
    assert_eq!(usize::from(height), bars.len(), "{at}: the prompt is one block: {:?}", rows_of(&buf));
    let logo = size.logo(height);
    assert_eq!(logo, want, "{at}: the logo for a prompt of {height} rows");
    let total = logo.rows() + logo.gap() + height + logo.below();
    let first = size.outer_y() + size.area_h().saturating_sub(total) / 2;
    match logo_span(&buf) {
        Some(span) => assert_eq!(span, (first, (first + logo.rows()).saturating_sub(1)), "{at}: the rows of the logo: {:?}", rows_of(&buf)),
        None => assert_eq!(logo, Logo::Hidden, "{at}: no logo drawn: {:?}", rows_of(&buf)),
    }
    assert_eq!(top, first + logo.rows() + logo.gap(), "{at}: the prompt stands under the logo and its gap");
    assert_eq!(buf[(px + home_w(size) - 1, top)].bg, bg_of(Token::Raised), "{at}: the prompt is as wide as the table says");
    assert_ne!(buf[(px + home_w(size), top)].bg, bg_of(Token::Raised), "{at}: and not wider");
    let foot = cells(&buf, bottom + logo.below());
    assert_eq!(col_of(&foot, "~/acme-api"), Some(px + space::TEXT), "{at}: the foot row is under the prompt at the text column: {foot:?}");
    assert!(foot.contains(COMMANDS), "{at}: {foot:?}");
}

#[test]
fn home_steps() {
    check_home(&homed(1), 100, 30, Logo::Big);
    check_home(&homed(1), 80, 24, Logo::Big);
    check_home(&homed(1), 80, 20, Logo::Big);
    check_home(&homed(1), 60, 15, Logo::Big);
    check_home(&homed(2), 60, 15, Logo::Small);
    check_home(&homed(6), 80, 24, Logo::Small);
    let crowded = (1..=6).map(|i| format!("{i} thing that runs commands")).collect::<Vec<_>>().join("\n");
    check_home(&trusting(&crowded), 60, 15, Logo::Hidden);
}

#[test]
fn home_notice() {
    let (cols, rows) = (100u16, 30u16);
    let size = Size::of(cols, rows);
    let px = home_x(size);
    let mut a = homed(1);
    let calm = frame_buf(&a, &parts(true), cols, rows, Instant::now());
    let foot = row_of(&calm, COMMANDS).expect("the foot row");
    let now = Instant::now();
    a.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL), now);
    let buf = frame_buf(&a, &parts(true), cols, rows, now);
    let at = rows_of(&buf);
    assert_eq!(row_of(&buf, NOTICE), Some(foot), "the notice stands under the prompt, in the place of the foot row: {at:?}");
    assert_eq!(col_of(&cells(&buf, foot), NOTICE), Some(px + space::TEXT), "the notice starts at the text column of the prompt: {at:?}");
    assert_eq!(buf[(px + space::TEXT, foot)].fg, fg_of(Token::Warn), "a notice of warning tone is yellow");
    assert!(cells(&buf, foot + 1).trim().is_empty(), "nothing is drawn under the notice: {at:?}");
}

#[test]
fn name_in_the_foot_row() {
    let size = Size::of(80, 24);
    let foot = 24 - size.outer_y() - 1;
    let x = size.outer_x() + space::TEXT;
    let named = footed("~/acme-api", "main", Some("payments"));
    let buf = frame_buf(&named, &parts(false), 80, 24, Instant::now());
    let row = cells(&buf, foot);
    assert_eq!(col_of(&row, "payments \u{b7} ~/acme-api:main"), Some(x), "the name stands first, then the folder and the branch: {row:?}");
    assert!(buf[(x, foot)].modifier.contains(Modifier::BOLD), "the name is bold");
    assert!(!buf[(x + 11, foot)].modifier.contains(Modifier::BOLD), "the folder is not");
    assert!(row.contains(COMMANDS), "{row:?}");

    let mut plain = footed("~/acme-api", "main", None);
    let buf = frame_buf(&plain, &parts(false), 80, 24, Instant::now());
    let row = cells(&buf, foot);
    assert_eq!(col_of(&row, "~/acme-api:main"), Some(x), "without a name the folder stands first: {row:?}");
    assert!(!row.contains('\u{b7}'), "and there is no separator: {row:?}");

    // a name that is taken back leaves the same row
    plain.on_event(&Event::StatusNote { key: "session.name".into(), text: "payments".into() });
    plain.on_event(&Event::StatusNote { key: "session.name".into(), text: String::new() });
    let buf = frame_buf(&plain, &parts(false), 80, 24, Instant::now());
    assert_eq!(col_of(&cells(&buf, foot), "~/acme-api:main"), Some(x), "the name is gone");
}
