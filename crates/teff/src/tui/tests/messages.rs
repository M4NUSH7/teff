use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use teff_core::protocol::{
    AgentId, CommandInfo, DecidedBy, Decision, Event, MessageInfo, MessageKind, MessageStatus, Op,
    OutputStyle, Role,
};

use super::texts;
use crate::transcript::{Builder, Style};
use crate::tui::agents::AgentList;
use crate::tui::app::App;
use crate::tui::{ShellInfo, view};

fn message(id: i64, kind: MessageKind) -> MessageInfo {
    MessageInfo {
        id,
        from: AgentId::from("worker-1"),
        to: "orchestrator".into(),
        kind,
        task: None,
        subject: "choose a file".into(),
        blocking: true,
        status: MessageStatus::Open,
        decision: None,
        decided_by: None,
        default_applied: false,
        due_ms: None,
    }
}

fn event(message: &MessageInfo) -> Event {
    Event::AgentMessage {
        message: message.clone(),
    }
}

fn app() -> App {
    App::new(&ShellInfo {
        subagents_max: 8,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    })
}

fn key(app: &mut App, code: KeyCode) -> crate::tui::app::Out {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE), Instant::now())
}

#[test]
fn pending_rows_count_down_restore_and_advance_to_the_oldest_message() {
    let mut list = AgentList::default();
    list.on_event(&Event::SubagentStarted {
        agent: "worker-1".into(),
        role: Role::Worker,
        task: None,
        session: None,
    });
    let mut question = message(1, MessageKind::Question);
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    question.due_ms = Some(now_ms + 72_000);
    list.on_event(&event(&question));
    let pending = list.get(&question.from).unwrap().pending.as_ref().unwrap();
    let due = pending.due.unwrap();
    let rows = list.lines(80, due - Duration::from_secs(72));
    assert!(rows[0].text().starts_with(" ?  worker-1"));
    assert!(rows[0].text().contains("asks: choose a file"));
    assert!(rows[0].text().ends_with("1:12 "));
    assert_eq!(rows[0].spans[1].style, Style::Agent);
    assert!(
        list.lines(80, due - Duration::from_secs(71))[0]
            .text()
            .ends_with("1:11 ")
    );
    assert!(
        list.lines(80, due + Duration::from_secs(5))[0]
            .text()
            .ends_with("0:00 ")
    );
    let deviation = message(2, MessageKind::Deviation);
    list.on_event(&event(&deviation));
    assert_eq!(
        list.get(&question.from)
            .unwrap()
            .pending
            .as_ref()
            .unwrap()
            .id,
        1
    );
    question.status = MessageStatus::Answered;
    list.on_event(&event(&question));
    let rows = list.lines(80, due);
    assert!(rows[0].text().contains("wants: choose a file"));
    assert!(rows[0].text().ends_with("no limit "));
    for status in [
        MessageStatus::Answered,
        MessageStatus::Expired,
        MessageStatus::Cancelled,
    ] {
        list.on_event(&event(&deviation));
        let mut closed = deviation.clone();
        closed.status = status;
        list.on_event(&event(&closed));
        assert!(list.get(&closed.from).unwrap().pending.is_none());
        assert!(list.lines(80, due)[0].text().contains("started"));
    }
    let override_request = message(3, MessageKind::NeedsOverride);
    list.on_event(&event(&override_request));
    assert!(
        list.lines(80, due)[0]
            .text()
            .contains("needs override: choose a file")
    );
    let mut progress = message(4, MessageKind::Progress);
    progress.blocking = false;
    list.on_event(&event(&progress));
    assert_eq!(
        list.get(&progress.from)
            .unwrap()
            .pending
            .as_ref()
            .unwrap()
            .id,
        3
    );
}

#[test]
fn hints_follow_selection_and_all_pending_rows_clip_at_forty_columns() {
    let mut list = AgentList::default();
    let deviation = message(1, MessageKind::Deviation);
    list.on_event(&event(&deviation));
    assert_eq!(
        list.lines(80, Instant::now())[1].text(),
        "    a pending question - down to select, r to reply"
    );
    list.select_first();
    let rows = list.lines(80, Instant::now());
    assert!(rows[0].spans.iter().all(|s| s.style == Style::Reverse));
    assert_eq!(
        rows[1].text(),
        "    r reply . y approve . n deny . enter to talk"
    );
    for row in list.lines(40, Instant::now()) {
        assert!(view::width_of(&row.text()) <= 40);
    }
    let mut closed = deviation;
    closed.status = MessageStatus::Answered;
    list.on_event(&event(&closed));
    assert_eq!(list.lines(80, Instant::now()).len(), 1);
    list.deselect();
    assert!(list.lines(80, Instant::now())[1].text().contains("select"));
    assert!(!list.lines(80, Instant::now())[1].text().contains("pending"));
    let question = message(2, MessageKind::Question);
    list.on_event(&event(&question));
    list.select_first();
    assert_eq!(
        list.lines(80, Instant::now())[1].text(),
        "    r reply . enter to talk"
    );
}

