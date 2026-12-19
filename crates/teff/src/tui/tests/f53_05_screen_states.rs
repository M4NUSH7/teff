//! Frozen tests of the screen states: notes, stops, queued messages, commands, notices, resume, names, questions and scrolling.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Size;
use serde_json::json;
use teff_core::config::ScreenKind;
use teff_core::facts::codec::to_blocks;
use teff_core::protocol::{
    ActivityPhase, Event, JobId, JobInfo, JobOrigin, JobState, Op, OutputStyle, PermissionMode, Role, SessionId, TextKind, ToolStatus,
};
use teff_core::trouble;
use teff_provider::Part;
use teff_store::Db;
use teff_store::rows::{self, Message, Session, ToolCall};
use tempfile::TempDir;

use super::h43::H43;
use super::vt::numbered;
use super::{finished, key, plain_key, row, started, status, text, tool, turn_ended, turn_started};
use crate::transcript::Line;
use crate::tui::block::{Block, NoteTone, UserState};
use crate::tui::full::History;
use crate::tui::prompt_box::Question;
use crate::tui::theme::Token;
use crate::tui::{home, mode, prompt, replay};

type Said = (NoteTone, String, String, String, u32);

const EMPTY_WHAT: &str = "The model sent an empty answer";
const EMPTY_WHY: &str = "It ended without text and without a tool.";
const EMPTY_NEXT: &str = "send the message again, or /model to use another one";
const STOPPED: &str = "You stopped this answer";
const TERMINAL_WAITS: &str = "A terminal opens when the answer has ended";

/// A full screen of 80x24 whose session has started.
fn screen() -> H43 {
    let mut h = H43::new(80, 24);
    h.app.full = true;
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    h
}

/// The words of one block, its parts joined by `|`.
fn say(block: &Block) -> String {
    match block {
        Block::Lines(lines) => lines.iter().map(Line::text).collect::<Vec<_>>().join("|"),
        Block::Markdown { src, .. } => src.clone(),
        Block::User { text, .. } => text.clone(),
        Block::Note { what, why, next, .. } => format!("{what}|{why}|{next}"),
        Block::Shell { text, .. } => text.clone(),
        Block::Section { title } => title.clone(),
        other => format!("{other:?}"),
    }
}

/// Every note of the conversation, in order.
fn notes(h: &H43) -> Vec<Said> {
    h.state
        .store
        .blocks()
        .iter()
        .filter_map(|b| match b {
            Block::Note { tone, what, why, next, count } => Some((*tone, what.clone(), why.clone(), next.clone(), *count)),
            _ => None,
        })
        .collect()
}

/// Every message of the user in the conversation, in order.
fn users(h: &H43) -> Vec<(String, UserState)> {
    h.state
        .store
        .blocks()
        .iter()
        .filter_map(|b| match b {
            Block::User { text, state, .. } => Some((text.clone(), *state)),
            _ => None,
        })
        .collect()
}

/// The index of the first block that says `needle`.
fn at(h: &H43, needle: &str) -> Option<usize> {
    h.state.store.blocks().iter().position(|b| say(b).contains(needle))
}

fn said(tone: NoteTone, what: &str, why: &str, next: &str, count: u32) -> Said {
    (tone, what.to_owned(), why.to_owned(), next.to_owned(), count)
}

fn error(what: &str, why: &str, next: &str) -> Event {
    Event::Error { message: trouble::build(what, why, next) }
}

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

/// Types `words` and presses enter; the ops of enter.
fn send(h: &mut H43, words: &str) -> Vec<Op> {
    for c in words.chars() {
        h.key(key(KeyCode::Char(c)));
    }
    h.key(key(KeyCode::Enter))
}

fn session_started(id: &str) -> Event {
    Event::SessionStarted {
        session: SessionId::from(id),
        project: "shop-api".into(),
        branch: Some("main".into()),
        mode: PermissionMode::Manual,
        output_style: OutputStyle::Efficient,
        model: None,
        effort: None,
    }
}

fn job(id: u32, background: bool, state: JobState) -> Event {
    let ended_ms = (state != JobState::Running).then_some(125_000);
    Event::Job {
        job: JobInfo {
            id: JobId(id),
            origin: JobOrigin::User,
            command: format!("cargo watch {id}"),
            masked: false,
            background,
            state,
            started_ms: 1_000,
            ended_ms,
        },
    }
}

fn menu_event() -> Event {
    Event::Menu {
        menu: "settings".into(),
        title: "Settings".into(),
        columns: vec!["name".into(), "value".into()],
        rows: vec![row("a", &["a", "1"])],
        keys: vec![plain_key("enter", "open")],
        footer: None,
        selected: None,
        search: None,
        empty: None,
        tabs: Vec::new(),
        tab: 0,
    }
}

// ---- the state table ----

