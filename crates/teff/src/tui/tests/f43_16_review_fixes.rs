//! The fixes of review 43-W1: exit print, alternate screen, replayed blocks, gaps and widths.

use std::io::{self, Write};
use std::process::Command;
use std::time::Instant;

use crossterm::event::KeyCode;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line as RLine, Span as RSpan};
use teff_core::protocol::{AgentId, CommandInfo, Event, OutputStyle, PermissionMode, TextKind};

use super::{app, key, started, text, turn_started};
use crate::transcript::{Builder, Line, LineKind};
use crate::tui::alt;
use crate::tui::app::App;
use crate::tui::block::{Block, Gutter, SinkRef};
use crate::tui::blocks::{Store, ingest, layout};

const AGENT: &str = "worker-1";

fn printed(spans: Vec<RSpan<'static>>) -> String {
    let mut out = Vec::new();
    alt::print_rows(&mut out, &[RLine::from(spans)], true).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn no_style_carries_into_the_next_span() {
    let loud = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
    let spans = vec![RSpan::styled("error", loud), RSpan::raw(": message")];
    assert_eq!(printed(spans), "\x1b[31;1merror\x1b[0m: message\x1b[0m\r\n");

    let spans = vec![
        RSpan::styled("a", loud),
        RSpan::styled("b", loud),
        RSpan::styled("c", Style::new().bg(Color::Blue)),
    ];
    assert_eq!(printed(spans), "\x1b[31;1mab\x1b[0m\x1b[44mc\x1b[0m\r\n");
}

/// Takes the bytes and then fails the flush, like a half-closed terminal.
struct FailingFlush;

impl Write for FailingFlush {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Err(io::ErrorKind::BrokenPipe.into())
    }
}

