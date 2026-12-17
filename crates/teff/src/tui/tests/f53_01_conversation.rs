//! Frozen tests of the conversation: bars, ground, the text column, tool rows, notes, tables and code.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use ratatui::text::{Line as RLine, Text};
use ratatui::widgets::{Paragraph, Widget};
use teff_core::protocol::{Event, OutputStyle, Role, TextKind, ToolStatus};
use unicode_width::UnicodeWidthStr;

use super::{app, finished, text, tool, turn_started};
use crate::diff::{DiffInput, DiffView};
use crate::transcript::{self, Builder, Line, LineKind, Span, Style};
use crate::tui::app::App;
use crate::tui::block::{Block, Gutter, NoteTone, UserState};
use crate::tui::blocks::{self, Store, ingest};
use crate::tui::marks::{self, Mark};
use crate::tui::space;
use crate::tui::theme::{self, Token};

const BAR: &str = "\u{2503}";
const MINUS: char = '\u{2212}';
const CUT: char = '\u{2026}';
const SEPARATORS: [char; 4] = ['/', '\\', '-', '_'];

fn fg_of(token: Token) -> Color {
    theme::color_at(token, theme::depth(), true).unwrap_or(Color::Reset)
}

fn bg_of(token: Token) -> Color {
    theme::color_at(token, theme::depth(), false).unwrap_or(Color::Reset)
}

