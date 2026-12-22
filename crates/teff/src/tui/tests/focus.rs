//! Agent switching (ADR 0006 C.3): `↓` selects an agent, Enter focuses it, its transcript
//! replays and streams while the orchestrator's lines wait, the prompt and Esc go to it.

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use teff_core::protocol::{AgentId, Event, ImageInput, Op, OutputStyle, PermissionMode, Role, TextKind, ToolStatus};

use super::h43::frame_rows;
use super::*;
use crate::tui::app::{App, Out};
use crate::tui::{ShellInfo, prompt_box, view};

const RULE: &str = "── implementor-1 · implementor · esc to return ──";

fn app() -> App {
    let mut app = App::new(&ShellInfo {
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
    });
    app.on_event(&started("p", None, PermissionMode::Manual));
    app
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(app: &mut App, code: KeyCode) -> Out {
    app.on_key(key(code), Instant::now())
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn wrapped(id: &str, event: Event) -> Event {
    Event::Agent {
        agent: AgentId::from(id),
        event: Box::new(event),
    }
}

fn sub_started(id: &str, role: Role) -> Event {
    Event::SubagentStarted {
        agent: AgentId::from(id),
        role,
        task: None,
        session: None,
    }
}

fn sub_stopped(id: &str, ok: bool, summary: &str) -> Event {
    Event::SubagentStopped {
        agent: AgentId::from(id),
        ok,
        summary: summary.into(),
    }
}

/// An app with a running implementor that has read one file, and a running orchestrator turn.
fn busy() -> App {
    let mut app = app();
    app.on_event(&turn_started());
    app.on_event(&sub_started("implementor-1", Role::Implementor));
    app.on_event(&wrapped(
        "implementor-1",
        tool("c1", Role::Implementor, None, "read", "src/a.rs"),
    ));
    app.on_event(&wrapped(
        "implementor-1",
        finished("c1", ToolStatus::Ok, None),
    ));
    app
}

/// Down, then Enter on the first row.
fn focus_first(app: &mut App) -> Out {
    press(app, KeyCode::Down);
    press(app, KeyCode::Enter)
}

/// The row under the prompt's text: who is spoken to, the model, the context and the cost.
fn meta_text(app: &App) -> String {
    prompt_box::meta_row(app, 120).spans.iter().map(|s| s.content.as_ref()).collect()
}

#[test]
fn down_on_the_last_line_selects_the_first_agent_and_up_or_esc_returns() {
    let mut app = busy();
    press(&mut app, KeyCode::Down);
    assert_eq!(app.agents.selected(), Some(&AgentId::from("implementor-1")));
    press(&mut app, KeyCode::Esc);
    assert!(!app.agents.is_selected());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Up);
    assert!(!app.agents.is_selected(), "up on the first row returns to the input");
    // any other key goes back to the input and types there
    press(&mut app, KeyCode::Down);
    type_text(&mut app, "x");
    assert!(!app.agents.is_selected());
    assert_eq!(app.input.text(), "x");
}

#[test]
fn down_inside_a_multi_line_input_or_the_history_does_not_select() {
    let mut app = busy();
    type_text(&mut app, "a");
    app.on_key(
        KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT),
        Instant::now(),
    );
    type_text(&mut app, "b");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Down);
    assert!(!app.agents.is_selected(), "that Down moved the cursor to the last line");
    press(&mut app, KeyCode::Down);
    assert!(app.agents.is_selected());
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);

    // browsing history: the Down that comes back from an older entry is not the list's
    let mut app = busy();
    type_text(&mut app, "one");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.input.text(), "one");
    press(&mut app, KeyCode::Down);
    assert!(!app.agents.is_selected(), "Down left the history");
    assert!(app.input.is_empty());
    press(&mut app, KeyCode::Down);
    assert!(app.agents.is_selected());
}

