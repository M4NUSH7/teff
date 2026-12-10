//! Agent display ids in the TUI: the agents list, the focus rule, the session strip and the
//! mailbox lines show `W-A12F` next to the internal label; an event without a session shows none.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use teff_core::context::rfc3339;
use teff_core::protocol::{
    AgentId, Event, MessageInfo, MessageKind, MessageStatus, OrchestratorInfo, OrchestratorState, OutputStyle,
    PermissionMode, Role, SessionId,
};
use teff_core::subagents::display::display_id;

use super::*;
use crate::tui::strip::{line_at, line_with};
use crate::tui::{ShellInfo, view};
use crate::tui::app::App;
use crate::transcript::Style;

/// A 32-digit session id ending in `tail`.
fn sid(tail: &str) -> SessionId {
    SessionId(format!("{tail:0>32}"))
}

fn app() -> App {
    let mut app = App::new(&ShellInfo {
        subagents_max: 8,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    });
    app.on_event(&started("p", None, PermissionMode::Manual));
    app
}

fn sub_started(id: &str, role: Role, session: Option<SessionId>) -> Event {
    Event::SubagentStarted { agent: AgentId::from(id), role, task: None, session }
}

fn row_text(app: &App, at: usize) -> String {
    let rows = view::agent_rows(app, 80, Instant::now());
    rows[at].iter().map(|s| s.text.as_str()).collect()
}

fn orchestrator(n: u32, session: SessionId) -> OrchestratorInfo {
    OrchestratorInfo {
        agent: AgentId(format!("orchestrator-{n}")),
        n,
        session,
        state: OrchestratorState::Working,
        started: rfc3339(UNIX_EPOCH + Duration::from_secs(1_800_000_000)),
        stopped: None,
        expires: None,
    }
}

#[test]
fn the_agents_list_shows_the_display_id_after_the_label() {
    let mut app = app();
    app.on_event(&sub_started("implementor-1", Role::Implementor, Some(sid("a12f"))));
    let text = row_text(&app, 0);
    assert!(text.starts_with(" \u{25d0}  implementor-1  I-A12F  started"), "{text:?}");
    let rows = view::agent_rows(&app, 80, Instant::now());
    let id = rows[0].iter().find(|s| s.text.contains("I-A12F")).unwrap();
    assert_eq!(id.style, Style::Dim);
    let name = rows[0].iter().find(|s| s.text.contains("implementor-1")).unwrap();
    assert_eq!(name.style, Style::Plain);
}

#[test]
fn an_event_without_a_session_shows_the_label_alone() {
    let mut app = app();
    app.on_event(&sub_started("worker-1", Role::Worker, None));
    let text = row_text(&app, 0);
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(collapsed.starts_with("\u{25d0} worker-1 started"), "{collapsed:?}");
    assert!(!text.contains("W-"), "{text:?}");
}

#[test]
fn two_agents_that_share_four_digits_both_show_six() {
    let mut app = app();
    app.on_event(&sub_started("worker-1", Role::Worker, Some(sid("11a12f"))));
    app.on_event(&sub_started("worker-2", Role::Worker, Some(sid("22a12f"))));
    app.on_event(&sub_started("reviewer-1", Role::Reviewer, Some(sid("b00b"))));
    assert!(row_text(&app, 0).contains("W-11A12F"), "{:?}", row_text(&app, 0));
    assert!(row_text(&app, 1).contains("W-22A12F"), "{:?}", row_text(&app, 1));
    assert!(row_text(&app, 2).contains("R-B00B") && !row_text(&app, 2).contains("R-B00B0"), "{:?}", row_text(&app, 2));
}

#[test]
fn the_tui_derives_the_same_id_as_the_engine_function() {
    let mut app = app();
    let (a, b) = (sid("0000a12f"), sid("0000c0de"));
    app.on_event(&sub_started("worker-1", Role::Worker, Some(a.clone())));
    app.on_event(&sub_started("explore-1", Role::Worker, Some(b.clone())));
    let peers = [a.clone(), b.clone()];
    assert_eq!(app.agents.display_of(&AgentId::from("worker-1")), Some(display_id('W', &a, &peers)));
    assert_eq!(app.agents.display_of(&AgentId::from("explore-1")), Some(display_id('E', &b, &peers)));
    assert_eq!(app.agents.display_of(&AgentId::from("ghost-1")), None);
}