#[test]
fn selected_pending_keys_reply_and_other_rows_pass_keys_to_input() {
    for (letter, decision) in [('y', Decision::Approve), ('n', Decision::Deny)] {
        let mut app = app();
        let request = message(7, MessageKind::Deviation);
        app.on_event(&event(&request));
        key(&mut app, KeyCode::Down);
        let out = key(&mut app, KeyCode::Char(letter));
        assert!(
            matches!(out.ops.as_slice(), [Op::AgentReply { id: 7, decision: d, text }] if *d == decision && text.is_empty())
        );
        let mut answered = request;
        answered.status = MessageStatus::Answered;
        answered.decision = Some(decision);
        answered.decided_by = Some(DecidedBy::User);
        assert!(
            app.on_event(&event(&answered)).is_empty(),
            "no local answer echo"
        );
    }
    let mut app = app();
    app.on_event(&event(&message(8, MessageKind::Question)));
    key(&mut app, KeyCode::Down);
    for letter in ['y', 'n'] {
        assert!(key(&mut app, KeyCode::Char(letter)).ops.is_empty());
        assert!(app.input.is_empty());
        assert!(app.agents.is_selected());
    }
    assert!(key(&mut app, KeyCode::Char('r')).ops.is_empty());
    assert_eq!(app.input.text(), "/reply 8 ");
    assert!(!app.agents.is_selected());
    key(&mut app, KeyCode::Down);
    key(&mut app, KeyCode::Esc);
    assert!(app.focus.is_none());
    app.input.clear();
    app.agents.select_first();
    key(&mut app, KeyCode::Enter);
    assert!(app.focus.is_some());
    for letter in ['r', 'y', 'n'] {
        let mut app = self::app();
        app.on_event(&Event::SubagentStarted {
            agent: "worker-1".into(),
            role: Role::Worker,
            task: None,
            session: None,
        });
        key(&mut app, KeyCode::Down);
        assert!(key(&mut app, KeyCode::Char(letter)).ops.is_empty());
        assert_eq!(app.input.text(), letter.to_string());
    }
}

#[test]
fn transcript_has_one_notice_per_state_change_and_dim_hints() {
    for (kind, verb) in [
        (MessageKind::Question, "asks"),
        (MessageKind::Deviation, "wants to deviate"),
        (MessageKind::NeedsOverride, "needs an override"),
    ] {
        let mut builder = Builder::new(OutputStyle::Efficient);
        let mut request = message(5, kind);
        let rows = builder.push(&event(&request));
        assert_eq!(
            texts(&rows),
            [
                format!("worker-1 {verb} (#5): choose a file"),
                "reply with /reply 5 <text>".into()
            ]
        );
        assert!(rows[1].spans.iter().all(|s| s.style == Style::Dim));
        assert!(builder.push(&event(&request)).is_empty());
        for by in [DecidedBy::Judge, DecidedBy::Orchestrator, DecidedBy::User] {
            request.id += 1;
            request.status = MessageStatus::Answered;
            request.decision = Some(Decision::Deny);
            request.decided_by = Some(by);
            assert_eq!(
                texts(&builder.push(&event(&request))),
                [format!("#{} answered by {}: deny", request.id, by.as_str())]
            );
            assert!(builder.push(&event(&request)).is_empty());
        }
        request.id += 1;
        request.status = MessageStatus::Expired;
        request.default_applied = true;
        assert_eq!(
            texts(&builder.push(&event(&request))),
            [format!("#{} no answer: default applied (deny)", request.id)]
        );
        request.id += 1;
        request.status = MessageStatus::Cancelled;
        assert!(builder.push(&event(&request)).is_empty());
    }
    let mut builder = Builder::new(OutputStyle::Efficient);
    let mut progress = message(20, MessageKind::Progress);
    progress.blocking = false;
    let rows = builder.push(&event(&progress));
    assert_eq!(texts(&rows), ["worker-1: choose a file"]);
    assert!(rows[0].spans.iter().all(|s| s.style == Style::Dim));
    let mut request = message(21, MessageKind::NeedsOverride);
    builder.push(&Event::CommandList {
        commands: vec![CommandInfo {
            name: "override".into(),
            summary: String::new(),
            args: vec![],
            ..CommandInfo::default()
        }],
    });
    let rows = builder.push(&event(&request));
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].text(), "to allow the action itself, use /override");
    assert!(rows[2].spans.iter().all(|s| s.style == Style::Dim));
    builder.push(&Event::CommandList { commands: vec![] });
    request.id += 1;
    assert_eq!(builder.push(&event(&request)).len(), 2);
}

#[test]
fn slash_replies_suppress_the_local_notice_and_pending_uses_the_idle_tick() {
    let mut app = app();
    let mut request = message(1, MessageKind::Question);
    app.on_event(&event(&request));
    app.submit("/reply 1 use a.rs".into());
    request.status = MessageStatus::Answered;
    request.decision = Some(Decision::Answer);
    request.decided_by = Some(DecidedBy::User);
    assert!(app.on_event(&event(&request)).is_empty());
    let mut shortcut = message(2, MessageKind::Question);
    app.on_event(&event(&shortcut));
    app.submit("/reply use b.rs".into());
    shortcut.status = MessageStatus::Answered;
    shortcut.decision = Some(Decision::Answer);
    shortcut.decided_by = Some(DecidedBy::User);
    assert!(app.on_event(&event(&shortcut)).is_empty());
    app.on_event(&event(&message(3, MessageKind::Question)));
    assert!((0..10).any(|_| app.tick(Instant::now())));
    assert!(key(&mut app, KeyCode::Char('x')).ops.is_empty());
    assert_eq!(app.input.text(), "x");
}
