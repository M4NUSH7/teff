//! The active agents under the mode line (ADR 0006 A.9, ADR 0007): one subagent per line, a
//! dot, the name, what it is doing (dim) and how long it has been at it; finished ones stay
//! until the next prompt; `↓` selects a row.

use std::time::{Duration, Instant};

use ratatui::backend::TestBackend;
use teff_core::protocol::{AgentId, Event, OutputStyle, PermissionMode, Role};

use super::*;
use crate::transcript::Style;
use crate::tui::agents::AgentList;
use crate::tui::app::App;
use crate::tui::{Screen, ShellInfo, view};

const HINT: &str = "↓ select · enter to talk to an agent";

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

/// Each row with its runs of spaces collapsed.
fn shown(app: &App, width: usize) -> Vec<String> {
    view::agent_rows(app, width, Instant::now())
        .iter()
        .map(|r| {
            let text: String = r.iter().map(|s| s.text.as_str()).collect();
            text.split_whitespace().collect::<Vec<_>>().join(" ")
        })
        .collect()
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

fn wrapped(id: &str, event: Event) -> Event {
    Event::Agent {
        agent: AgentId::from(id),
        event: Box::new(event),
    }
}

#[test]
fn nothing_is_shown_when_idle() {
    let app = app();
    assert!(shown(&app, 80).is_empty());
    assert_eq!(
        view::height(&app, 80, 24, Instant::now()),
        4,
        "input box and mode line"
    );
}

#[test]
fn the_orchestrators_own_work_is_not_listed() {
    let mut app = app();
    app.on_event(&turn_started());
    app.on_event(&tool("c1", Role::Orchestrator, None, "read", "src/main.rs"));
    app.on_event(&status(Role::Worker, Some("T1"), "checking", "src/a.rs", None));
    assert!(shown(&app, 80).is_empty(), "{:?}", shown(&app, 80));
}

#[test]
fn a_row_has_its_columns_and_tokens() {
    let mut app = app();
    app.on_event(&sub_started("implementor-1", Role::Implementor));
    app.on_event(&wrapped(
        "implementor-1",
        tool("c1", Role::Implementor, None, "edit", "src/a.rs"),
    ));
    let row = &view::agent_rows(&app, 60, Instant::now() + Duration::from_secs(134))[0];
    let text: String = row.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(text.chars().count(), 60, "{text:?}");
    assert!(
        text.starts_with(" ◐  implementor-1  editing src/a.rs"),
        "{text:?}"
    );
    assert!(
        text.ends_with("2m 14s "),
        "the elapsed time at the right: {text:?}"
    );
    let style_of = |needle: &str| row.iter().find(|s| s.text.contains(needle)).unwrap().style;
    assert_eq!(style_of("◐"), Style::Agent);
    assert_eq!(style_of("implementor-1"), Style::Plain);
    assert_eq!(style_of("editing"), Style::Dim);
    assert_eq!(style_of("2m 14s"), Style::Dim);
}

#[test]
fn the_hint_row_follows_the_agents() {
    let mut app = app();
    app.on_event(&sub_started("worker-1", Role::Worker));
    let rows = view::agent_rows(&app, 80, Instant::now());
    assert_eq!(rows.len(), 2);
    let hint: String = rows[1].iter().map(|s| s.text.as_str()).collect();
    assert_eq!(hint, format!("    {HINT}"));
    assert!(rows[1].iter().all(|s| s.style == Style::Dim));
}

#[test]
fn subagents_stay_listed_and_finished_ones_until_the_next_prompt() {
    let mut app = app();
    app.on_event(&turn_started());
    app.on_event(&sub_started("worker-1", Role::Worker));
    app.on_event(&sub_started("reviewer-1", Role::Reviewer));
    assert_eq!(
        shown(&app, 80),
        ["◐ worker-1 started 0s", "◐ reviewer-1 started 0s", HINT]
    );
    app.on_event(&wrapped(
        "worker-1",
        tool("c1", Role::Worker, None, "edit", "src/a.rs"),
    ));
    assert_eq!(shown(&app, 80)[0], "◐ worker-1 editing src/a.rs 0s");
    app.on_event(&sub_stopped("worker-1", true, "named 3 commits"));
    app.on_event(&turn_ended());
    assert_eq!(
        shown(&app, 80),
        ["✓ worker-1 named 3 commits done", "◐ reviewer-1 started 0s", HINT],
        "finished ones outlive the turn"
    );
    app.submit("next".into());
    assert_eq!(shown(&app, 80), ["◐ reviewer-1 started 0s", HINT]);
}

#[test]
fn a_finished_row_has_its_glyph_and_colour() {
    let mut app = app();
    for (id, ok, summary) in [
        ("worker-1", true, "named 3 commits"),
        ("worker-2", false, "typecheck"),
        ("worker-3", false, "interrupted"),
    ] {
        app.on_event(&sub_started(id, Role::Worker));
        app.on_event(&sub_stopped(id, ok, summary));
    }
    assert_eq!(
        shown(&app, 80),
        [
            "✓ worker-1 named 3 commits done",
            "✗ worker-2 typecheck failed",
            "■ worker-3 interrupted stopped",
            HINT
        ]
    );
    let rows = view::agent_rows(&app, 80, Instant::now());
    assert_eq!(rows[0][1].style, Style::Ok);
    assert_eq!(rows[1][1].style, Style::Err);
    assert_eq!(rows[2][1].style, Style::Dim);
    // a follow-up run starts the same line over
    app.on_event(&sub_started("worker-1", Role::Worker));
    assert_eq!(shown(&app, 80)[0], "◐ worker-1 started 0s");
    assert_eq!(shown(&app, 80).len(), 4, "no new line");
}

#[test]
fn at_most_four_lines_then_a_count_and_the_hint() {
    let mut app = app();
    for i in 0..7 {
        app.on_event(&sub_started(&format!("worker-{i}"), Role::Worker));
    }
    let rows = shown(&app, 80);
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[3], "◐ worker-3 started 0s");
    assert_eq!(rows[4], "+3 more");
    assert_eq!(rows[5], HINT);
}