#[test]
fn enter_on_more_opens_the_agents_menu() {
    let mut app = app();
    for i in 0..6 {
        app.on_event(&sub_started(&format!("worker-{i}"), Role::Worker));
    }
    press(&mut app, KeyCode::Down);
    for _ in 0..4 {
        press(&mut app, KeyCode::Down);
    }
    assert!(app.agents.more_selected());
    let out = press(&mut app, KeyCode::Enter);
    assert_eq!(
        out.ops,
        [Op::SlashCommand { name: "agents".into(), args: String::new() }]
    );
    assert!(app.focus.is_none());
    assert!(!app.agents.is_selected());
}

#[test]
fn enter_prints_the_rule_and_what_the_agent_did_and_then_its_live_lines_only() {
    let mut app = busy();
    let out = focus_first(&mut app);
    let lines = texts(&out.lines);
    let rule_at = lines.iter().position(|l| l == RULE).expect("the rule");
    assert!(
        lines[rule_at + 1..].iter().any(|l| l.contains("Read(src/a.rs)")),
        "the replay follows the rule: {lines:?}"
    );
    assert!(app.focus.is_some());
    let rule = out.lines.iter().find(|l| l.text() == RULE).unwrap();
    assert_eq!(rule.spans[1].text, "implementor-1");
    assert_eq!(rule.spans[1].style, crate::transcript::Style::Agent);
    assert_eq!(rule.spans[0].style, crate::transcript::Style::Dim);

    // the focused agent's own events print as ordinary lines
    let live = app.on_event(&wrapped(
        "implementor-1",
        text(TextKind::Finding, "added the function", true),
    ));
    assert!(texts(&live).iter().any(|l| l.contains("added the function")), "{live:?}");
    let more = app.on_event(&wrapped(
        "implementor-1",
        tool("c2", Role::Implementor, None, "edit", "src/b.rs"),
    ));
    assert!(more.is_empty(), "a running tool lives in the live area until it ends");
    let done = app.on_event(&wrapped("implementor-1", finished("c2", ToolStatus::Ok, None)));
    assert!(texts(&done).iter().any(|l| l.contains("Edit(src/b.rs)")), "{done:?}");
    // another agent's events stay in its buffer
    app.on_event(&sub_started("worker-1", Role::Worker));
    let other = app.on_event(&wrapped(
        "worker-1",
        text(TextKind::Finding, "not for this screen", true),
    ));
    assert!(other.is_empty(), "{other:?}");
}

#[test]
fn the_orchestrators_lines_are_held_and_replayed_on_return_but_errors_and_approvals_show() {
    let mut app = busy();
    focus_first(&mut app);
    let held = app.on_event(&text(TextKind::Finding, "the orchestrator speaks", true));
    assert!(held.is_empty(), "held while focused: {held:?}");
    let shown = app.on_event(&Event::Error { message: "boom".into() });
    let line = texts(&shown).join("|");
    assert!(line.starts_with("orchestrator ") && line.contains("boom"), "{line}");
    app.on_event(&Event::ApprovalRequested {
        request: "r1".into(),
        call: None,
        action: "run ls".into(),
        reason: "ask".into(),
    });
    assert_eq!(app.approvals.len(), 1, "an approval is never hidden");
    app.on_event(&wrapped(
        "implementor-1",
        Event::ApprovalRequested {
            request: "r2".into(),
            call: None,
            action: "write a.txt".into(),
            reason: "outside".into(),
        },
    ));
    assert_eq!(app.approvals.len(), 2);
    assert_eq!(app.approvals[1].action, "implementor-1: write a.txt");
    // approve both, then return: the agent has stopped, so the first Esc returns
    press(&mut app, KeyCode::Char('y'));
    press(&mut app, KeyCode::Char('y'));
    app.on_event(&sub_stopped("implementor-1", true, "done"));
    let back = press(&mut app, KeyCode::Esc);
    let lines = texts(&back.lines);
    let rule_at = lines.iter().position(|l| l == "── back to orchestrator ──").expect("the return rule");
    assert!(
        lines[rule_at + 1..].iter().any(|l| l.contains("the orchestrator speaks")),
        "{lines:?}"
    );
    assert!(app.focus.is_none());
    assert!(
        back.lines.iter().any(|l| l.agent.is_some()),
        "held message lines get the orb gutter"
    );
    // from here the orchestrator prints again
    let live = app.on_event(&text(TextKind::Finding, "and again", true));
    assert!(texts(&live).iter().any(|l| l.contains("and again")), "{live:?}");
}