#[test]
fn each_state_of_the_table() {
    let failures = [
        (NoteTone::Err, "Stopped after 2 minutes: cargo test", "A command may run for 2 minutes.", "end the command with & to run it in the background"),
        (NoteTone::Warn, EMPTY_WHAT, EMPTY_WHY, EMPTY_NEXT),
        (NoteTone::Err, "The connection broke while the answer came in", "The text above is what arrived. teff tried 3 times.", "check the network, then send \"go on\""),
        (NoteTone::Err, "Acme refused the key", "The key that ends in 4f2a is not valid (401).", "/providers to enter a new one"),
        (NoteTone::Err, "Acme has a problem", "Its server answered 500. teff tried 3 times.", "try again in a minute, or /model to use another model"),
        (NoteTone::Err, "Acme refused the request", "It said: \"the prompt is too long\"", "/model to use another model"),
        (NoteTone::Err, "Your Acme allowance is used up", "It said: \"quota exceeded\"", "/model to use another model"),
        (NoteTone::Err, "The conversation is too long for this model", "It holds 212k tokens and the model takes 200k.", "/compact to shrink it, or /new to start again"),
        (NoteTone::Err, "The handoff was not written", "the folder cannot be written", "/handoff to try again"),
    ];
    for (tone, what, why, next) in failures {
        let mut h = screen();
        h.event(&turn_started());
        h.event(&text(TextKind::Finding, "What arrived first", true));
        h.event(&error(what, why, next));
        h.event(&turn_ended());
        assert_eq!(notes(&h), vec![said(tone, what, why, next, 1)], "{what}");
        let note = h.state.store.blocks().iter().position(|b| matches!(b, Block::Note { .. })).unwrap();
        assert!(at(&h, "What arrived first").is_some_and(|arrived| arrived < note), "{what}: the note stands under what came in");
    }

    // a text without the three parts is a note with only its first part
    let mut h = screen();
    h.event(&Event::Error { message: "Something broke".into() });
    assert_eq!(notes(&h), vec![said(NoteTone::Err, "Something broke", "", "", 1)]);

    // a refusal: what is the action, why and next are the parts of the reason
    let refusals = [
        ("Not run: rm gone.txt", "Your rule \"shell(rm *)\" never allows this.", "/permissions shows the rule"),
        ("Not changed: a.txt", "teff asks for a plan before it changes a file.", "nothing to do; the model was told to write the plan first"),
        ("Not run: git push", "You said no.", "tell teff what to do in its place"),
    ];
    for (action, why, next) in refusals {
        let mut h = screen();
        h.event(&turn_started());
        h.event(&Event::Denied { action: action.into(), reason: trouble::build(why, "", next) });
        h.event(&text(TextKind::Finding, "Went on without it", true));
        h.event(&turn_ended());
        assert_eq!(notes(&h), vec![said(NoteTone::Warn, action, why, next, 1)], "{action}");
    }

    // a pause: by a limit with the user's clock, and by the budget
    let mut h = screen();
    let reason = trouble::build("Acme allows no more requests before then. teff goes on by itself.", "", "wait, or /model to use another model");
    h.event(&Event::Paused { reason, until: Some("2099-12-17T14:32:00+02:00".into()) });
    let reason = trouble::build("Paused: this run has used its budget", "$5.00 of $5.00 is spent.", "/settings budget to raise it, then send a message");
    h.event(&Event::Paused { reason, until: None });
    assert_eq!(
        notes(&h),
        vec![
            said(
                NoteTone::Wait,
                "Paused until 14:32",
                "Acme allows no more requests before then. teff goes on by itself.",
                "wait, or /model to use another model",
                1
            ),
            said(NoteTone::Wait, "Paused: this run has used its budget", "$5.00 of $5.00 is spent.", "/settings budget to raise it, then send a message", 1),
        ]
    );
    h.event(&Event::Resumed);
    let all = notes(&h);
    assert_eq!(all.len(), 3, "resumed is a note too: {all:?}");
    assert!(all[2].1.to_lowercase().contains("resumed") && all[2].0 != NoteTone::Err, "{:?}", all[2]);

    // the closing status of a compaction, with a percent and with tokens
    let mut h = screen();
    h.event(&status(Role::Orchestrator, None, "compacted", "72% -> 22%", None));
    assert_eq!(notes(&h), vec![said(NoteTone::Ok, "The context is smaller", "It was 72% full and is now 22% full.", "", 1)]);
    let mut h = screen();
    h.event(&status(Role::Orchestrator, None, "compacted", "31k -> 9k tokens", None));
    let got = notes(&h);
    assert_eq!(got.len(), 1, "{got:?}");
    assert!(got[0].0 == NoteTone::Ok && got[0].1 == "The context is smaller", "{:?}", got[0]);
    assert!(got[0].2.contains("31k") && got[0].2.contains("9k") && got[0].2.contains("tokens"), "{:?}", got[0]);

    // the result of a handoff: what, the path, the next step
    let mut h = screen();
    send(&mut h, "/handoff");
    let result = trouble::build("The notes for the next session are written", ".teff/handoff/2026-12-17.md", "/new, then ask teff to read this file");
    h.event(&text(TextKind::Finding, &result, true));
    assert_eq!(
        notes(&h),
        vec![said(NoteTone::Ok, "The notes for the next session are written", ".teff/handoff/2026-12-17.md", "/new, then ask teff to read this file", 1)]
    );

    // a background command that ended: its exit and its time
    for (state, tone, exit) in [(JobState::Done { exit: 1 }, NoteTone::Err, "exit 1"), (JobState::Done { exit: 0 }, NoteTone::Ok, "exit 0")] {
        let mut h = screen();
        h.event(&job(1, true, JobState::Running));
        h.event(&job(1, true, state));
        let ended: Vec<Said> = notes(&h).into_iter().filter(|n| n.0 != NoteTone::Run).collect();
        assert_eq!(ended, vec![said(tone, "Background command ended: cargo watch 1", &format!("{exit} after 2m 4s"), "ctrl+t shows its output", 1)]);
    }
}