#[test]
fn a_long_activity_is_cut_and_the_time_stays() {
    let mut app = app();
    app.on_event(&sub_started("worker-1", Role::Worker));
    app.on_event(&wrapped(
        "worker-1",
        tool("c1", Role::Worker, None, "read", &"x/".repeat(60)),
    ));
    let rows = view::agent_rows(&app, 40, Instant::now());
    let text: String = rows[0].iter().map(|s| s.text.as_str()).collect();
    assert_eq!(text.chars().count(), 40, "{text:?}");
    assert!(text.contains('…') && text.ends_with("0s "), "{text:?}");
}

#[test]
fn the_list_is_drawn_under_the_mode_line() {
    let mut app = app();
    app.on_event(&sub_started("implementor-1", Role::Implementor));
    app.on_event(&wrapped(
        "implementor-1",
        tool("c1", Role::Implementor, None, "read", "src/main.rs"),
    ));
    let mut screen = Screen::new(TestBackend::new(60, 15)).unwrap();
    screen.draw(&app, Instant::now()).unwrap();
    let rows = screen_rows(&screen.backend());
    let mode = rows
        .iter()
        .position(|r| r.starts_with(" ● manual"))
        .unwrap();
    assert!(
        rows[mode + 1].starts_with(" ◐  implementor-1  reading src/main.rs"),
        "{rows:?}"
    );
    assert!(rows[mode + 2].contains("enter to talk to an agent"), "{rows:?}");
    app.on_event(&sub_stopped("implementor-1", true, "done it"));
    app.submit("go".into());
    app.on_event(&sub_started("worker-1", Role::Worker));
    app.on_event(&sub_stopped("worker-1", true, "ok"));
    app.submit("again".into());
    screen.draw(&app, Instant::now()).unwrap();
    let rows = screen_rows(&screen.backend());
    assert!(!rows.iter().any(|r| r.contains("reading")), "{rows:?}");
}

#[test]
fn a_wrapped_status_or_tool_updates_that_agents_line_and_a_wrapped_approval_is_queued() {
    let mut app = app();
    app.on_event(&turn_started());
    app.on_event(&sub_started("worker-1", Role::Worker));
    app.on_event(&wrapped(
        "worker-1",
        tool("c1", Role::Worker, Some("T1"), "read", "src/a.rs"),
    ));
    assert!(shown(&app, 80)[0].contains("src/a.rs"), "{:?}", shown(&app, 80));
    app.on_event(&wrapped(
        "worker-1",
        status(Role::Worker, Some("T1"), "running", "cargo test", None),
    ));
    let rows = shown(&app, 80);
    assert_eq!(rows.len(), 2, "one line and the hint: {rows:?}");
    assert!(rows[0].contains("cargo test"), "{rows:?}");
    // An agent that is not listed adds nothing.
    app.on_event(&wrapped(
        "ghost-1",
        status(Role::Worker, None, "running", "x", None),
    ));
    assert_eq!(shown(&app, 80).len(), 2);

    app.on_event(&wrapped(
        "worker-1",
        Event::ApprovalRequested {
            request: "r9".into(),
            call: None,
            action: "write a.txt".into(),
            reason: "outside the project".into(),
        },
    ));
    assert_eq!(app.approvals.len(), 1);
    assert_eq!(app.approvals[0].request.0, "r9");
    assert_eq!(app.approvals[0].action, "worker-1: write a.txt");
}

#[test]
fn the_selection_moves_inside_the_list_and_leaves_it_at_the_top() {
    let mut list = AgentList::default();
    assert!(!list.select_first(), "nothing to select");
    for i in 0..6 {
        list.on_event(&sub_started(&format!("worker-{i}"), Role::Worker));
    }
    assert!(list.select_first());
    assert_eq!(list.selected(), Some(&AgentId::from("worker-0")));
    list.down();
    assert_eq!(list.selected(), Some(&AgentId::from("worker-1")));
    for _ in 0..10 {
        list.down();
    }
    assert!(list.selected().is_none(), "the +n more row has no agent");
    assert!(list.more_selected());
    assert!(list.up(), "back to the fourth agent");
    assert_eq!(list.selected(), Some(&AgentId::from("worker-3")));
    for _ in 0..3 {
        assert!(list.up());
    }
    assert_eq!(list.selected(), Some(&AgentId::from("worker-0")));
    assert!(!list.up(), "up on the first row leaves the list");
    assert!(!list.is_selected());
}

#[test]
fn the_selected_row_is_reversed_and_the_hint_goes() {
    let mut list = AgentList::default();
    list.on_event(&sub_started("worker-1", Role::Worker));
    list.on_event(&sub_started("worker-2", Role::Worker));
    list.select_first();
    list.down();
    let lines = list.lines(60, Instant::now());
    assert_eq!(lines.len(), 2, "no hint while a row is selected");
    assert!(lines[0].spans.iter().all(|s| s.style != Style::Reverse));
    assert!(lines[1].spans.iter().all(|s| s.style == Style::Reverse));
    assert!(lines[1].text().contains("worker-2"));
    list.deselect();
    assert_eq!(list.lines(60, Instant::now()).len(), 3, "the hint is back");
}