#[test]
fn the_prompt_goes_to_the_focused_agent_and_slash_commands_to_the_engine() {
    let mut app = busy();
    focus_first(&mut app);
    type_text(&mut app, "also add a doc comment");
    let out = press(&mut app, KeyCode::Enter);
    assert_eq!(
        out.ops,
        [Op::AgentPrompt {
            agent: AgentId::from("implementor-1"),
            text: "also add a doc comment".into()
        }]
    );
    assert!(
        texts(&out.lines).iter().any(|l| l == "› also add a doc comment"),
        "echoed like a normal prompt: {:?}",
        texts(&out.lines)
    );
    type_text(&mut app, "/cost");
    let out = press(&mut app, KeyCode::Enter);
    assert_eq!(out.ops, [Op::SlashCommand { name: "cost".into(), args: String::new() }]);
}

#[test]
fn images_stay_attached_when_the_focused_agent_gets_the_text() {
    let mut app = busy();
    focus_first(&mut app);
    type_text(&mut app, "look at ");
    app.input.attach(ImageInput {
        mime: "image/png".into(),
        data: "A".repeat(2732) + "A=",
        width: 640,
        height: 480,
        name: Some("clipboard".into()),
    });
    type_text(&mut app, " please");
    let out = press(&mut app, KeyCode::Enter);
    assert_eq!(
        out.ops,
        [Op::AgentPrompt { agent: AgentId::from("implementor-1"), text: "look at  please".into() }]
    );
    assert!(
        texts(&out.lines).iter().any(|l| l.contains("subagents take text only")),
        "{:?}",
        texts(&out.lines)
    );
    assert_eq!(app.input.attachments().len(), 1, "the image was not consumed");
    assert_eq!(app.input.images().len(), 1);
}

#[test]
fn the_input_marker_names_the_focused_agent() {
    let mut app = busy();
    app.full = true;
    let has = |rows: &[String], start: &str| rows.iter().any(|r| r.starts_with(start));
    let rows = frame_rows(&app, 60, 24);
    assert!(has(&rows, " ┃  Ask anything…") && has(&rows, " ┃  Manual "), "{rows:#?}");
    focus_first(&mut app);
    let rows = frame_rows(&app, 60, 24);
    assert!(has(&rows, " ┃  Message implementor-1…"), "{rows:#?}");
    assert!(has(&rows, " ┃  implementor-1 "), "{rows:#?}");
    // typing stays inside the prompt
    type_text(&mut app, "hi");
    let rows = frame_rows(&app, 60, 24);
    assert!(rows.iter().any(|r| r == " ┃  hi"), "{rows:#?}");
    assert!(has(&rows, " ┃  implementor-1 "), "{rows:#?}");
}

#[test]
fn esc_interrupts_a_running_agent_and_returns_when_it_is_not_running() {
    let mut app = busy();
    focus_first(&mut app);
    let out = press(&mut app, KeyCode::Esc);
    assert_eq!(
        out.ops,
        [Op::AgentInterrupt { agent: AgentId::from("implementor-1") }]
    );
    assert!(app.focus.is_some(), "the first Esc only stops it");
    app.on_event(&sub_stopped("implementor-1", false, "interrupted"));
    let out = press(&mut app, KeyCode::Esc);
    assert!(out.ops.is_empty());
    assert!(app.focus.is_none());
    assert!(texts(&out.lines).iter().any(|l| l == "── back to orchestrator ──"));
}