#[test]
fn a_repeated_note_counts() {
    let (what, why, next) = ("Acme refused the key", "The key that ends in 4f2a is not valid (401).", "/providers to enter a new one");
    let mut h = screen();
    h.event(&turn_started());
    h.event(&error(what, why, next));
    h.event(&error(what, why, next));
    h.event(&error("Acme has a problem", "Its server answered 500.", "try again in a minute"));
    h.event(&turn_ended());
    assert_eq!(
        notes(&h),
        vec![said(NoteTone::Err, what, why, next, 2), said(NoteTone::Err, "Acme has a problem", "Its server answered 500.", "try again in a minute", 1)],
        "the same note twice in one turn is one note with a count"
    );

    // the count belongs to the turn: the next turn starts at one
    h.event(&turn_started());
    h.event(&error(what, why, next));
    h.event(&text(TextKind::Finding, "go on", true));
    h.event(&turn_ended());
    let all = notes(&h);
    assert_eq!(all.len(), 3, "{all:?}");
    assert_eq!(all[2], said(NoteTone::Err, what, why, next, 1));

    // a refusal that repeats counts too
    let mut h = screen();
    h.event(&turn_started());
    for _ in 0..3 {
        h.event(&Event::Denied { action: "Not run: rm a".into(), reason: trouble::build("You said no.", "", "tell teff what to do in its place") });
    }
    h.event(&text(TextKind::Finding, "ok", true));
    h.event(&turn_ended());
    assert_eq!(notes(&h), vec![said(NoteTone::Warn, "Not run: rm a", "You said no.", "tell teff what to do in its place", 3)]);
}

/// The engine sends the bare target and a reason without a next step; the screen adds the words of the state table.
#[test]
fn a_bare_refusal_gets_its_words() {
    let refusals = [
        ("rm gone.txt", "Your rule \"shell(rm *)\" never allows this.", "Not run: rm gone.txt", "/permissions shows the rule"),
        ("a.txt", "teff asks for a plan before it changes a file.", "Not changed: a.txt", "nothing to do; the model was told to write the plan first"),
        ("git push", "You said no.", "Not run: git push", "tell teff what to do in its place"),
        ("cargo test", "The hook \"audit\" refused this.", "Not run: cargo test", ""),
    ];
    for (action, why, what, next) in refusals {
        let mut h = screen();
        h.event(&turn_started());
        h.event(&Event::Denied { action: action.into(), reason: why.into() });
        h.event(&text(TextKind::Finding, "Went on without it", true));
        h.event(&turn_ended());
        assert_eq!(notes(&h), vec![said(NoteTone::Warn, what, why, next, 1)], "{action}");
    }
}

#[test]
fn empty_answer_is_said_once() {
    let empty = said(NoteTone::Warn, EMPTY_WHAT, EMPTY_WHY, EMPTY_NEXT, 1);

    // nothing came: the screen says it
    let mut h = screen();
    h.event(&turn_started());
    h.event(&turn_ended());
    assert_eq!(notes(&h), vec![empty.clone()]);

    // the engine said it: once, and not a second time by the screen
    let mut h = screen();
    h.event(&turn_started());
    h.event(&error(EMPTY_WHAT, EMPTY_WHY, EMPTY_NEXT));
    h.event(&turn_ended());
    assert_eq!(notes(&h), vec![empty]);

    // a text, a tool or another note is an answer
    let mut h = screen();
    h.event(&turn_started());
    h.event(&text(TextKind::Finding, "An answer", true));
    h.event(&turn_ended());
    assert!(notes(&h).is_empty(), "a text is an answer: {:?}", notes(&h));
    let mut h = screen();
    h.event(&turn_started());
    h.event(&tool("c1", Role::Orchestrator, None, "read", "src/a.rs"));
    h.event(&finished("c1", ToolStatus::Ok, None));
    h.event(&turn_ended());
    assert!(notes(&h).is_empty(), "a tool is an answer: {:?}", notes(&h));
    let mut h = screen();
    h.event(&turn_started());
    h.event(&error("Acme refused the key", "The key that ends in 4f2a is not valid (401).", "/providers to enter a new one"));
    h.event(&turn_ended());
    assert_eq!(notes(&h).len(), 1, "another note is enough: {:?}", notes(&h));
}

#[test]
fn stop_marks_the_answer() {
    // ctrl+c in an answer: the interrupt, no quit window, and the note under what came in
    let mut h = screen();
    h.event(&turn_started());
    h.event(&text(TextKind::Finding, "Part of the answer", true));
    let ops = h.key(ctrl('c'));
    assert_eq!(ops, vec![Op::Interrupt], "ctrl+c stops the answer");
    assert!(h.app.notice(Instant::now()).is_none(), "it does not start the quit window");
    h.event(&turn_ended());
    assert_eq!(notes(&h), vec![said(NoteTone::Warn, STOPPED, "", "send a message to go on", 1)]);
    let note = h.state.store.blocks().iter().position(|b| matches!(b, Block::Note { .. })).unwrap();
    assert!(at(&h, "Part of the answer").is_some_and(|came| came < note), "the note stands under what came in");

    // ctrl+c in a handoff and in a compaction, where no turn runs
    for (phase, detail) in [(ActivityPhase::HandingOff, "2 of 3, writing the summary"), (ActivityPhase::Compacting, "the older messages")] {
        let mut h = screen();
        h.event(&Event::Activity { phase, detail: Some(detail.into()) });
        assert!(!h.app.turn_running, "{phase:?} runs without a turn");
        let ops = h.key(ctrl('c'));
        assert_eq!(ops, vec![Op::Interrupt], "{phase:?}: ctrl+c stops it");
        assert!(h.app.notice(Instant::now()).is_none(), "{phase:?}: no quit window");
    }

    // with nothing running the first ctrl+c still opens the quit window
    let mut h = screen();
    assert!(h.key(ctrl('c')).is_empty());
    assert_eq!(h.app.notice(Instant::now()), Some("press ctrl+c again to quit"));
}

