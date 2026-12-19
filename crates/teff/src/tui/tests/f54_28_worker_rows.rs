//! Frozen scene of the activity panel: the chosen helper's stable id is in its reading box.

use std::time::Instant;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::layout::Rect;
use teff_core::protocol::{AgentId, Event, Role, SessionId};

use super::app;
use crate::tui::activity::{self, ActivityState, Tab};

#[test]
fn worker_rows_scene() {
    let mut app = app();
    app.on_event(&Event::SubagentStarted {
        agent: AgentId::from("worker-1"),
        role: Role::Worker,
        task: None,
        session: Some(SessionId::from("0123abcd-4567-7000-8000-000000000001")),
    });
    let mut state = ActivityState::default();
    state.open(&app);
    state.tab = Tab::Subagents;
    state.cursor = 0;

    let (width, rows) = (100, 40);
    let height = activity::height(&app, &state, rows);
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| activity::draw(f, Rect::new(0, 0, width, height), &app, &state, Instant::now())).unwrap();
    let buffer = terminal.backend().buffer();
    let screen: String = (0..height)
        .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect::<String>() + "\n")
        .collect();

    assert!(screen.contains("worker-1"), "the short name stays on the row: {screen}");
    assert!(screen.contains("agent:worker:0123abcd"), "the stable id is shown: {screen}");
}