/// The rows drawn into a buffer `width` wide, styles included.
fn paint(rows: &[RLine<'static>], width: u16) -> Buffer {
    let area = Rect::new(0, 0, width, rows.len() as u16);
    let mut buf = Buffer::empty(area);
    Paragraph::new(Text::from(rows.to_vec())).render(area, &mut buf);
    buf
}

fn cells(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn row_text(row: &RLine<'static>) -> String {
    row.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn texts(rows: &[RLine<'static>]) -> Vec<String> {
    rows.iter().map(row_text).collect()
}

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn text_end(row: &str) -> usize {
    width_of(row.trim_end())
}

/// The column of the first character of `row` that is not a blank.
fn first_col(row: &str) -> Option<usize> {
    let at = row.char_indices().find(|(_, c)| !c.is_whitespace())?.0;
    Some(width_of(&row[..at]))
}

fn col_of(row: &str, needle: &str) -> Option<usize> {
    row.find(needle).map(|at| width_of(&row[..at]))
}

/// The text of `row` from column `col` on.
fn from_col(row: &str, col: usize) -> String {
    row.chars().skip(col).collect()
}

fn col(n: u16) -> usize {
    usize::from(n)
}

/// The widest end of a text in a block laid out at `width`: the right gap, and the limit of the prose.
fn limit(width: u16) -> usize {
    col((width - space::GAP_R).min(space::TEXT + space::PROSE))
}

fn text_width(width: u16) -> usize {
    limit(width) - col(space::TEXT)
}

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

fn user(said: &str, agent: Option<&str>, state: UserState) -> Block {
    Block::User { text: said.into(), agent: agent.map(str::to_owned), state }
}

fn shell(text: &str) -> Block {
    Block::Shell { text: text.into(), hidden: false }
}

fn prose(src: &str) -> Block {
    Block::Markdown { src: src.into(), kind: LineKind::Finding, gutter: Gutter::None }
}

fn note(tone: NoteTone, what: &str, why: &str, next: &str) -> Block {
    Block::Note { tone, what: what.into(), why: why.into(), next: next.into(), count: 1 }
}

/// The lines the builder gives for one tool call that ended with `status`.
fn tool_lines(name: &str, target: &str, status: ToolStatus, summary: Option<&str>, width: u16) -> Vec<Line> {
    let mut builder = Builder::new(OutputStyle::Efficient);
    builder.set_width(width);
    builder.push(&tool("c1", Role::Orchestrator, None, name, target));
    builder.push(&finished("c1", status, summary))
}

fn tool_block(name: &str, target: &str, status: ToolStatus, summary: Option<&str>, width: u16) -> Block {
    Block::Lines(tool_lines(name, target, status, summary, width))
}

/// The row of a tool that still runs: its head from the builder and the time dim after it.
fn running_block(name: &str, target: &str, time: &str) -> Block {
    let mut builder = Builder::new(OutputStyle::Efficient);
    builder.push(&tool("c1", Role::Orchestrator, None, name, target));
    let (_, mut head) = builder.running().remove(0);
    head.push(Span::new(format!("  {time}"), Style::Dim));
    Block::Lines(vec![Line::new(LineKind::Status, head)])
}

/// An app of the full screen and the store its lines go to, the way the screen feeds them.
struct Rig {
    app: App,
    store: Store,
}

impl Rig {
    fn new(width: u16) -> Rig {
        let mut app = app();
        app.full = true;
        app.set_width(width);
        app.builder.enable_sink();
        Rig { app, store: Store::new() }
    }

    fn event(&mut self, ev: &Event) {
        let lines = self.app.on_event(ev);
        let sink = self.app.builder.enable_sink();
        ingest(&mut self.store, &sink, lines);
    }

    fn rows(&mut self, width: u16) -> Vec<String> {
        texts(self.store.rows(width))
    }
}

/// Every row of `rows` has the bar of `token`, the padding rows above and below too, and they hold no text.
fn assert_bar(name: &str, rows: &[RLine<'static>], width: u16, token: Token) {
    assert!(!rows.is_empty(), "{name}: the block draws rows");
    let buf = paint(rows, width);
    let last = buf.area.height - 1;
    for y in 0..=last {
        let at = &buf[(space::BAR, y)];
        assert_eq!(at.symbol(), BAR, "{name}: the bar of row {y} of {}: {:?}", last + 1, cells(&buf, y));
        assert_eq!(at.fg, fg_of(token), "{name}: the bar of row {y} has its colour");
    }
    for y in [0, last] {
        assert!(cells(&buf, y).trim_start_matches(BAR).trim().is_empty(), "{name}: padding row {y}: {:?}", cells(&buf, y));
    }
}

#[test]
fn bar_is_as_high_as_its_block() {
    let width = 80;
    let pad = col(space::PAD);
    for lines in [1usize, 2, 9] {
        let body = (1..=lines).map(|i| format!("row{i}")).collect::<Vec<_>>().join("\n");
        let message = blocks::layout(&user(&body, None, UserState::Sent), width);
        assert_eq!(message.len(), lines + 2 * pad, "a message of {lines} rows: {:?}", texts(&message));
        assert_bar(&format!("message of {lines} rows"), &message, width, Token::Path);
        let question = blocks::layout(&user(&body, Some("coder-1"), UserState::Sent), width);
        assert_eq!(question.len(), lines + 1 + 2 * pad, "a question of {lines} rows with the name of the agent: {:?}", texts(&question));
        assert_bar(&format!("question of {lines} rows"), &question, width, Token::Agent);
        let run = blocks::layout(&shell(&format!("! cmd\nexit 0\n{body}\n")), width);
        assert!(run.len() >= lines + 1 + 2 * pad, "a shell run of {lines} rows: {:?}", texts(&run));
        assert_bar(&format!("shell run of {lines} rows"), &run, width, Token::Shell);
    }
}

#[test]
fn background_reaches_the_edge() {
    for width in [60u16, 80, 120, 200] {
        let cases = [
            ("message", user("a short message", None, UserState::Sent), Token::Raised),
            ("question", user("a short question", Some("coder-1"), UserState::Sent), Token::Raised),
            ("queued", user("a message that waits", None, UserState::Queued), Token::Raised),
            ("shell", shell("! ls\nexit 0\nfile_one\n"), Token::Panel),
        ];
        for (name, block, ground) in cases {
            let rows = blocks::layout(&block, width);
            assert!(!rows.is_empty(), "{name} at {width}: the block draws rows");
            let buf = paint(&rows, width);
            for y in 0..buf.area.height {
                for x in 0..width {
                    assert_eq!(buf[(x, y)].bg, bg_of(ground), "{name} at {width}: cell ({x}, {y}) of {:?}", cells(&buf, y));
                }
            }
        }
    }
}

#[test]
fn text_has_a_right_gap_and_a_limit() {
    let long = "alpha beta gamma delta ".repeat(40);
    let path_target = format!("src/{}file.rs", "very_long_directory/".repeat(12));
    for width in [60u16, 120, 240] {
        let cases = [
            ("message", user(&long, None, UserState::Sent)),
            ("question", user(&long, Some("coder-1"), UserState::Sent)),
            ("queued", user(&long, None, UserState::Queued)),
            ("prose", prose(&long)),
            ("agent prose", Block::Markdown { src: long.clone(), kind: LineKind::Finding, gutter: Gutter::Orb }),
            ("plain line", Block::Lines(vec![Line::new(LineKind::Finding, vec![Span::plain(long.clone())])])),
            ("output of a command", shell(&format!("! cmd\nexit 0\n{long}\n"))),
            ("tool row", tool_block("read", &path_target, ToolStatus::Ok, Some("64 lines"), width)),
            ("note", note(NoteTone::Err, &long, &long, &format!("`/model` {long}"))),
        ];
        for (name, block) in cases {
            let rows = texts(&blocks::layout(&block, width));
            assert!(!rows.is_empty(), "{name} at {width}: the block draws rows");
            for row in &rows {
                assert!(text_end(row) <= limit(width), "{name} at {width}: {row:?} passes column {}", limit(width));
            }
        }
    }
}

/// Two blocks one after the other in a store: `gap` blank rows without a ground stand between them.
fn assert_gap(name: &str, first: &Block, second: &Block, width: u16, gap: usize) {
    let (a, b) = (blocks::layout(first, width), blocks::layout(second, width));
    assert!(!a.is_empty() && !b.is_empty(), "{name}: both blocks draw rows");
    let mut store = Store::new();
    store.push(first.clone());
    store.push(second.clone());
    let rows = store.rows(width).to_vec();
    assert_eq!(rows.len(), a.len() + gap + b.len(), "{name}: blank rows between the blocks: {:?}", texts(&rows));
    for row in &rows[a.len()..a.len() + gap] {
        let blank = row_text(row).trim().is_empty() && row.spans.iter().all(|s| s.style.bg.is_none());
        assert!(blank, "{name}: a blank row without a ground: {row:?}");
    }
    assert_eq!(row_text(&rows[a.len() + gap]), row_text(&b[0]), "{name}: the second block starts after the gap");
}

#[test]
fn blank_rows_between_blocks() {
    let width = 100;
    let say = user("add a test", None, UserState::Sent);
    let read = tool_block("read", "src/a.rs", ToolStatus::Ok, Some("64 lines"), width);
    let edit = tool_block("edit", "src/b.rs", ToolStatus::Ok, None, width);
    let answer = prose("All done here");
    let ended = note(NoteTone::Ok, "The context is smaller", "It was 72% full and is now 22% full.", "");
    assert_gap("message, tool", &say, &read, width, 1);
    assert_gap("tool, tool", &read, &edit, width, 0);
    assert_gap("tool, text", &read, &answer, width, 1);
    assert_gap("text, tool", &answer, &read, width, 1);
    assert_gap("tool, note", &read, &ended, width, 1);
    assert_gap("note, message", &ended, &say, width, 1);
}

#[test]
fn tool_columns_never_move() {
    let width = 80;
    let target = "src/http/retry.rs";
    let head = format!("Read  {target}");
    let resumed_line = Line::new(
        LineKind::Status,
        transcript::tool_head("\u{25cf}", Style::Ok, "", &transcript::tool_name("read"), target),
    );
    let states = [
        ("running", running_block("read", target, "3s"), Mark::Running, format!("{head}  3s")),
        ("done", tool_block("read", target, ToolStatus::Ok, Some("64 lines"), width), Mark::Done, format!("{head}  64 lines")),
        ("failed", tool_block("read", target, ToolStatus::Failed, Some("exit 101"), width), Mark::DoneFailed, format!("{head}  exit 101")),
        ("resumed", Block::Lines(vec![resumed_line]), Mark::Done, head),
    ];
    for (name, block, mark, want) in states {
        let rows = blocks::layout(&block, width);
        let shown = texts(&rows);
        assert_eq!(shown.len(), 1, "{name}: one row: {shown:?}");
        let (glyph, token) = marks::mark(mark, false);
        let buf = paint(&rows, width);
        assert_eq!(buf[(space::MARK, 0)].symbol(), glyph, "{name}: the mark stands in its column: {:?}", shown[0]);
        assert_eq!(buf[(space::MARK, 0)].fg, fg_of(token), "{name}: the mark has its colour");
        assert_eq!(from_col(&shown[0], col(space::TEXT)).trim_end(), want, "{name}: mark, name, target, result: {:?}", shown[0]);
        assert_eq!(col_of(&shown[0], target), Some(col(space::TEXT) + width_of("Read") + col(space::GAP_CELL)), "{name}: the target column");
    }
}

#[test]
fn a_long_head_wraps() {
    let width = 60;
    let target = "cargo test --workspace --no-fail-fast --features integration,slow -- --test-threads=4 --nocapture retry::waits_longer";
    let result = "test result: ok. 5 passed; 0 failed";
    let rows = texts(&blocks::layout(&tool_block("shell", target, ToolStatus::Ok, Some(result), width), width));
    assert!(rows.len() >= 3, "a head of this length takes three rows or more: {rows:?}");
    for row in &rows {
        assert!(!row.contains(CUT) && !row.contains("..."), "a cut sign in {row:?}");
        assert!(text_end(row) <= limit(width), "{row:?} passes column {}", limit(width));
    }
    for row in &rows[1..] {
        assert_eq!(first_col(row), Some(col(space::TEXT)), "a row of the head starts at the text column: {row:?}");
    }
    let (glyph, _) = marks::mark(Mark::Done, false);
    assert_eq!(rows[0].chars().nth(col(space::MARK)).map(String::from).as_deref(), Some(glyph), "{:?}", rows[0]);
    let shown: Vec<String> = rows.iter().flat_map(|r| words(r)).skip(1).collect();
    let want: Vec<String> = std::iter::once("Shell".to_owned()).chain(words(target)).chain(words(result)).collect();
    assert_eq!(shown, want, "every word of the head is there, in order: {rows:?}");
}

#[test]
fn failed_tool_shows_why_and_its_end() {
    let width = 80;
    let tail = [
        "running 5 tests",
        "test retry::stops_at_the_limit ... FAILED",
        "test retry::waits_longer_each_time ... FAILED",
        "failures: 2",
        "test result: FAILED. 3 passed; 2 failed",
    ];
    let mut lines = tool_lines("shell", "cargo test retry", ToolStatus::Failed, Some("exit 101"), width);
    lines.extend(tail.iter().map(|t| Line::new(LineKind::Status, vec![Span::new(*t, Style::Dim)])));
    let rows = blocks::layout(&Block::Lines(lines), width);
    let shown = texts(&rows);
    assert_eq!(shown.len(), 1 + tail.len(), "the head and its five last rows, no blank row: {shown:?}");
    let buf = paint(&rows, width);
    let (glyph, token) = marks::mark(Mark::DoneFailed, false);
    assert_eq!(buf[(space::MARK, 0)].symbol(), glyph, "the mark of a tool that ended: {:?}", shown[0]);
    assert_eq!(buf[(space::MARK, 0)].fg, fg_of(token), "the mark is red");
    assert_eq!(from_col(&shown[0], col(space::TEXT)).trim_end(), "Shell  cargo test retry  exit 101", "the reason stands on the row");
    let why = col_of(&shown[0], "exit 101").expect("the reason");
    assert_eq!(buf[(why as u16, 0)].fg, fg_of(Token::Err), "the reason is red");
    for (y, want) in tail.iter().enumerate() {
        let row = &shown[y + 1];
        assert_eq!(first_col(row), Some(col(space::TEXT)), "a tail row starts at the text column: {row:?}");
        assert_eq!(row.trim(), *want, "the tail rows in order");
        assert_eq!(buf[(space::TEXT, y as u16 + 1)].fg, fg_of(Token::Dim), "a tail row is dim: {row:?}");
        assert_eq!(buf[(space::MARK, y as u16 + 1)].symbol(), " ", "no mark on a tail row");
    }
}

#[test]
fn shell_is_one_block() {
    let width = 80;
    let pad = col(space::PAD);
    let run_check = |name: &str, text: &str| -> (Vec<String>, Buffer) {
        let rows = blocks::layout(&shell(text), width);
        assert_bar(name, &rows, width, Token::Shell);
        let buf = paint(&rows, width);
        for y in 0..buf.area.height {
            assert_eq!(buf[(space::BAR + 1, y)].bg, bg_of(Token::Panel), "{name}: one ground on row {y}");
        }
        (texts(&rows), buf)
    };
    let (running, buf) = run_check("running", "! sleep 5\n");
    assert_eq!(from_col(&running[pad], col(space::TEXT)).trim_end(), "! sleep 5", "the command on the first row: {running:?}");
    let (glyph, token) = marks::mark(Mark::Running, false);
    assert_eq!(buf[(space::MARK, pad as u16)].symbol(), glyph, "the running mark: {running:?}");
    assert_eq!(buf[(space::MARK, pad as u16)].fg, fg_of(token), "the running mark is purple");
    assert!(running.iter().all(|r| !r.contains("exit")), "{running:?}");

    let (done, buf) = run_check("exit 0", "! ls\nexit 0\nfile_one\nfile_two\n");
    assert_eq!(col_of(&done[pad], "!"), Some(col(space::TEXT)), "{done:?}");
    assert!(from_col(&done[pad], col(space::TEXT)).starts_with("! ls"), "the command on the first row: {done:?}");
    assert!(done.iter().all(|r| r.trim_matches(|c| c == ' ' || c == '\u{2503}') != "exit 0"), "no row of its own for the code: {done:?}");
    assert!(done[pad].trim_end().ends_with("exit 0"), "the code at the right of the first row, as in the picture: {done:?}");
    assert_eq!(text_end(&done[pad]), limit(width), "the code ends at the right gap");
    let code = col_of(&done[pad], "exit 0").expect("the code") as u16;
    assert_eq!(buf[(code, pad as u16)].fg, fg_of(Token::Dim), "a code of 0 is dim");
    let (one, two) = (done.iter().position(|r| r.contains("file_one")), done.iter().position(|r| r.contains("file_two")));
    assert!(one.is_some_and(|o| o > pad) && two > one, "the output follows the command: {done:?}");
    for y in 0..buf.area.height {
        for x in 0..width {
            assert_ne!(buf[(x, y)].fg, fg_of(Token::Err), "no red when the code is 0: ({x}, {y}) of {:?}", cells(&buf, y));
        }
    }

    let (failed, buf) = run_check("exit 2", "! cat missing.txt\nexit 2\ncat: missing.txt: No such file or directory\n");
    assert!(from_col(&failed[pad], col(space::TEXT)).starts_with("! cat missing.txt"), "{failed:?}");
    assert!(failed[pad].trim_end().ends_with("exit 2"), "the code at the right of the first row: {failed:?}");
    assert_eq!(text_end(&failed[pad]), limit(width), "the code ends at the right gap");
    assert_eq!(failed.iter().filter(|r| r.contains("exit 2")).count(), 1, "the code is said once: {failed:?}");
    let at = col_of(&failed[pad], "exit 2").expect("the code") as u16;
    assert_eq!(buf[(at, pad as u16)].fg, fg_of(Token::Err), "the code is red");
    assert!(failed.iter().any(|r| r.contains("No such file or directory")), "{failed:?}");
}

#[test]
fn note_tones() {
    let width = 80;
    let cases = [
        (NoteTone::Ok, Mark::Done),
        (NoteTone::Warn, Mark::Refused),
        (NoteTone::Wait, Mark::Paused),
        (NoteTone::Err, Mark::Failed),
        (NoteTone::Run, Mark::Running),
        (NoteTone::Info, Mark::Info),
    ];
    for (tone, mark) in cases {
        let rows = blocks::layout(&note(tone, "Something stopped", "It had a reason.", "`/model` to use another model"), width);
        let shown = texts(&rows);
        assert_eq!(shown.len(), 3, "{tone:?}: what, why, next, nothing else: {shown:?}");
        let buf = paint(&rows, width);
        let (glyph, token) = marks::mark(mark, false);
        assert_eq!(buf[(space::MARK, 0)].symbol(), glyph, "{tone:?}: the mark: {:?}", shown[0]);
        assert_eq!(buf[(space::MARK, 0)].fg, fg_of(token), "{tone:?}: the mark has the colour of the tone");
        assert_eq!(from_col(&shown[0], col(space::TEXT)).trim_end(), "Something stopped", "{tone:?}: what is first");
        assert!(buf[(space::TEXT, 0)].modifier.contains(Modifier::BOLD), "{tone:?}: what is bold");
        assert_eq!(from_col(&shown[1], col(space::TEXT)).trim_end(), "It had a reason.", "{tone:?}: why is second");
        assert_eq!(buf[(space::TEXT, 1)].fg, fg_of(Token::Dim), "{tone:?}: why is dim");
        assert_eq!(from_col(&shown[2], col(space::TEXT)).trim_end(), "Next  /model to use another model", "{tone:?}: next is last, the ticks are gone");
        assert_eq!(buf[(space::TEXT, 2)].fg, fg_of(Token::Dim), "{tone:?}: Next is dim");
        let command = col_of(&shown[2], "/model").expect("the command") as u16;
        assert_eq!(buf[(command, 2)].fg, fg_of(Token::Path), "{tone:?}: the command is cyan");
        for y in 0..3u16 {
            assert_eq!(buf[(space::BAR, y)].symbol(), " ", "{tone:?}: a note has no bar: row {y}");
            if y > 0 {
                assert_eq!(buf[(space::MARK, y)].symbol(), " ", "{tone:?}: the mark stands on the first row only");
            }
        }
    }
}

#[test]
fn note_wraps_in_columns() {
    let width = 60;
    let why: String = "because of this reason, ".repeat(20).chars().take(300).collect::<String>().trim_end().to_owned();
    let next = "`/compact` to shrink it, or `/new` to start again, and then send the message once more so that the answer goes on";
    let rows = blocks::layout(&note(NoteTone::Err, "The conversation is too long for this model", &why, next), width);
    let shown = texts(&rows);
    for row in &shown {
        assert!(text_end(row) <= limit(width), "{row:?} passes column {}", limit(width));
    }
    let next_at = shown.iter().position(|r| from_col(r, col(space::TEXT)).starts_with("Next  ")).expect("the Next row");
    assert!(next_at > 1, "what, then why: {shown:?}");
    let reason = &shown[1..next_at];
    assert!(reason.len() >= why.len().div_ceil(text_width(width)), "300 characters take rows of {} columns: {shown:?}", text_width(width));
    for row in reason {
        assert_eq!(first_col(row), Some(col(space::TEXT)), "a row of the reason starts at the text column: {row:?}");
    }
    assert_eq!(reason.iter().flat_map(|r| words(r)).collect::<Vec<_>>(), words(&why), "all of the reason, in order");
    let buf = paint(&rows, width);
    for y in 1..next_at {
        assert_eq!(buf[(space::TEXT, y as u16)].fg, fg_of(Token::Dim), "the reason is dim on row {y}");
    }
    let step = &shown[next_at..];
    assert!(step.len() >= 2, "the step wraps too: {shown:?}");
    for row in &step[1..] {
        assert_eq!(first_col(row), Some(col(space::TEXT)), "a row of the step starts at the text column: {row:?}");
    }
    let want: Vec<String> = std::iter::once("Next".to_owned()).chain(words(&next.replace('`', ""))).collect();
    assert_eq!(step.iter().flat_map(|r| words(r)).collect::<Vec<_>>(), want, "all of the step, in order");
    let (y, x) = step.iter().enumerate().find_map(|(y, r)| col_of(r, "/compact").map(|x| (y, x))).expect("the command");
    assert_eq!(buf[(x as u16, (next_at + y) as u16)].fg, fg_of(Token::Path), "the command is cyan");
}

#[test]
fn queued_message() {
    let width = 80;
    let said = "Then look at the docs too";
    let words_queued = "queued, sent when this answer ends";
    let rows = blocks::layout(&user(said, None, UserState::Queued), width);
    assert_bar("queued", &rows, width, Token::Faint);
    let shown = texts(&rows);
    let buf = paint(&rows, width);
    for y in 0..buf.area.height {
        assert_eq!(buf[(space::BAR + 1, y)].bg, bg_of(Token::Raised), "the ground of row {y}");
    }
    let said_at = shown.iter().position(|r| r.contains(said)).expect("the text");
    assert_eq!(col_of(&shown[said_at], said), Some(col(space::TEXT)), "{shown:?}");
    assert_ne!(buf[(space::TEXT, said_at as u16)].fg, fg_of(Token::Dim), "the text is as usual");
    let words_at = shown.iter().position(|r| r.contains(words_queued)).expect("the words about the queue");
    assert!(words_at >= said_at && words_at == shown.len() - 1 - col(space::PAD), "the words stand on the last row of the block: {shown:?}");
    assert_eq!(text_end(&shown[words_at]), limit(width), "the words end at the right gap");
    let at = col_of(&shown[words_at], words_queued).expect("the words") as u16;
    assert_eq!(buf[(at, words_at as u16)].fg, fg_of(Token::Dim), "the words are dim");

    let sent = texts(&blocks::layout(&user(said, None, UserState::Sent), width));
    assert!(sent.iter().all(|r| !r.contains("queued")), "{sent:?}");
}

/// The rows a long path takes inside a tool row: every break follows a separator, no row holds a cut sign.
fn assert_path_breaks(name: &str, path: &str) {
    let width = 60;
    assert!(path.len() >= 140, "{name}: the path is long");
    let rows = texts(&blocks::layout(&tool_block("read", path, ToolStatus::Ok, None, width), width));
    assert!(rows.len() >= 3, "{name}: the path takes three rows or more: {rows:?}");
    for row in &rows {
        assert!(text_end(row) <= limit(width), "{name}: {row:?} passes column {}", limit(width));
        assert!(!row.contains(CUT), "{name}: a cut sign in {row:?}");
    }
    for row in &rows[1..] {
        assert_eq!(first_col(row), Some(col(space::TEXT)), "{name}: a wrapped path keeps the text column: {row:?}");
    }
    for row in &rows[..rows.len() - 1] {
        let end = row.trim_end();
        assert!(end.ends_with(SEPARATORS) || end.ends_with("Read"), "{name}: a break after a separator, not inside a name: {row:?}");
    }
    let joined: String = rows.iter().flat_map(|r| r.chars()).filter(|c| !c.is_whitespace()).collect();
    let (glyph, _) = marks::mark(Mark::Done, false);
    assert_eq!(joined, format!("{glyph}Read{path}"), "{name}: the whole path is there, in order");
    for piece in path.split_inclusive(SEPARATORS) {
        assert!(rows.iter().any(|r| r.contains(piece)), "{name}: {piece:?} is in one row: {rows:?}");
    }
}

#[test]
fn paths_break_at_separators() {
    assert_path_breaks(
        "unix",
        "/home/developer/projects/shop-api/crates/teff-core/src/protocol/event_stream_handler/connection_pool_manager/request_dispatcher_v2/handlers/mod.rs",
    );
    assert_path_breaks(
        "windows",
        "C:\\Users\\developer\\projects\\shop-api\\crates\\teff-core\\src\\protocol\\event_stream_handler\\connection_pool_manager\\request_dispatcher_v2\\handlers\\mod.rs",
    );
}

#[test]
fn table_is_aligned() {
    let sentence = "This sentence is far too long for a narrow screen so its cell wraps";
    let src = format!("| Part | Where | Why |\n|---|---|---|\n| Server | src/routes | {sentence} |\n| Runtime | src/main | short |\n");
    for width in [60u16, 120] {
        let shown = texts(&blocks::layout(&prose(&src), width));
        let at = |probe: &str| shown.iter().position(|r| r.contains(probe)).unwrap_or_else(|| panic!("{width}: no row holds {probe:?}: {shown:?}"));
        let (head, server, runtime) = (at("Part"), at("Server"), at("Runtime"));
        let rule = shown[head + 1].trim();
        assert!(!rule.is_empty() && rule.chars().all(|c| c == '\u{2500}' || c == ' '), "{width}: a rule under the head: {shown:?}");
        assert!(server > head + 1 && runtime > server, "{width}: head, rule, rows: {shown:?}");
        for row in &shown {
            assert!(!row.contains('|'), "{width}: no pipe is left: {row:?}");
            assert!(text_end(row) <= limit(width), "{width}: {row:?} passes column {}", limit(width));
        }
        let (where_col, why_col) = (col_of(&shown[head], "Where").unwrap(), col_of(&shown[head], "Why").unwrap());
        assert_eq!(col_of(&shown[server], "src/routes"), Some(where_col), "{width}: the second column: {shown:?}");
        assert_eq!(col_of(&shown[runtime], "src/main"), Some(where_col), "{width}: the second column: {shown:?}");
        assert_eq!(col_of(&shown[runtime], "short"), Some(why_col), "{width}: the third column: {shown:?}");
        assert!(from_col(&shown[server], why_col).starts_with("This"), "{width}: the third column: {shown:?}");
        let mut cell = vec![from_col(&shown[server], why_col).trim().to_owned()];
        for row in &shown[server + 1..runtime] {
            assert_eq!(first_col(row), Some(why_col), "{width}: a wrapped cell stays in its column: {row:?}");
            cell.push(row.trim().to_owned());
        }
        assert_eq!(cell.join(" "), sentence, "{width}: the whole cell is there");
        assert_eq!(runtime - server > 1, width == 60, "{width}: the cell wraps only when the table is wider than the text: {shown:?}");
    }
}

#[test]
fn code_block_has_one_indent() {
    let width = 80;
    let mut rig = Rig::new(width);
    rig.event(&text(TextKind::Finding, "Here is the start.\n\n```rust\nfn main() {\n    let a = 1;\n}\n```\n\nAnd that is all.\n", true));
    let rows = rig.rows(width);
    assert!(rows.iter().all(|r| !r.contains('\u{2502}')), "no edge in front of the code: {rows:?}");
    let at = |probe: &str| rows.iter().position(|r| r.contains(probe)).unwrap_or_else(|| panic!("no row holds {probe:?}: {rows:?}"));
    let (open, inner, close) = (at("fn main() {"), at("let a = 1;"), at("}"));
    let indent = first_col(&rows[open]).unwrap();
    assert!(indent > col(space::TEXT), "the code stands in from the text: {rows:?}");
    assert_eq!(first_col(&rows[close]), Some(indent), "one indent for all rows: {rows:?}");
    assert_eq!(first_col(&rows[inner]), Some(indent + 4), "the indent of the code is kept: {rows:?}");
    let named = at("rust");
    assert_eq!(text_end(&rows[named]), limit(width), "the language at the right of the first row: {rows:?}");
    assert!(named < open, "{rows:?}");

    let mut rig = Rig::new(width);
    rig.event(&text(TextKind::Finding, "```\nplain line\n  indented line\n```\n", true));
    let rows = rig.rows(width);
    assert!(rows.iter().all(|r| !r.contains('\u{2502}')), "no edge without a language: {rows:?}");
    let (plain, deeper) = (first_col(&rows[rows.iter().position(|r| r.contains("plain line")).unwrap()]), rows.iter().find(|r| r.contains("indented line")).and_then(|r| first_col(r)));
    assert!(plain.is_some_and(|p| p > col(space::TEXT)), "{rows:?}");
    assert_eq!(deeper, plain.map(|p| p + 2), "one indent for all rows: {rows:?}");
}

#[test]
fn one_count_on_an_edit() {
    let width = 100;
    let input = DiffInput {
        path: "src/a.rs".into(),
        old: "x\nkeep\n".into(),
        new: "y1\ny2\ny3\ny4\ny5\nkeep\n".into(),
    };
    assert_eq!(DiffView::counts(&input), (5, 1), "the diff adds 5 rows and removes 1");
    let mut rig = Rig::new(width);
    rig.event(&turn_started());
    rig.event(&tool("c1", Role::Orchestrator, None, "edit", "src/a.rs"));
    rig.event(&Event::Diff { path: input.path.clone(), old: input.old.clone(), new: input.new.clone() });
    rig.event(&finished("c1", ToolStatus::Ok, None));
    let rows: Vec<String> = rig.rows(width).iter().map(|r| r.replace(MINUS, "-")).collect();
    let head = rows.iter().find(|r| r.contains("Edit")).unwrap_or_else(|| panic!("no tool row: {rows:?}"));
    assert_eq!(from_col(head, col(space::TEXT)).trim_end(), "Edit  src/a.rs  +5 -1", "the count right of the path: {rows:?}");
    let all = rows.join("\n");
    assert_eq!(all.matches("+5").count(), 1, "the count of added rows is said once: {rows:?}");
    assert_eq!(all.matches("-1").count(), 1, "the count of removed rows is said once: {rows:?}");
}

#[test]
fn plain_marks() {
    for mark in marks::ALL {
        let (glyph, _) = marks::mark(mark, false);
        let (twin, _) = marks::mark(mark, true);
        assert!(!twin.is_empty(), "{mark:?} has a twin");
        assert_eq!(width_of(twin), width_of(glyph), "the twin of {mark:?} is as wide as the mark");
        assert!(!glyph.contains('\u{23bf}') && !twin.contains('\u{23bf}'), "{mark:?}");
    }
    let summary = "64 lines\nthe second row of the result";
    for width in [60u16, 80, 120] {
        let cases = [
            tool_block("read", "src/http/retry.rs", ToolStatus::Ok, Some(summary), width),
            tool_block("shell", "cargo test", ToolStatus::Failed, Some("exit 101"), width),
            tool_block("read", "src/nothing.rs", ToolStatus::Cancelled, Some("interrupted"), width),
            note(NoteTone::Err, "The handoff was not written", "The disk is full.", "`/handoff` to try again"),
            shell("! ls\nexit 2\nfile_one\n"),
        ];
        for block in cases {
            let rows = blocks::layout(&block, width);
            assert!(!rows.is_empty(), "{block:?} draws rows at {width}");
            for row in texts(&rows) {
                assert!(!row.contains('\u{23bf}'), "U+23BF is never drawn: {row:?} at {width}");
            }
        }
    }
}