#[test]
fn esc_tells_the_way() {
    let size = Size::new(80, 24);
    let mut h = screen();
    h.event(&turn_started());
    for c in "draft".chars() {
        h.key(key(KeyCode::Char(c)));
    }
    assert!(!h.app.stop_hint(Instant::now()), "no hint before esc");
    let t0 = Instant::now();
    let ops = h.state.key(&mut h.app, key(KeyCode::Esc), size, t0);
    assert!(ops.is_empty(), "esc sends nothing: {ops:?}");
    assert_eq!(h.app.input.text(), "draft", "esc changes nothing in an answer");
    assert!(h.app.stop_hint(t0 + Duration::from_millis(1900)), "the words stand for 2 seconds");
    assert!(!h.app.stop_hint(t0 + Duration::from_millis(2100)), "and then they go");

    // with nothing running esc clears the prompt as before and says nothing
    let mut idle = screen();
    for c in "draft".chars() {
        idle.key(key(KeyCode::Char(c)));
    }
    let t1 = Instant::now();
    idle.state.key(&mut idle.app, key(KeyCode::Esc), size, t1);
    assert_eq!(idle.app.input.text(), "", "esc clears the prompt when nothing runs");
    assert!(!idle.app.stop_hint(t1), "and says nothing");
}

#[test]
fn queued_message_moves() {
    let mut h = screen();
    h.event(&turn_started());
    h.event(&text(TextKind::Finding, "The answer so far", true));
    let ops = send(&mut h, "next one");
    assert_eq!(ops, vec![Op::UserPrompt { images: Vec::new(), text: "next one".into() }], "the engine gets it at once");
    assert_eq!(h.app.queued, ["next one"], "it waits for its turn");
    assert!(users(&h).is_empty(), "it is not an ordinary message yet: {:?}", users(&h));
    let place = |h: &mut H43| -> (usize, usize) {
        h.draw();
        let rows = h.rows();
        let shown = rows.iter().filter(|r| r.contains("next one")).count();
        assert_eq!(shown, 1, "the message is on the screen once: {rows:?}");
        let answer = rows.iter().position(|r| r.contains("The answer so far")).expect("the answer");
        let waiting = rows.iter().position(|r| r.contains("next one")).unwrap();
        (answer, waiting)
    };
    let (answer, waiting) = place(&mut h);
    assert!(answer < waiting, "the queued message stands under the running answer: {:?}", h.rows());

    // the answer ends: it still waits, and is still there once
    h.event(&turn_ended());
    assert_eq!(h.app.queued, ["next one"]);
    place(&mut h);

    // its turn starts: an ordinary message under the answer, nothing left in the queue
    h.event(&turn_started());
    assert!(h.app.queued.is_empty(), "{:?}", h.app.queued);
    assert_eq!(users(&h), vec![("next one".to_owned(), UserState::Sent)]);
    let (answer, waiting) = place(&mut h);
    assert!(answer < waiting, "it stays under the answer: {:?}", h.rows());
}

#[test]
fn commands_leave_nothing() {
    let names = [
        "new", "resume", "model", "settings", "compact", "providers", "agents", "context", "permissions", "memory", "skills", "mcp", "workflow", "handoff",
        "help", "quit",
    ];
    let old = ["clear", "agent-config", "agent-config-worker", "harness", "cache", "hooks", "output-style", "workflow-global", "provider", "usage", "exit", "doctor"];
    assert_eq!((names.len(), old.len()), (16, 12));
    for name in names.iter().chain(old.iter()) {
        // a command that opens a menu, and a command that answers with a notice
        for opens in [true, false] {
            let mut h = screen();
            let ops = send(&mut h, &format!("/{name}"));
            assert_eq!(ops, vec![Op::SlashCommand { name: (*name).to_owned(), args: String::new() }], "/{name} goes to the engine");
            if opens {
                h.event(&menu_event());
                assert!(h.app.menu.is_some(), "/{name}: the menu is open");
                h.event(&Event::MenuClosed { menu: "settings".into() });
                assert!(h.app.menu.is_none());
            } else {
                h.event(&text(TextKind::Finding, "Done", true));
            }
            assert!(users(&h).is_empty(), "/{name}: the command is not echoed: {:?}", users(&h));
            assert!(h.state.store.only_welcome(), "/{name}: nothing is left in the conversation: {:?}", h.state.store.blocks());
            assert!(home::shows(&h.app, &h.state.store), "/{name}: the first screen is back");
        }
    }

    // a command that prints a result leaves only the result
    let mut h = screen();
    send(&mut h, "/help");
    h.event(&text(TextKind::Finding, "Keys\nctrl+p  commands\nctrl+t  activity", true));
    assert!(users(&h).is_empty(), "{:?}", users(&h));
    assert!(at(&h, "ctrl+p  commands").is_some(), "the result is there: {:?}", h.state.store.blocks());
    assert_eq!(h.state.store.blocks().iter().filter(|b| say(b).contains("/help")).count(), 0, "and not the command");

    // a message of the user is still an ordinary message
    let mut h = screen();
    send(&mut h, "hello");
    assert_eq!(users(&h), vec![("hello".to_owned(), UserState::Sent)]);
}

