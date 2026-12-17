//! Frozen tests of the prompt box, the permission question that takes its place, the foot row and the terminal hand-over.

use std::cell::RefCell;
use std::io::{self, Write};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::{AgentId, ApprovalDecision, Event, PermissionMode, RequestId};
use tokio::sync::mpsc;
use unicode_width::UnicodeWidthStr;

use super::vt::{Rig, has, input_box};
use super::{app, started, started_with, turn_ended, turn_started, type_text, usage};
use crate::tui::activity;
use crate::tui::alt;
use crate::tui::app::App;
use crate::tui::handover::{self, Keys};
use crate::tui::prompt::{AskKey, ask_key};
use crate::tui::prompt_box;
use crate::tui::theme::{self, Depth, Token};
use crate::tui::welcome::Welcome;

const LONG_CWD: &str = "~/work/clients/acme-corp/projects/shop-api-service";

fn fg_of(token: Token) -> Color {
    theme::color_at(token, theme::depth(), true).unwrap_or(Color::Reset)
}

fn bg_of(token: Token) -> Color {
    theme::color_at(token, theme::depth(), false).unwrap_or(Color::Reset)
}

fn cells(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn rows_of(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height).map(|y| cells(buf, y).trim_end().to_owned()).collect()
}

fn line_text(line: &RLine<'static>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn span_with<'a>(line: &'a RLine<'static>, needle: &str) -> &'a RSpan<'static> {
    line.spans.iter().find(|s| s.content.contains(needle)).unwrap_or_else(|| panic!("no span holds {needle:?}: {line:?}"))
}

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// The cells of one draw of the box into `area` on a terminal of `width` x `height`.
fn render(app: &App, width: u16, height: u16, area: Rect) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| prompt_box::draw(f, area, app, Instant::now())).unwrap();
    terminal.backend().buffer().clone()
}

/// The text rows of one draw of the box over the top `rows` rows of an 80 column terminal.
fn drawn(app: &App, rows: u16) -> Vec<String> {
    rows_of(&render(app, 80, rows + 4, Rect::new(0, 0, 80, rows)))
}