#[test]
fn esc_with_typed_text_only_clears_it() {
    let mut app = busy();
    focus_first(&mut app);
    type_text(&mut app, "draft");
    let out = press(&mut app, KeyCode::Esc);
    assert!(out.ops.is_empty());
    assert!(app.focus.is_some());
    assert!(app.input.is_empty());
}

#[test]
fn a_finished_agent_can_be_talked_to_and_runs_again() {
    let mut app = busy();
    app.on_event(&sub_stopped("implementor-1", true, "added it"));
    app.on_event(&turn_ended());
    focus_first(&mut app);
    type_text(&mut app, "which file is largest?");
    let out = press(&mut app, KeyCode::Enter);
    assert!(matches!(&out.ops[..], [Op::AgentPrompt { agent, .. }] if agent.0 == "implementor-1"));
    // the follow-up run lists it as running again, and Esc then interrupts it
    app.on_event(&sub_started("implementor-1", Role::Implementor));
    let out = press(&mut app, KeyCode::Esc);
    assert_eq!(out.ops, [Op::AgentInterrupt { agent: AgentId::from("implementor-1") }]);
}

#[test]
fn the_mode_line_follows_the_focused_agent_and_the_session_after_return() {
    let mut app = busy();
    app.full = true;
    app.on_event(&usage(100, 0, 0.42, 0.31, "p/sonnet-5-5"));
    let line = meta_text(&app);
    assert!(line.contains("sonnet-5-5") && line.contains("31% context"), "{line}");
    focus_first(&mut app);
    app.on_event(&wrapped("implementor-1", usage(10, 0, 0.05, 0.6, "p/haiku-5-5")));
    let line = meta_text(&app);
    assert!(line.starts_with("implementor-1  haiku-5-5 ") && line.ends_with(" 60% context · $0.05"), "{line}");
    assert!(!line.contains("sonnet"), "{line}");
    app.on_event(&sub_stopped("implementor-1", true, "done"));
    press(&mut app, KeyCode::Esc);
    let line = meta_text(&app);
    assert!(line.contains("sonnet-5-5") && line.contains("31% context") && !line.contains("implementor-1"), "{line}");
}

#[test]
fn the_live_area_shows_the_focused_agents_open_text_not_the_orchestrators() {
    let mut app = busy();
    app.full = true;
    app.on_event(&text(TextKind::Finding, "orchestrator partial", false));
    app.on_event(&wrapped(
        "implementor-1",
        text(TextKind::Finding, "agent partial", false),
    ));
    let live = |app: &App| -> String {
        view::Plan::new_full(app, 60, 24, 8, false, Instant::now())
            .live
            .iter()
            .map(|r| r.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
            .collect::<Vec<_>>()
            .join("|")
    };
    assert!(live(&app).contains("orchestrator partial"));
    focus_first(&mut app);
    let shown = live(&app);
    assert!(shown.contains("agent partial") && !shown.contains("orchestrator partial"), "{shown}");
}

#[test]
fn a_focus_event_from_the_engine_focuses_the_agent_even_when_it_is_no_longer_listed() {
    let mut app = app();
    app.on_event(&sub_started("explore-1", Role::Worker));
    app.on_event(&wrapped(
        "explore-1",
        text(TextKind::Finding, "found three modules", true),
    ));
    app.on_event(&sub_stopped("explore-1", true, "listed"));
    app.submit("next".into());
    assert!(app.agents.get(&AgentId::from("explore-1")).is_none(), "dropped by the prompt");
    let lines = app.on_event(&Event::FocusAgent { agent: AgentId::from("explore-1") });
    let t = texts(&lines);
    assert!(t.iter().any(|l| l == "── explore-1 · explore · esc to return ──"), "{t:?}");
    assert!(t.iter().any(|l| l.contains("found three modules")), "{t:?}");
    assert_eq!(app.focus.as_ref().map(|f| f.role), Some(Role::Worker));
    // not listed, so the first Esc returns
    let out = press(&mut app, KeyCode::Esc);
    assert!(out.ops.is_empty() && app.focus.is_none());
}