#[test]
fn notices_wrap_and_go() {
    let sentence = "This session is now called \"billing\"";
    let before = Instant::now();
    let mut h = screen();
    send(&mut h, "/rename billing");
    h.event(&text(TextKind::Finding, sentence, true));
    let after = Instant::now();
    assert!(h.state.store.is_empty(), "a short answer is not in the conversation: {:?}", h.state.store.blocks());
    let (words, tone) = h.app.notice_of(after).expect("the answer is a notice under the prompt");
    assert_eq!((words.as_str(), tone), (sentence, NoteTone::Ok), "green for a good answer");
    assert!(h.app.notice_of(before + Duration::from_millis(3300)).is_some(), "it stands for 3.5 seconds");
    assert!(h.app.notice_of(after + Duration::from_millis(3600)).is_none(), "and then it goes");

    // the next key takes it away
    h.key(key(KeyCode::Esc));
    assert!(h.app.notice_of(Instant::now()).is_none(), "until the next key");

    // a long sentence is never cut: the notice holds all of it, and the screen wraps it
    let long = "The name is too long for the title of a terminal window, so teff kept the first sixty characters and dropped the rest of the words";
    send(&mut h, "/rename billing");
    h.event(&text(TextKind::Finding, long, true));
    let (words, _) = h.app.notice_of(Instant::now()).expect("a long answer is still a notice");
    assert_eq!(words, long, "never cut");
    assert!(!words.contains('\u{2026}'));

    // an error answer is red
    send(&mut h, "/rename");
    h.event(&text(TextKind::Error, "Name was not changed", true));
    let (words, tone) = h.app.notice_of(Instant::now()).expect("an error answer is a notice");
    assert_eq!((words.as_str(), tone), ("Name was not changed", NoteTone::Err));

    // a long result is a note in the conversation, and no notice
    let mut h = screen();
    send(&mut h, "/help");
    h.event(&text(TextKind::Finding, "Keys\nctrl+p  commands\nctrl+t  activity", true));
    assert!(h.app.notice_of(Instant::now()).is_none(), "a result of several rows is no notice");
    assert!(at(&h, "ctrl+t  activity").is_some(), "it is in the conversation");

    // a text with no command behind it is a row of the conversation
    let mut h = screen();
    let lines = h.app.on_event(&text(TextKind::Finding, "hello", true));
    assert!(!lines.is_empty(), "no command was sent: the text stays a row");
    assert!(h.app.notice_of(Instant::now()).is_none());
}

#[test]
fn error_inside_a_menu() {
    let message = trouble::build("Max was not changed", "the value is not a number", "enter a whole number");
    let mut h = screen();
    h.event(&menu_event());
    assert!(h.app.menu.is_some());
    h.event(&Event::Error { message: message.clone() });
    assert!(h.state.store.is_empty(), "nothing stands behind the menu: {:?}", h.state.store.blocks());
    assert_eq!(h.app.select.note.as_deref(), Some("Max was not changed\nthe value is not a number\nenter a whole number"), "the answer row holds what, why and next");
    assert!(h.app.select.refused, "an error is a refusal");

    // the same words as a text of kind error
    let mut h = screen();
    h.event(&menu_event());
    h.event(&text(TextKind::Error, &message, true));
    assert!(h.state.store.is_empty(), "{:?}", h.state.store.blocks());
    assert_eq!(h.app.select.note.as_deref(), Some("Max was not changed\nthe value is not a number\nenter a whole number"));
    assert!(h.app.select.refused);

    // an error with only its first part
    let mut h = screen();
    h.event(&menu_event());
    h.event(&Event::Error { message: "Something broke".into() });
    assert_eq!(h.app.select.note.as_deref(), Some("Something broke"));
    assert!(h.state.store.is_empty());

    // a good answer is the last line, and no refusal
    let mut h = screen();
    h.event(&menu_event());
    h.event(&text(TextKind::Finding, "saved effort = high", true));
    assert_eq!(h.app.select.note.as_deref(), Some("saved effort = high"));
    assert!(!h.app.select.refused);

    // with no menu open an error is a note of the conversation
    let mut h = screen();
    h.event(&Event::Error { message });
    assert_eq!(notes(&h).len(), 1);
}

// ---- resume ----

struct Stored {
    dir: TempDir,
    db: Db,
}