fn press(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

/// An app whose input holds `n` rows of text.
fn typed_rows(n: usize) -> App {
    let mut a = app();
    for _ in 1..n {
        a.input.newline();
    }
    a
}

/// An app with the welcome box set before the session started, so the effort and the folder are known.
fn welcomed(cwd: &str) -> App {
    let mut a = app();
    a.set_welcome(Some(Welcome { version: "0.3.1".into(), model: None, effort: None, cwd: cwd.into(), git: None }));
    a.on_event(&started_with(Some("acme/model-large1"), Some("very-high")));
    a
}

/// A welcomed app after one turn, with the context share `ctx` and the cost `$0.18`.
fn after_a_turn(ctx: f32) -> App {
    let mut a = welcomed("~/shop-api");
    a.on_event(&turn_started());
    a.on_event(&turn_ended());
    a.on_event(&usage(38, 62, 0.18, ctx, "acme/model-large1"));
    a
}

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

#[test]
fn bar_colour_follows_the_mode() {
    let mut manual = app();
    assert_eq!(prompt_box::accent(&manual), Token::Ok, "manual");
    manual.mode = PermissionMode::Auto;
    assert_eq!(prompt_box::accent(&manual), Token::Warn, "auto");
    manual.mode = PermissionMode::Yolo;
    assert_eq!(prompt_box::accent(&manual), Token::Err, "yolo");
    let mut shell = app();
    type_text(&mut shell, "!ls");
    assert_eq!(prompt_box::accent(&shell), Token::Shell, "shell input");
    let mut agent = app();
    agent.on_event(&Event::FocusAgent { agent: AgentId::from("worker-1") });
    assert_eq!(prompt_box::accent(&agent), Token::Agent, "a focused agent");
}

#[test]
fn box_is_a_raised_panel_with_a_foot() {
    let mut a = app();
    type_text(&mut a, "hello");
    let area = Rect::new(4, 2, 60, 6);
    let buf = render(&a, 80, 12, area);
    for y in area.top()..area.bottom() {
        assert_eq!(buf[(area.x, y)].symbol(), "\u{2503}", "the bar of row {y} is one sign: {:?}", cells(&buf, y));
        assert_eq!(buf[(area.x, y)].fg, fg_of(Token::Ok), "the bar of row {y} follows the mode");
        for x in area.left()..area.right() {
            assert_eq!(buf[(x, y)].bg, bg_of(Token::Raised), "({x}, {y})");
        }
    }
    assert!(rows_of(&buf).iter().any(|r| r.contains("hello")), "the text is in the box");
}

#[test]
fn height_grows_and_stops() {
    let one = typed_rows(1);
    let many = typed_rows(30);
    assert_eq!(prompt_box::height(&one, 80, 45), 5, "one row of text, the blank row before the model line, two padding rows");
    assert_eq!(prompt_box::height(&one, 80, 22), 5, "the same from 22 rows");
    assert_eq!(prompt_box::height(&one, 80, 20), 4, "one padding row less under 22 rows");
    assert_eq!(prompt_box::height(&typed_rows(3), 80, 45), 7, "three rows of text");
    assert_eq!(prompt_box::height(&many, 80, 45), 19, "at most a third of 45 rows, 15, plus 4");
    assert_eq!(prompt_box::height(&many, 80, 24), 12, "8 rows of text plus 4");
    assert_eq!(prompt_box::height(&many, 80, 22), 11, "7 rows of text plus 4");
    assert_eq!(prompt_box::height(&many, 80, 20), 9, "6 rows of text plus 3");
    assert_eq!(prompt_box::height(&many, 80, 19), 3, "2 rows of text plus 1 under 20 rows");
    assert_eq!(prompt_box::height(&many, 80, 16), 3, "2 rows of text plus 1 at 16 rows");
    assert_eq!(prompt_box::height(&one, 80, 16), 2, "one row of text plus 1 at 16 rows");
}

#[test]
fn meta_row_drops_parts_in_order() {
    let before = welcomed("~/shop-api");
    let row = line_text(&prompt_box::meta_row(&before, 100));
    assert!(row.contains("Manual \u{b7} model-large1 \u{b7} very-high"), "{row:?}");
    assert!(!row.contains("context") && !row.contains('$'), "no share and no cost before the first turn: {row:?}");

    let ran = after_a_turn(0.05);
    let full = prompt_box::meta_row(&ran, 100);
    let text = line_text(&full);
    assert!(text.contains("Manual \u{b7} model-large1 \u{b7} very-high"), "{text:?}");
    assert!(text.trim_end().ends_with("5% context \u{b7} $0.18"), "the share and the cost at the right: {text:?}");
    assert!(!text.contains("acme"), "the provider is not shown: {text:?}");
    assert!(width_of(&text) <= 100, "{text:?}");
    assert_eq!(span_with(&full, "Manual").style.fg, Some(fg_of(Token::Ok)), "the mode word takes the accent");
    assert_eq!(span_with(&full, "model-large1").style.fg, None, "the model is plain");
    assert_eq!(span_with(&full, "very-high").style.fg, Some(fg_of(Token::Warn)), "the effort is yellow");
    assert_eq!(span_with(&full, "$0.18").style.fg, Some(fg_of(Token::Dim)), "the cost is dim");

    let no_cost = line_text(&prompt_box::meta_row(&ran, 50));
    assert!(no_cost.contains("Manual \u{b7} model-large1 \u{b7} very-high"), "{no_cost:?}");
    assert!(no_cost.contains("5% context") && !no_cost.contains("$0.18"), "the cost goes first: {no_cost:?}");
    assert!(width_of(&no_cost) <= 50, "{no_cost:?}");

    let no_effort = line_text(&prompt_box::meta_row(&ran, 34));
    assert!(no_effort.contains("Manual \u{b7} model-large1") && !no_effort.contains("very-high"), "the effort goes second: {no_effort:?}");
    assert!(no_effort.contains("5% context") && !no_effort.contains("$0.18"), "{no_effort:?}");
    assert!(width_of(&no_effort) <= 34, "{no_effort:?}");

    let cut = line_text(&prompt_box::meta_row(&ran, 20));
    assert!(cut.contains("Manual") && cut.contains('\u{2026}'), "the model is cut with an ellipsis: {cut:?}");
    assert!(!cut.contains("model-large1") && !cut.contains("context"), "the share goes, then the model is cut: {cut:?}");
    assert!(width_of(&cut) <= 20, "{cut:?}");

    for (ctx, percent, token) in [(0.691, "69%", Token::Dim), (0.701, "70%", Token::Warn), (0.901, "90%", Token::Err)] {
        let row = prompt_box::meta_row(&after_a_turn(ctx), 100);
        let share = span_with(&row, "% context");
        assert!(share.content.contains(percent), "{share:?}");
        assert_eq!(share.style.fg, Some(fg_of(token)), "the share at {percent}");
    }
}

#[test]
fn placeholder_changes_and_hides() {
    let examples = ["Fix a TODO in the codebase", "What is the tech stack of this project?", "Fix the failing tests"];
    for turns in 0..4u32 {
        let mut a = app();
        a.turns = turns;
        let want = format!("Ask anything\u{2026} \"{}\"", examples[turns as usize % 3]);
        let rows = drawn(&a, 6);
        assert!(rows.iter().any(|r| r.contains(&want)), "turn {turns}: {want:?} in {rows:?}");
    }
    let mut typed = app();
    type_text(&mut typed, "x");
    let rows = drawn(&typed, 6);
    assert!(!rows.iter().any(|r| r.contains("Ask anything")), "the example goes after one character: {rows:?}");
    assert!(rows.iter().any(|r| r.contains('x')), "{rows:?}");

    let mut shell = app();
    type_text(&mut shell, "!");
    let rows = drawn(&shell, 6);
    assert!(rows.iter().any(|r| r.contains("Run a command\u{2026} \"git status\"")), "{rows:?}");
    assert!(!rows.iter().any(|r| r.contains("Ask anything")), "{rows:?}");

    let mut agent = app();
    agent.on_event(&Event::FocusAgent { agent: AgentId::from("worker-1") });
    let rows = drawn(&agent, 6);
    assert!(rows.iter().any(|r| r.contains("Message worker-1\u{2026}")), "{rows:?}");
}

/// An app that shows `LONG_CWD` on `main`, with a subagent running when `running`.
fn footed(running: bool) -> App {
    let mut a = app();
    a.set_welcome(Some(Welcome { version: "0.3.1".into(), model: None, effort: None, cwd: LONG_CWD.into(), git: None }));
    a.on_event(&started("shop-api", Some("main"), PermissionMode::Manual));
    if running {
        a.on_event(&Event::SubagentStarted {
            agent: AgentId::from("worker-1"),
            role: teff_core::protocol::Role::Worker,
            task: None,
            session: None,
        });
    }
    a
}

#[test]
fn foot_row_drops_parts_in_order() {
    let left = format!("{LONG_CWD}:main");
    let idle = footed(false);
    let text = line_text(&prompt_box::foot_row(&idle, 140));
    assert!(text.contains(&left) && text.contains("/ commands"), "{text:?}");
    assert!(!text.contains("ctrl+t"), "nothing runs, so no count and no key: {text:?}");
    assert_eq!(span_with(&prompt_box::foot_row(&idle, 140), ":main").style.fg, Some(fg_of(Token::Dim)), "the folder is dim");
    assert_eq!(span_with(&prompt_box::foot_row(&idle, 140), "commands").style.fg, Some(fg_of(Token::Dim)), "the label is dim");
    let text = line_text(&prompt_box::foot_row(&idle, 60));
    assert!(text.contains("/ commands"), "the label is never dropped: {text:?}");
    assert!(text.contains("\u{2026}/") && text.contains(":main"), "the folder loses its front parts, the branch stays: {text:?}");
    assert!(!text.contains("~/work/clients"), "the folder is cut from its start: {text:?}");
    assert!(width_of(&text) <= 60, "{text:?}");
    let text = line_text(&prompt_box::foot_row(&idle, 40));
    assert!(text.contains(":main") && text.contains("/ commands"), "{text:?}");
    assert!(!text.contains("~/work/clients"), "the folder is cut from its start: {text:?}");
    assert!(width_of(&text) <= 40, "{text:?}");

    let busy = footed(true);
    let counts = activity::counts(&busy);
    let text = line_text(&prompt_box::foot_row(&busy, 140));
    assert!(text.contains(&left) && text.contains("/ commands"), "{text:?}");
    if !counts.is_empty() {
        assert!(text.contains(&format!("{counts} ctrl+t")), "the count and its key: {text:?}");
        for width in [60u16, 40] {
            let text = line_text(&prompt_box::foot_row(&busy, width));
            assert!(text.contains(&format!("{counts} ctrl+t")), "the count stays at {width}: {text:?}");
            assert!(text.contains("/ commands"), "the label stays at {width}: {text:?}");
            assert!(!text.contains("~/work/clients"), "the folder is cut from its start at {width}: {text:?}");
            assert!(width_of(&text) <= usize::from(width), "{width}: {text:?}");
        }
        let text = line_text(&prompt_box::foot_row(&busy, 60));
        assert!(text.contains(":main"), "the branch stays at 60: {text:?}");
    }
}

#[test]
fn question_replaces_the_input() {
    let mut a = asking("edit src/a.rs", "writes outside the project");
    a.input.insert_str("my draft text");
    a.ask_choice = Some(1);
    let buf = render(&a, 80, 14, Rect::new(0, 0, 80, 10));
    let rows = rows_of(&buf);
    let text = rows.join("\n");
    for want in ["Allow this?", "edit src/a.rs", "writes outside the project", " Once y ", " Always a ", " No n "] {
        assert!(text.contains(want), "{want:?} in {rows:?}");
    }
    assert!(!text.contains("my draft text"), "the draft is not drawn under a question: {rows:?}");
    assert_eq!(buf[(0, 0)].symbol(), "\u{2503}");
    assert_eq!(buf[(0, 0)].fg, fg_of(Token::Warn), "the bar is yellow");
    let title = rows.iter().position(|r| r.contains("Allow this?")).unwrap();
    assert!(!rows[title].contains('\u{25b3}'), "the bar warns, the title has no sign: {rows:?}");
    let choices = rows.iter().position(|r| r.contains(" Once y ")).unwrap();
    let at = |word: &str| cells(&buf, choices as u16).find(word).map(|b| width_of(&cells(&buf, choices as u16)[..b]) as u16).unwrap_or(0);
    assert_eq!(buf[(at("Always a"), choices as u16)].bg, bg_of(Token::Select), "the chosen one");
    assert_ne!(buf[(at("Once y"), choices as u16)].bg, bg_of(Token::Select), "the others are not chosen");
    assert!(!text.contains("waiting"), "{rows:?}");

    a.on_event(&Event::ApprovalRequested {
        request: RequestId::from("q2"),
        call: None,
        action: "edit src/b.rs".into(),
        reason: "writes".into(),
    });
    let rows = rows_of(&render(&a, 80, 14, Rect::new(0, 0, 80, 10)));
    assert!(rows.iter().any(|r| r.contains("Allow this?   +1 waiting")), "{rows:?}");
}

#[test]
fn long_question_is_cut_with_a_count() {
    let reason = (0..40).map(|i| format!("reason line {i:02} with some more words")).collect::<Vec<_>>().join("\n");
    let a = asking("edit src/a.rs", &reason);
    let height = prompt_box::height(&a, 80, 30);
    let rows = rows_of(&render(&a, 80, 30, Rect::new(0, 0, 80, height)));
    let title = rows.iter().position(|r| r.contains("Allow this?")).expect("the title");
    let choices = rows.iter().position(|r| r.contains(" Once y ")).expect("the buttons");
    let cut = rows.iter().position(|r| r.contains("ctrl+o read all")).unwrap_or_else(|| panic!("no row ends in the key to read all: {rows:?}"));
    assert!(rows[cut].trim_end().ends_with("ctrl+o read all"), "{:?}", rows[cut]);
    assert!(!rows.iter().any(|r| r.contains('\u{2026}')), "nothing is cut with a sign: {rows:?}");
    assert!(title < cut && cut < choices, "the key is on the last text row: {rows:?}");
    assert_eq!(cut - title, 6, "six rows of text: {rows:?}");
    assert_eq!(choices, cut + 2, "one blank row before the buttons: {rows:?}");
    assert!(rows[cut + 1].trim_start_matches('\u{2503}').is_empty(), "{rows:?}");
}

#[test]
fn enter_without_a_choice_does_nothing() {
    assert_eq!(ask_key(None, press(KeyCode::Enter)), AskKey::Ignored);
    assert_eq!(ask_key(None, press(KeyCode::Right)), AskKey::Move(0));
    assert_eq!(ask_key(Some(0), press(KeyCode::Enter)), AskKey::Decide(ApprovalDecision::AllowOnce));
    assert_eq!(ask_key(Some(1), press(KeyCode::Enter)), AskKey::Decide(ApprovalDecision::AllowAlways));
    assert_eq!(ask_key(Some(2), press(KeyCode::Enter)), AskKey::Decide(ApprovalDecision::Deny));
    assert_eq!(ask_key(None, press(KeyCode::Left)), AskKey::Move(2), "Left from nothing is the last choice");
    assert_eq!(ask_key(Some(2), press(KeyCode::Right)), AskKey::Move(0), "Right wraps");
    assert_eq!(ask_key(Some(0), press(KeyCode::Left)), AskKey::Move(2), "Left wraps");
    assert_eq!(ask_key(Some(0), press(KeyCode::Right)), AskKey::Move(1));
    assert_eq!(ask_key(Some(1), press(KeyCode::Char('x'))), AskKey::Ignored, "any other key");
    assert_eq!(ask_key(Some(1), press(KeyCode::Esc)), AskKey::Ignored, "Esc does nothing");
}

#[test]
fn letters_decide_as_before() {
    for (letter, want) in [
        ('y', ApprovalDecision::AllowOnce),
        ('Y', ApprovalDecision::AllowOnce),
        ('a', ApprovalDecision::AllowAlways),
        ('A', ApprovalDecision::AllowAlways),
        ('n', ApprovalDecision::Deny),
        ('N', ApprovalDecision::Deny),
    ] {
        assert_eq!(ask_key(None, press(KeyCode::Char(letter))), AskKey::Decide(want), "{letter}");
        assert_eq!(ask_key(Some(2), press(KeyCode::Char(letter))), AskKey::Decide(want), "{letter} over a choice");
    }
}

/// A writer that keeps what it was given where the test can read it while the hand-over still holds it.
#[derive(Clone, Default)]
struct Tap(Rc<RefCell<Vec<u8>>>);

impl Write for Tap {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn reader_is_stopped_before_the_start() {
    let _lock = super::ALT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut keys = Keys::spawn();
    let alive = keys.reader_alive();
    let tap = Tap::default();
    let mut out = tap.clone();
    let seen: Rc<RefCell<Option<(bool, String)>>> = Rc::default();
    let (probe, so_far) = (Rc::clone(&seen), tap.clone());
    let result = handover::run(&mut keys, &mut out, Path::new("."), move |_command| {
        let written = String::from_utf8_lossy(&so_far.0.borrow()).into_owned();
        *probe.borrow_mut() = Some((alive.load(Ordering::SeqCst), written));
        Ok(())
    });
    drop(keys);
    alt::leave_to(&mut Vec::new()).unwrap();
    assert_eq!(result, Ok(()));
    let (alive_at_start, written) = seen.borrow().clone().expect("the start closure ran");
    assert!(!alive_at_start, "the reader thread has ended when the shell starts");
    assert!(written.contains("teff is waiting. Type exit to come back."), "{written:?}");
}

#[test]
fn screen_is_restored_after_a_failed_start() {
    let _lock = super::ALT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_tx, rx) = mpsc::unbounded_channel();
    let mut keys = Keys::from_channel(rx);
    let tap = Tap::default();
    let mut out = tap.clone();
    let result = handover::run(&mut keys, &mut out, Path::new("."), |_command| {
        Err(io::Error::new(io::ErrorKind::NotFound, "no such shell"))
    });
    alt::leave_to(&mut Vec::new()).unwrap();
    let message = result.expect_err("a failed start is an error");
    assert!(message.contains("no such shell"), "{message:?}");
    let written = tap.0.borrow().clone();
    assert!(String::from_utf8_lossy(&written).contains("teff is waiting. Type exit to come back."));
    assert!(has(&written, alt::ENTER), "the alternate screen is entered again: {written:?}");
}

#[test]
fn no_colour_box_is_readable() {
    let mut a = app();
    type_text(&mut a, "hello");
    let area = Rect::new(0, 0, 60, 6);
    let mut terminal = Terminal::new(TestBackend::new(60, 8)).unwrap();
    terminal.draw(|f| prompt_box::draw_at(f, area, &a, Instant::now(), Depth::None)).unwrap();
    let buf = terminal.backend().buffer().clone();
    let rows = rows_of(&buf);
    assert_eq!(buf[(0, 0)].symbol(), "\u{2503}", "the bar marks the box: {rows:?}");
    assert_eq!(buf[(0, 5)].symbol(), "\u{2503}", "the bar is one sign on the last row too: {rows:?}");
    assert!(rows.iter().any(|r| r.contains("hello")), "{rows:?}");
    assert!(rows.iter().any(|r| r.contains("Manual")), "the metadata row: {rows:?}");
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            assert_eq!(buf[(x, y)].bg, Color::Reset, "({x}, {y}) has a background without colour");
        }
    }
}

#[test]
fn inline_box_is_unchanged() {
    let mut rig = Rig::new(60, 15);
    rig.draw();
    let rows = rig.rows();
    assert_eq!(rows[11..14], input_box(60));
    assert!(rows[14].starts_with(" \u{25cf} manual"), "{:?}", rows[14]);
}