#[test]
fn an_orchestrator_session_counts_as_a_peer_of_the_agents() {
    let mut app = app();
    app.on_event(&Event::Orchestrators {
        list: vec![orchestrator(1, sid("99a12f")), orchestrator(2, sid("98beef"))],
        current: AgentId::from("orchestrator-1"),
    });
    app.on_event(&sub_started("worker-1", Role::Worker, Some(sid("11a12f"))));
    assert!(row_text(&app, 0).contains("W-11A12F"), "{:?}", row_text(&app, 0));
}

#[test]
fn the_focus_rule_carries_the_display_id() {
    let mut app = app();
    app.on_event(&sub_started("implementor-1", Role::Implementor, Some(sid("a12f"))));
    let lines = app.on_event(&Event::FocusAgent { agent: AgentId::from("implementor-1") });
    let rule = texts(&lines).into_iter().find(|l| l.contains("esc to return")).expect("the rule");
    assert_eq!(rule, "\u{2500}\u{2500} implementor-1 \u{b7} I-A12F \u{b7} implementor \u{b7} esc to return \u{2500}\u{2500}");
    let line = lines.iter().find(|l| l.text() == rule).unwrap();
    assert_eq!(line.spans[1].text, "implementor-1");
    assert_eq!(line.spans[1].style, Style::Agent);
}

#[test]
fn the_strip_shows_each_orchestrators_display_id() {
    let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let list = vec![orchestrator(1, sid("a12f")), orchestrator(2, sid("beef"))];
    let line = line_at(&list, &AgentId::from("orchestrator-2"), 80, now).unwrap();
    let all: String = line.spans.iter().map(|s| s.text.as_str()).collect();
    assert!(all.contains(" 1 working O-A12F ") && all.contains(" 2 working O-BEEF "), "{all:?}");
}

#[test]
fn orchestrators_that_share_four_digits_show_six_in_the_strip() {
    let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let list = vec![orchestrator(1, sid("11a12f")), orchestrator(2, sid("22a12f"))];
    let line = line_at(&list, &AgentId::from("orchestrator-1"), 80, now).unwrap();
    let all: String = line.spans.iter().map(|s| s.text.as_str()).collect();
    assert!(all.contains("O-11A12F") && all.contains("O-22A12F"), "{all:?}");
}

#[test]
fn the_strip_and_the_agent_list_judge_a_clash_over_the_same_peers() {
    let now = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    let mut app = app();
    let list = vec![orchestrator(1, sid("11a12f")), orchestrator(2, sid("beef"))];
    app.on_event(&Event::Orchestrators { list: list.clone(), current: AgentId::from("orchestrator-1") });
    app.on_event(&sub_started("worker-1", Role::Worker, Some(sid("22a12f"))));
    let current = AgentId::from("orchestrator-1");
    let flat = |l: crate::transcript::Line| l.spans.iter().map(|s| s.text.as_str()).collect::<String>();

    // An agent ends in the same four digits as orchestrator 1: both widen, in the list and in the strip.
    assert!(row_text(&app, 0).contains("W-22A12F"), "{:?}", row_text(&app, 0));
    let strip = flat(line_with(&list, &current, 80, now, &app.agents.peers()).unwrap());
    assert!(strip.contains("O-11A12F") && strip.contains("O-BEEF"), "{strip:?}");
    // The strip alone knows no agent, so it would show four digits.
    assert!(flat(line_at(&list, &current, 80, now).unwrap()).contains("O-A12F"));
}

fn question(from: &str) -> Event {
    Event::AgentMessage {
        message: MessageInfo {
            id: 7,
            from: AgentId::from(from),
            to: "orchestrator".into(),
            kind: MessageKind::Question,
            task: None,
            subject: "which file".into(),
            blocking: true,
            status: MessageStatus::Open,
            decision: None,
            decided_by: None,
            default_applied: false,
            due_ms: Some(
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as i64 + 60_000,
            ),
        },
    }
}

#[test]
fn a_mailbox_line_names_the_agent_with_its_display_id() {
    let mut app = app();
    app.on_event(&sub_started("worker-1", Role::Worker, Some(sid("a12f"))));
    let shown = texts(&app.on_event(&question("worker-1")));
    assert_eq!(shown[0], "worker-1 W-A12F asks (#7): which file", "{shown:?}");
    assert_eq!(shown[1], "reply with /reply 7 <text>");
}

#[test]
fn a_mailbox_line_from_an_unlisted_agent_keeps_the_label_alone() {
    let mut app = app();
    let shown = texts(&app.on_event(&question("worker-9")));
    assert_eq!(shown[0], "worker-9 asks (#7): which file", "{shown:?}");
}