/// Runs `body` in a child test process: the entered flag is process-wide and other tests use it.
fn alone(name: &str, body: fn()) {
    const CHILD: &str = "F43_16_CHILD";
    if std::env::var_os(CHILD).is_some() {
        body();
        return;
    }
    let module = module_path!().split_once("::").expect("a crate prefix").1;
    let out = Command::new(std::env::current_exe().unwrap())
        .args([&format!("{module}::{name}"), "--exact", "--test-threads=1"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && log.contains("1 passed"), "{log}");
}

#[test]
fn a_second_enter_writes_nothing() {
    alone("a_second_enter_writes_nothing", || {
        let mut first = Vec::new();
        assert!(alt::enter(&mut first, true).unwrap());
        assert_eq!(first, alt::ENTER);
        let mut second = Vec::new();
        assert!(alt::enter(&mut second, true).unwrap());
        assert!(second.is_empty(), "{second:?}");
    });
}

#[test]
fn a_failed_enter_is_still_left() {
    alone("a_failed_enter_is_still_left", || {
        assert!(alt::enter(&mut FailingFlush, true).is_err());
        let mut out = Vec::new();
        alt::leave_to(&mut out).unwrap();
        assert_eq!(out, alt::LEAVE);
    });
}

fn from_agent(event: Event) -> Event {
    Event::Agent { agent: AgentId::from(AGENT), event: Box::new(event) }
}

fn focus() -> Event {
    Event::FocusAgent { agent: AgentId::from(AGENT) }
}

fn shown(sink: &SinkRef, lines: Vec<Line>) -> Vec<String> {
    let mut store = Store::new();
    ingest(&mut store, sink, lines);
    store.plain(80)
}

fn unfocus(app: &mut App) -> Vec<Line> {
    app.on_key(key(KeyCode::Esc), Instant::now()).lines
}

#[test]
fn every_focus_replay_shows_the_same_blocks() {
    let mut app = app();
    let sink = app.builder.enable_sink();
    for event in [
        text(TextKind::Finding, "the agent found it\n", true),
        Event::Diff { path: "src/a.rs".into(), old: "old words\n".into(), new: "new words\n".into() },
        text(TextKind::Shell, "! ls\nlisted.txt\n", true),
    ] {
        let lines = app.on_event(&from_agent(event));
        assert!(lines.is_empty(), "not focused yet: {lines:?}");
    }

    let lines = app.on_event(&focus());
    assert!(lines.iter().any(|l| l.slot.is_some()), "the view holds markers: {lines:?}");
    let first = shown(&sink, lines);
    let lines = unfocus(&mut app);
    shown(&sink, lines);
    let lines = app.on_event(&focus());
    let second = shown(&sink, lines);

    for wanted in ["the agent found it", "new words", "listed.txt"] {
        assert!(first.iter().any(|r| r.contains(wanted)), "{wanted:?} in {first:?}");
    }
    let body = |rows: &[String]| {
        let rule = rows.iter().position(|r| r.contains("esc to return")).expect("the focus rule");
        rows[rule..].to_vec()
    };
    assert_eq!(body(&first), body(&second));
}

fn block_builder() -> (Builder, SinkRef) {
    let mut builder = Builder::new(OutputStyle::Efficient);
    let sink = builder.enable_sink();
    (builder, sink)
}

#[test]
fn a_slot_goes_with_its_line_past_the_agent_cap() {
    let (mut builder, sink) = block_builder();
    for i in 0..2005 {
        builder.push(&from_agent(text(TextKind::Section, &format!("part {i}"), true)));
    }
    let held = builder.agent_lines(&AgentId::from(AGENT)).len();
    assert_eq!(held, 2000);
    assert_eq!(sink.borrow().len(), held);
}

#[test]
fn an_orchestrator_slot_goes_after_its_ingest() {
    let (mut builder, sink) = block_builder();
    let lines = builder.push(&text(TextKind::Section, "once", true));
    assert_eq!(sink.borrow().len(), 1);
    shown(&sink, lines);
    assert!(sink.borrow().is_empty());
}

#[test]
fn a_focused_event_longer_than_the_cap_loses_no_block() {
    let (mut builder, sink) = block_builder();
    builder.set_focus(Some(&AgentId::from(AGENT)));
    let source: String = (0..1100).map(|i| format!("paragraph {i}\n\n")).collect();
    let lines = builder.push(&from_agent(text(TextKind::Finding, &source, true)));
    assert!(lines.len() > 2000);
    let rows = shown(&sink, lines);
    assert!(rows.iter().any(|r| r == "paragraph 0"), "the first block was drawn");
    let held = builder.agent_lines(&AgentId::from(AGENT));
    assert_eq!(sink.borrow().len(), held.iter().filter(|l| l.slot.is_some()).count());
}

#[test]
fn a_fresh_session_leaves_no_slot() {
    let mut app = app();
    let sink = app.builder.enable_sink();
    app.on_event(&from_agent(text(TextKind::Section, "old session", true)));
    assert_eq!(sink.borrow().len(), 1);
    let new = CommandInfo { name: "new".into(), summary: "x".into(), ..CommandInfo::default() };
    app.on_event(&Event::CommandList { commands: vec![new] });
    app.submit("/new".into());
    app.on_event(&started("shop-api", Some("main"), PermissionMode::Manual));
    assert!(sink.borrow().is_empty());
}

#[test]
fn a_message_after_a_block_marker_gets_a_blank_row() {
    let mut app = app();
    app.builder.enable_sink();
    app.on_event(&turn_started());
    let shell = app.on_event(&text(TextKind::Shell, "! ls\n", true));
    assert!(shell.last().is_some_and(|l| l.slot.is_some()), "{shell:?}");
    let message = app.on_event(&text(TextKind::Finding, "done\n", true));
    assert_eq!(message.len(), 2, "{message:?}");
    assert!(message[0].slot.is_none() && message[0].text().is_empty(), "{message:?}");
    assert!(message[1].slot.is_some());
}

fn rows_at_80(block: &Block) -> Vec<String> {
    layout(block, 80)
        .iter()
        .map(|row| row.spans.iter().map(|s| s.content.as_ref()).collect::<String>().trim_end().to_owned())
        .collect()
}

#[test]
fn a_block_without_a_marker_still_starts_after_the_gutter() {
    let word = "a".repeat(80);
    let markdown = |gutter| Block::Markdown { src: word.clone(), kind: LineKind::Finding, gutter };
    // the gutter is 3 blank columns for every kind of text and 3 columns stay free at the right: the 80 letters wrap at 74 columns
    assert_eq!(rows_at_80(&markdown(Gutter::None)), [format!("   {}", "a".repeat(74)), "   aaaaaa".to_owned()]);
    assert!(rows_at_80(&markdown(Gutter::Blank)).len() > 1);

    let header = Block::CodeHeader { info: "rust src/a.rs".into(), gutter: Gutter::None };
    assert_eq!(rows_at_80(&header)[0].chars().count(), 77, "3 columns stay free at the right");
}

#[test]
fn prose_that_renders_to_nothing_adds_no_row() {
    for hidden in ["[ref]: http://x", "<!-- note -->"] {
        let source = format!("first\n\n{hidden}\n\nsecond\n");
        let (mut builder, sink) = block_builder();
        let lines = builder.push(&text(TextKind::Finding, &source, true));
        let mut inline = Builder::new(OutputStyle::Efficient);
        let expected = inline.push(&text(TextKind::Finding, &source, true));
        assert_eq!(lines.len(), expected.len(), "{hidden:?}: {lines:?}");
        assert_eq!(shown(&sink, lines).len(), expected.len(), "{hidden:?}");
    }
}