impl Stored {
    fn new() -> Stored {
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
        Stored { dir, db }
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

    fn user(&self, seq: i64, words: &str) {
        self.message(seq, "user", Some(words), None);
    }

    fn assistant(&self, seq: i64, parts: &[Part]) {
        self.message(seq, "assistant", None, Some(to_blocks(parts)));
    }

    /// A stored call of `tool` with `status` and its `output`, owned by message `m{seq}`.
    fn call(&self, id: &str, seq: i64, tool: &str, status: &str, output: &str) {
        let call = ToolCall {
            id: id.into(),
            session_id: "s1".into(),
            message_id: Some(format!("m{seq}")),
            turn: 1,
            tool: tool.into(),
            server: None,
            input: "{}".into(),
            output: Some(output.into()),
            blob: None,
            status: status.into(),
            approval: None,
            exit_code: None,
            duration_ms: None,
            created_at: 2000,
        };
        self.db.write(move |tx| rows::insert_tool_call(tx, &call)).unwrap();
    }

    /// Closes the store; the folder and the path of its file.
    fn close(self) -> (TempDir, PathBuf) {
        let Stored { dir, db } = self;
        drop(db);
        let path = dir.path().join("teff.db");
        (dir, path)
    }
}

fn call_part(id: &str, tool: &str, field: &str, target: &str) -> Part {
    let mut args = serde_json::Map::new();
    args.insert(field.to_owned(), json!(target));
    Part::ToolCall { id: id.into(), name: tool.into(), args: serde_json::Value::Object(args) }
}

/// A row of `resumed, hh:mm`.
fn resumed_row(row: &str) -> bool {
    row.find("resumed, ").is_some_and(|at| {
        let clock = row[at + 9..].get(..5).unwrap_or("");
        clock.len() == 5 && clock.as_bytes()[2] == b':' && clock.bytes().filter(u8::is_ascii_digit).count() == 4
    })
}

/// The rows of the conversation without blank rows and without the row of the resume.
fn conversation(h: &mut H43) -> Vec<String> {
    h.state.store.plain(80).into_iter().filter(|r| !r.trim().is_empty() && !resumed_row(r)).collect()
}

/// The first number in `words`.
fn first_number(words: &str) -> Option<usize> {
    let digits: String = words.chars().skip_while(|c| !c.is_ascii_digit()).take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[test]
fn resume_draws_the_conversation() {
    let stored = Stored::new();
    stored.user(1, "add tokens to the refresh path");
    stored.assistant(
        2,
        &[
            Part::Text("I will edit the file and run the tests".into()),
            call_part("call1", "edit", "path", "src/a.rs"),
            call_part("call2", "shell", "command", "cargo test"),
        ],
    );
    stored.call("call1", 2, "edit", "ok", "edited src/a.rs (+3 -1 lines)");
    stored.call("call2", 2, "shell", "failed", "exit 2: cargo: command not found");
    stored.assistant(3, &[Part::Text("All done here".into())]);
    stored.user(4, "thanks");
    let (dir, path) = stored.close();

    // `teff resume`: the blocks come from the loader and wait for the first session
    let loaded = replay::load(&path, "s1", dir.path()).unwrap();
    let mut launched = H43::new(80, 24);
    launched.app.full = true;
    launched.replay = loaded;
    launched.event(&session_started("s1"));
    let want = conversation(&mut launched);

    // `/resume` inside teff: the next session has another id, and the screen loads it
    let mut inside = H43::new(80, 24);
    inside.app.full = true;
    inside.state.history = Some(History { db: path, folder: dir.path().to_path_buf() });
    inside.event(&session_started("s0"));
    inside.event(&session_started("s1"));
    let got = conversation(&mut inside);
    let all = got.join("\n");
    assert!(!got.is_empty(), "the conversation is drawn inside teff");
    assert_eq!(got, want, "inside teff it is what `teff resume` draws");
    for words in ["add tokens to the refresh path", "I will edit the file", "All done here", "thanks"] {
        assert!(all.contains(words), "{words:?} is drawn: {all}");
    }
    assert!(all.contains("+3") && (all.contains("-1") || all.contains("\u{2212}1")), "the tool row has its counts: {all}");
    assert!(all.contains("command not found"), "a failed tool shows its reason: {all}");

    // a faint row says when it was resumed, before what is new
    send(&mut inside, "and one more thing");
    let rows = inside.state.store.plain(80);
    let marks: Vec<usize> = rows.iter().enumerate().filter(|(_, r)| resumed_row(r)).map(|(i, _)| i).collect();
    assert_eq!(marks.len(), 1, "one row says `resumed, hh:mm`: {rows:?}");
    let last_old = rows.iter().rposition(|r| r.contains("thanks")).expect("the last old message");
    let new = rows.iter().position(|r| r.contains("and one more thing")).expect("the new message");
    assert!(last_old < marks[0] && marks[0] < new, "the row stands between the old and the new: {rows:?}");
}

#[test]
fn resume_says_what_is_left_out() {
    let stored = Stored::new();
    stored
        .db
        .write(|tx| {
            for seq in 1..=700i64 {
                rows::insert_message(
                    tx,
                    &Message {
                        id: format!("m{seq}"),
                        session_id: "s1".into(),
                        turn: 1,
                        seq,
                        role: "user".into(),
                        content: Some(format!("q{seq}")),
                        blocks: None,
                        tokens: None,
                        created_at: 1000 + seq,
                    },
                )?;
            }
            Ok(())
        })
        .unwrap();
    let (dir, path) = stored.close();
    let blocks = replay::load(&path, "s1", dir.path()).unwrap();
    assert!(blocks.len() <= 501, "at most 500 blocks and the row that says what is left out: {}", blocks.len());
    let drawn: Vec<&str> = blocks
        .iter()
        .filter_map(|b| match b {
            Block::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(drawn.last(), Some(&"q700"), "the newest message is drawn");
    assert!(!drawn.contains(&"q1"), "the oldest is not");
    assert!(!matches!(blocks[0], Block::User { .. }), "a row comes first: {}", say(&blocks[0]));
    let left = first_number(&say(&blocks[0])).unwrap_or_else(|| panic!("the first row has no number: {}", say(&blocks[0])));
    let missing = 700 - drawn.len();
    assert!((missing..=2 * missing + 1).contains(&left), "the row counts the older ones: {left} for {missing} messages left out");

    // a short session has no such row
    let stored = Stored::new();
    stored.user(1, "only one");
    let (dir, path) = stored.close();
    let blocks = replay::load(&path, "s1", dir.path()).unwrap();
    assert!(matches!(blocks[0], Block::User { .. }), "nothing is left out: {}", say(&blocks[0]));
}

// ---- names, steps, questions ----

#[test]
fn name_everywhere() {
    let mut h = screen();
    assert_eq!(h.app.title(), "teff", "no name, no suffix");
    h.event(&Event::StatusNote { key: "session.name".into(), text: "billing".into() });
    assert_eq!(h.app.notes.get("session.name").map(String::as_str), Some("billing"), "the foot row reads it");
    assert_eq!(h.app.title(), "teff: billing", "the terminal title");

    // /rename goes to the engine and leaves nothing in the conversation
    let ops = send(&mut h, "/rename invoices");
    assert_eq!(ops, vec![Op::SlashCommand { name: "rename".into(), args: "invoices".into() }]);
    assert!(users(&h).is_empty());

    // a resumed session brings its own name after its start
    h.event(&session_started("s2"));
    assert_eq!(h.app.title(), "teff", "the name of the session before does not stay");
    h.event(&Event::StatusNote { key: "session.name".into(), text: "invoices".into() });
    assert_eq!(h.app.title(), "teff: invoices");
    assert_eq!(h.app.notes.get("session.name").map(String::as_str), Some("invoices"));

    // a name that is taken back leaves the plain title
    h.event(&Event::StatusNote { key: "session.name".into(), text: String::new() });
    assert_eq!(h.app.title(), "teff");
}

#[test]
fn handoff_steps_show_without_a_turn() {
    let mut h = screen();
    let ops = send(&mut h, "/handoff");
    assert_eq!(ops, vec![Op::SlashCommand { name: "handoff".into(), args: String::new() }]);
    for detail in ["1 of 3, reading this session", "2 of 3, writing the summary", "3 of 3, saving the file"] {
        h.event(&Event::Activity { phase: ActivityPhase::HandingOff, detail: Some(detail.into()) });
        assert!(!h.app.turn_running, "no turn runs");
        let turn = h.app.turn.as_ref().expect("the working line shows without a turn");
        assert_eq!(turn.phase.to_lowercase(), "handing over", "{detail}");
        assert_eq!(turn.detail, detail);
    }
    h.event(&Event::Activity { phase: ActivityPhase::Idle, detail: None });
    assert!(h.app.turn.is_none(), "the working line goes when the handoff ends");
    let result = trouble::build("The notes for the next session are written", ".teff/handoff/2026-12-17.md", "/new, then ask teff to read this file");
    h.event(&text(TextKind::Finding, &result, true));
    assert_eq!(
        notes(&h),
        vec![said(NoteTone::Ok, "The notes for the next session are written", ".teff/handoff/2026-12-17.md", "/new, then ask teff to read this file", 1)]
    );

    // a compaction is shown the same way
    let mut c = screen();
    c.event(&Event::Activity { phase: ActivityPhase::Compacting, detail: Some("the older messages".into()) });
    let turn = c.app.turn.as_ref().expect("the working line shows a compaction");
    assert_eq!((turn.phase.to_lowercase().as_str(), turn.detail.as_str()), ("compacting", "the older messages"));
}

/// A first screen that asks whether to trust the project.
fn trusting() -> H43 {
    let mut h = screen();
    h.app.asking = Some(Question {
        title: "Trust this project?".into(),
        subject: "~/acme-api/.teff".into(),
        reason: "adds 2 hooks and 1 server that can run commands".into(),
        buttons: vec![('y', "Trust".into()), ('n', "Not now".into())],
        due: None,
        accent: Token::Warn,
    });
    h.app.ask_since = None;
    h
}

#[test]
fn trust_on_the_first_screen() {
    assert_eq!(screen().app.trust_answer(), None, "no answer before the question");
    for (name, pressed, want) in [("trust", KeyCode::Char('y'), true), ("not now", KeyCode::Char('n'), false), ("esc", KeyCode::Esc, false)] {
        let mut h = trusting();
        assert!(h.app.question().is_some(), "{name}: the question stands on the first screen");
        let ops = h.key(key(pressed));
        assert!(!ops.contains(&Op::Shutdown), "{name}: teff does not end: {ops:?}");
        assert!(h.app.question().is_none(), "{name}: the question is answered");
        assert_eq!(h.app.trust_answer(), Some(want), "{name}");
        assert!(!h.app.ended, "{name}");
    }

    // headless and inline runs keep the text question
    let mut out = Vec::new();
    let mut input = std::io::Cursor::new(b"y\n".to_vec());
    let yes = prompt::trust_prompt_with(&mut out, &mut input, &["2 hooks".to_owned()]).unwrap();
    assert!(yes, "y trusts");
    assert!(String::from_utf8(out).unwrap().contains("trust it? [y/N]"), "the text question stays");
    let mut out = Vec::new();
    let mut input = std::io::Cursor::new(b"\n".to_vec());
    assert!(!prompt::trust_prompt_with(&mut out, &mut input, &["2 hooks".to_owned()]).unwrap(), "an empty answer is no");
}

#[test]
fn inline_hint_once() {
    let home = tempfile::tempdir().unwrap();
    let entries = |dir: &std::path::Path| std::fs::read_dir(dir).unwrap().count();
    let line = mode::inline_hint(home.path(), ScreenKind::Inline, false).expect("the first start says it");
    for words in ["There is a new full screen", "You use the older inline screen, set in config.toml.", "/settings screen switches"] {
        assert!(line.contains(words), "{words:?} is in {line:?}");
    }
    assert!(!line.contains('\n'), "one line");
    assert!(entries(home.path()) >= 1, "the mark is a file in the teff home");
    assert!(mode::inline_hint(home.path(), ScreenKind::Inline, false).is_none(), "the second start says nothing");

    // the full screen never says it, and a headless run never does
    for (kind, headless) in [(ScreenKind::Full, false), (ScreenKind::Inline, true)] {
        let fresh = tempfile::tempdir().unwrap();
        assert!(mode::inline_hint(fresh.path(), kind, headless).is_none(), "{kind:?} headless {headless}");
        assert_eq!(entries(fresh.path()), 0, "and it leaves no mark");
    }
}

/// The key of the button of the open question that says `word`.
fn button(h: &H43, word: &str) -> KeyEvent {
    let question = h.app.question().expect("a question");
    let (letter, _) = question.buttons.iter().find(|(_, w)| w == word).unwrap_or_else(|| panic!("no button {word}: {:?}", question.buttons));
    key(KeyCode::Char(*letter))
}

#[test]
fn quit_asks_for_jobs() {
    // /quit with one background command
    let mut h = screen();
    h.event(&job(1, true, JobState::Running));
    h.event(&job(2, true, JobState::Done { exit: 0 }));
    h.event(&job(3, false, JobState::Running));
    let ops = send(&mut h, "/quit");
    assert!(ops.is_empty(), "nothing goes to the engine before the answer: {ops:?}");
    let question = h.app.question().expect("the question of the jobs");
    assert_eq!(question.title, "Stop 1 background command and quit?");
    let words: Vec<&str> = question.buttons.iter().map(|(_, w)| w.as_str()).collect();
    assert_eq!(words, ["Quit", "Stay"]);
    h.app.ask_since = None;
    let stay = button(&h, "Stay");
    assert!(h.key(stay).is_empty(), "Stay sends nothing");
    assert!(h.app.question().is_none() && !h.app.ended, "Stay goes on");
    send(&mut h, "/quit");
    h.app.ask_since = None;
    let quit = button(&h, "Quit");
    assert!(h.key(quit).contains(&Op::Shutdown), "Quit ends teff");

    // the second ctrl+c, also when the conversation is scrolled up
    let mut h = screen();
    h.state.store.push(Block::Lines(numbered(0, 80)));
    h.event(&job(1, true, JobState::Running));
    h.event(&job(2, true, JobState::Running));
    h.key(KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL));
    assert!(h.state.scroll.top.is_some(), "the conversation is scrolled up");
    assert!(h.key(ctrl('c')).is_empty(), "the first ctrl+c opens the window");
    let ops = h.key(ctrl('c'));
    assert!(!ops.contains(&Op::Shutdown), "the second one asks first: {ops:?}");
    assert_eq!(h.app.question().map(|q| q.title), Some("Stop 2 background commands and quit?".to_owned()));
    h.app.ask_since = None;
    let quit = button(&h, "Quit");
    assert!(h.key(quit).contains(&Op::Shutdown));

    // with no background command the second ctrl+c ends teff as before
    let mut h = screen();
    h.key(ctrl('c'));
    assert!(h.key(ctrl('c')).contains(&Op::Shutdown));
    let mut h = screen();
    assert_eq!(send(&mut h, "/quit"), vec![Op::SlashCommand { name: "quit".into(), args: String::new() }]);
}

#[test]
fn terminal_waits_for_the_answer() {
    let open = |h: &mut H43| {
        h.key(ctrl('p'));
        for c in "terminal".chars() {
            h.key(key(KeyCode::Char(c)));
        }
        h.key(key(KeyCode::Enter));
    };
    let mut busy = screen();
    busy.event(&turn_started());
    open(&mut busy);
    let (words, _) = busy.app.notice_of(Instant::now()).expect("a terminal is refused while teff works");
    assert_eq!(words, TERMINAL_WAITS);

    let mut idle = screen();
    open(&mut idle);
    assert!(idle.app.notice_of(Instant::now()).is_none(), "with nothing running there is nothing to say");
}

#[test]
fn sending_goes_to_the_end() {
    for words in ["hello there", "/help"] {
        let mut h = screen();
        h.state.store.push(Block::Lines(numbered(0, 120)));
        h.draw();
        assert!(h.state.store.count(80) >= 120);
        h.key(KeyEvent::new(KeyCode::Home, KeyModifiers::CONTROL));
        h.draw();
        assert!(h.state.scroll.top.is_some(), "the conversation is scrolled up");
        let ops = send(&mut h, words);
        assert!(!ops.is_empty(), "{words}: it was sent");
        assert!(h.state.scroll.top.is_none(), "{words}: sending scrolls to the end");
    }
}

#[test]
fn notice_and_stop_hint_are_drawn() {
    let sentence = "This session is now called \"billing\"";
    for talk in [false, true] {
        let mut h = screen();
        if talk {
            send(&mut h, "hello");
            h.event(&turn_started());
            h.event(&text(TextKind::Finding, "The answer", true));
            h.event(&turn_ended());
        }
        let blocks = h.state.store.blocks().len();
        send(&mut h, "/rename billing");
        h.event(&text(TextKind::Finding, sentence, true));
        assert_eq!(h.state.store.blocks().len(), blocks, "the answer is no row of the conversation");
        h.draw();
        let rows = h.rows();
        assert_eq!(rows.iter().filter(|r| r.contains(sentence)).count(), 1, "the screen shows the notice once: {rows:?}");
    }

    let mut h = screen();
    h.event(&turn_started());
    h.draw();
    let rows = h.rows();
    assert!(!rows.iter().any(|r| r.contains("ctrl+c stops the answer")), "not before esc: {rows:?}");
    h.key(key(KeyCode::Esc));
    h.draw();
    let rows = h.rows();
    assert!(rows.iter().any(|r| r.contains("ctrl+c stops the answer")), "the working line tells the way: {rows:?}");
}
