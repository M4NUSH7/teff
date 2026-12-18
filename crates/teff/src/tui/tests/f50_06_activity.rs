//! Frozen tests of the activity panel: the three tabs, their keys, the output view and the counts.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier};
use teff_core::protocol::{
    AgentId, Decision, Event, JobId, JobInfo, JobOrigin, JobState, MessageInfo, MessageKind, MessageStatus, Op,
    OrchestratorInfo, OrchestratorState, PermissionMode, Role, SessionId,
};
use unicode_width::UnicodeWidthStr;

use super::h43::H43;
use super::{app, key, started};
use crate::tui::activity::{self, ActivityKey, ActivityState, Tab};
use crate::tui::app::App;
use crate::tui::block::Action;
use crate::tui::marks::{self, Mark};
use crate::tui::space::{self, Size};
use crate::tui::theme::{self, Token};

fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn width_of(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

fn dim() -> Color {
    theme::color_at(Token::Dim, theme::depth(), true).unwrap_or(Color::Reset)
}

fn start_agent(app: &mut App, id: &str) {
    app.on_event(&Event::SubagentStarted { agent: AgentId::from(id), role: Role::Worker, task: None, session: None });
}

fn stop_agent(app: &mut App, id: &str, ok: bool, summary: &str) {
    app.on_event(&Event::SubagentStopped { agent: AgentId::from(id), ok, summary: summary.into() });
}

fn job(id: u32, command: &str, state: JobState, started_ms: u64) -> JobInfo {
    let ended_ms = (state != JobState::Running).then_some(started_ms + 500);
    JobInfo {
        id: JobId(id),
        origin: JobOrigin::User,
        command: command.into(),
        masked: false,
        background: false,
        state,
        started_ms,
        ended_ms,
    }
}

fn put_job(app: &mut App, info: JobInfo) {
    app.on_event(&Event::Job { job: info });
}

fn orchestrator(n: u32, state: OrchestratorState) -> OrchestratorInfo {
    OrchestratorInfo {
        agent: AgentId(format!("orchestrator-{n}")),
        n,
        session: SessionId(format!("s{n}")),
        state,
        started: "2026-12-16T10:00:00Z".into(),
        stopped: None,
        expires: None,
    }
}

fn message(id: i64, kind: MessageKind) -> Event {
    Event::AgentMessage {
        message: MessageInfo {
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
        },
    }
}

/// An open panel on `tab` with the cursor on its first row.
fn opened(app: &App, tab: Tab) -> ActivityState {
    let mut state = ActivityState::default();
    state.open(app);
    state.tab = tab;
    state.cursor = 0;
    state
}

/// One draw of the panel on a terminal of `rows` rows and `width` columns, over its own rect.
fn paint(app: &App, state: &ActivityState, width: u16, rows: u16) -> Buffer {
    let height = activity::height(app, state, rows);
    assert!(height > 0, "an open panel takes rows");
    assert_eq!(height, Size::of(width, rows).act_h(), "the height of the table: {height} of {rows}");
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|f| activity::draw(f, Rect::new(0, 0, width, height), app, state, Instant::now())).unwrap();
    terminal.backend().buffer().clone()
}

fn cells(buf: &Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

fn rows_of(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height).map(|y| cells(buf, y).trim_end().to_owned()).collect()
}

fn panel(app: &App, state: &ActivityState, width: u16, rows: u16) -> Vec<String> {
    rows_of(&paint(app, state, width, rows))
}

fn at(rows: &[String], probe: &str) -> usize {
    rows.iter().position(|r| r.contains(probe)).unwrap_or_else(|| panic!("no row holds {probe:?}: {rows:?}"))
}

fn tab_key(state: &mut ActivityState, app: &App, code: KeyEvent) -> Tab {
    assert_ne!(state.on_key(app, code), ActivityKey::Pass, "{code:?} is taken by the panel");
    state.tab
}

#[test]
fn opens_on_the_busy_tab() {
    let mut agent = app();
    start_agent(&mut agent, "worker-1");
    let mut state = ActivityState { tab: Tab::Sessions, ..ActivityState::default() };
    state.open(&agent);
    assert!(state.open);
    assert_eq!(state.tab, Tab::Subagents, "an agent runs");

    let mut jobs = app();
    put_job(&mut jobs, job(1, "cargo test", JobState::Running, 1000));
    let mut state = ActivityState { tab: Tab::Sessions, ..ActivityState::default() };
    state.open(&jobs);
    assert!(state.open);
    assert_eq!(state.tab, Tab::Shell, "only a job runs");

    let idle = app();
    let mut state = ActivityState { tab: Tab::Shell, ..ActivityState::default() };
    state.open(&idle);
    assert!(state.open);
    assert_eq!(state.tab, Tab::Subagents, "nothing runs");

    let mut both = app();
    start_agent(&mut both, "worker-1");
    put_job(&mut both, job(1, "cargo test", JobState::Running, 1000));
    let mut state = ActivityState { tab: Tab::Shell, ..ActivityState::default() };
    state.open(&both);
    assert_eq!(state.tab, Tab::Subagents, "an agent comes before a job");

    let mut ended = app();
    start_agent(&mut ended, "worker-1");
    stop_agent(&mut ended, "worker-1", true, "done");
    put_job(&mut ended, job(1, "cargo test", JobState::Running, 1000));
    let mut state = ActivityState::default();
    state.open(&ended);
    assert_eq!(state.tab, Tab::Shell, "an ended agent does not count as running");
}

#[test]
fn header_and_hints_per_tab() {
    let mut a = app();
    start_agent(&mut a, "worker-1");
    put_job(&mut a, job(1, "cargo test", JobState::Running, 1000));
    a.on_event(&Event::Orchestrators {
        list: vec![orchestrator(1, OrchestratorState::Working), orchestrator(2, OrchestratorState::Verifying)],
        current: AgentId::from("orchestrator-1"),
    });
    for (tab, name) in [(Tab::Subagents, "Subagents"), (Tab::Shell, "Shell"), (Tab::Sessions, "Sessions")] {
        let state = opened(&a, tab);
        let buf = paint(&a, &state, 100, 15);
        let rows = rows_of(&buf);
        let first = rows[0].trim();
        let tabs = ["Subagents", "Shell", "Sessions"].join(&" ".repeat(usize::from(space::CELL)));
        assert!(first.starts_with(&tabs), "{tab:?}: {first:?}");
        assert!(first.ends_with("esc"), "{tab:?}: {first:?}");
        for (word, open) in [("Subagents", tab == Tab::Subagents), ("Shell", tab == Tab::Shell), ("Sessions", tab == Tab::Sessions)] {
            let text = cells(&buf, 0);
            let x = text.find(word).map(|b| width_of(&text[..b]) as u16).unwrap_or(0);
            let cell = &buf[(x, 0)];
            assert_eq!(cell.modifier.contains(Modifier::BOLD), open, "{tab:?}: {word} is bold only when open");
            if !open {
                assert_eq!(cell.fg, dim(), "{tab:?}: {word} is dim");
            }
        }
        let last = rows[rows.len() - 1].as_str();
        assert!(last.contains("enter"), "{tab:?} ({name}): the keys of the selected row: {last:?}");
        if tab != Tab::Sessions {
            assert!(last.contains("ctrl+d"), "{tab:?}: a running row can be stopped: {last:?}");
        }
        assert!(rows.iter().all(|r| width_of(r) <= 100), "{tab:?}: {rows:?}");
    }
    let state = opened(&a, Tab::Subagents);
    let rows = panel(&a, &state, 100, 40);
    let pad = usize::from(Size::of(100, 40).act_pad());
    assert!(rows[..pad].iter().all(String::is_empty) && rows[rows.len() - pad..].iter().all(String::is_empty), "the padding rows of the table: {rows:?}");
    assert!(rows[pad].contains("Subagents") && rows[pad].trim_end().ends_with("esc"), "{rows:?}");
    assert!(rows[rows.len() - 1 - pad].contains("enter"), "{rows:?}");
}

#[test]
fn arrows_switch_tabs_and_wrap() {
    let a = app();
    let mut state = opened(&a, Tab::Subagents);
    assert_eq!(tab_key(&mut state, &a, key(KeyCode::Left)), Tab::Sessions, "Left from Subagents wraps");
    assert_eq!(tab_key(&mut state, &a, key(KeyCode::Right)), Tab::Subagents, "Right from Sessions wraps");
    assert_eq!(tab_key(&mut state, &a, key(KeyCode::Right)), Tab::Shell);
    assert_eq!(tab_key(&mut state, &a, key(KeyCode::Tab)), Tab::Sessions);
    assert_eq!(tab_key(&mut state, &a, key(KeyCode::Tab)), Tab::Subagents, "tab wraps");
    let back = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(tab_key(&mut state, &a, back), Tab::Sessions, "shift+tab wraps back");
    assert_eq!(tab_key(&mut state, &a, back), Tab::Shell);
    assert_eq!(tab_key(&mut state, &a, key(KeyCode::Left)), Tab::Subagents);
}

/// Focus the agent shown on row `i` of the open panel and say who it is.
fn focused(app: &App, i: usize) -> AgentId {
    let mut state = opened(app, Tab::Subagents);
    state.cursor = i;
    match state.on_key(app, key(KeyCode::Enter)) {
        ActivityKey::Focus(agent) => agent,
        other => panic!("Enter on row {i} gave {other:?}"),
    }
}

#[test]
fn subagents_running_first() {
    let mut a = app();
    start_agent(&mut a, "worker-1");
    start_agent(&mut a, "worker-2");
    stop_agent(&mut a, "worker-2", true, "done");
    std::thread::sleep(Duration::from_millis(15));
    start_agent(&mut a, "worker-3");
    start_agent(&mut a, "worker-4");
    stop_agent(&mut a, "worker-4", false, "boom");
    std::thread::sleep(Duration::from_millis(15));
    start_agent(&mut a, "worker-5");
    let order: Vec<AgentId> = (0..5).map(|i| focused(&a, i)).collect();
    let mut running: Vec<String> = order[..3].iter().map(|id| id.0.clone()).collect();
    running.sort();
    assert_eq!(running, ["worker-1", "worker-3", "worker-5"], "the three running ones come first: {order:?}");
    assert_eq!(order[3], AgentId::from("worker-4"), "then the one that ended last: {order:?}");
    assert_eq!(order[4], AgentId::from("worker-2"), "{order:?}");
}

#[test]
fn enter_focuses_and_ctrl_d_interrupts() {
    let mut a = app();
    start_agent(&mut a, "worker-1");
    start_agent(&mut a, "worker-2");
    stop_agent(&mut a, "worker-2", true, "done");
    let mut state = opened(&a, Tab::Subagents);
    assert_eq!(state.on_key(&a, key(KeyCode::Enter)), ActivityKey::Focus(AgentId::from("worker-1")));
    assert_eq!(
        state.on_key(&a, ctrl('d')),
        ActivityKey::Ops(vec![Op::AgentInterrupt { agent: AgentId::from("worker-1") }]),
        "ctrl+d stops a running agent"
    );
    state.cursor = 1;
    assert_eq!(state.on_key(&a, ctrl('d')), ActivityKey::Taken, "an ended agent cannot be stopped");
}

#[test]
fn pending_question_keys_work() {
    let mut asked = app();
    start_agent(&mut asked, "worker-1");
    asked.on_event(&message(1, MessageKind::Question));
    let mut state = opened(&asked, Tab::Subagents);
    assert_eq!(state.on_key(&asked, key(KeyCode::Char('r'))), ActivityKey::Reply(AgentId::from("worker-1")));
    assert_eq!(state.on_key(&asked, key(KeyCode::Char('y'))), ActivityKey::Taken, "a question takes no yes");
    assert_eq!(state.on_key(&asked, key(KeyCode::Char('n'))), ActivityKey::Taken, "a question takes no no");

    let mut deviating = app();
    start_agent(&mut deviating, "worker-1");
    deviating.on_event(&message(2, MessageKind::Deviation));
    let mut state = opened(&deviating, Tab::Subagents);
    assert_eq!(state.on_key(&deviating, key(KeyCode::Char('r'))), ActivityKey::Reply(AgentId::from("worker-1")));
    assert_eq!(
        state.on_key(&deviating, key(KeyCode::Char('y'))),
        ActivityKey::Answer(AgentId::from("worker-1"), Decision::Approve)
    );
    assert_eq!(
        state.on_key(&deviating, key(KeyCode::Char('n'))),
        ActivityKey::Answer(AgentId::from("worker-1"), Decision::Deny)
    );
    let rows = panel(&deviating, &state, 100, 24);
    assert!(rows.iter().any(|r| r.contains("choose a file")), "the row shows the question: {rows:?}");
}

#[test]
fn jobs_list_and_marks() {
    let mut a = app();
    put_job(&mut a, job(1, "make lint", JobState::Done { exit: 0 }, 1000));
    put_job(&mut a, job(2, "make test", JobState::Done { exit: 2 }, 3000));
    put_job(&mut a, job(3, "tail -f log", JobState::Killed, 5000));
    put_job(&mut a, job(4, "sleep 60", JobState::Running, 7000));
    let state = opened(&a, Tab::Shell);
    let rows = panel(&a, &state, 100, 40);
    let (running, killed, failed, done) = (at(&rows, "sleep 60"), at(&rows, "tail -f log"), at(&rows, "make test"), at(&rows, "make lint"));
    assert!(running < killed && killed < failed && failed < done, "running first, then newest first: {rows:?}");
    assert!(rows[running].contains(marks::mark(Mark::Running, false).0), "{:?}", rows[running]);
    assert!(rows[killed].contains('\u{25a0}'), "{:?}", rows[killed]);
    assert!(rows[failed].contains('\u{2717}') && rows[failed].contains('2'), "the mark and the exit code: {:?}", rows[failed]);
    assert!(rows[done].contains('\u{2713}'), "{:?}", rows[done]);
    assert!(rows.iter().any(|r| r.contains("you")), "who started it: {rows:?}");
    assert!(at(&rows, "Open a terminal") > done, "the terminal row is the last: {rows:?}");
}

#[test]
fn terminal_row_is_last_and_runs() {
    let none = app();
    let mut state = opened(&none, Tab::Shell);
    assert_eq!(state.on_key(&none, key(KeyCode::Enter)), ActivityKey::Do(Action::Terminal));
    let rows = panel(&none, &state, 100, 40);
    assert!(at(&rows, "No shell commands") < at(&rows, "+ Open a terminal"), "{rows:?}");

    let mut some = app();
    put_job(&mut some, job(1, "make lint", JobState::Done { exit: 0 }, 1000));
    put_job(&mut some, job(2, "sleep 60", JobState::Running, 2000));
    let mut state = opened(&some, Tab::Shell);
    state.cursor = 2;
    assert_eq!(state.on_key(&some, key(KeyCode::Enter)), ActivityKey::Do(Action::Terminal), "the row after the jobs");
    state.cursor = 0;
    assert_ne!(state.on_key(&some, key(KeyCode::Enter)), ActivityKey::Do(Action::Terminal), "a job opens its output");
}

#[test]
fn kill_and_output_ops() {
    let mut a = app();
    put_job(&mut a, job(8, "make lint", JobState::Done { exit: 0 }, 1000));
    put_job(&mut a, job(7, "sleep 60", JobState::Running, 2000));
    let mut state = opened(&a, Tab::Shell);
    assert_eq!(state.on_key(&a, ctrl('d')), ActivityKey::Ops(vec![Op::JobKill { job: JobId(7) }]));
    assert_eq!(state.on_key(&a, key(KeyCode::Enter)), ActivityKey::Ops(vec![Op::JobOutput { job: JobId(7) }]));
    assert_eq!(state.output, Some(JobId(7)), "the output of the running job is open");

    let later = Instant::now() + Duration::from_secs(2);
    assert_eq!(state.tick(&a, later), vec![Op::JobOutput { job: JobId(7) }], "a running job's output is asked for again");
    assert!(state.tick(&a, later + Duration::from_millis(500)).is_empty(), "at most once a second");
    assert_eq!(state.tick(&a, later + Duration::from_millis(1100)), vec![Op::JobOutput { job: JobId(7) }]);

    assert_ne!(state.on_key(&a, key(KeyCode::Esc)), ActivityKey::Pass);
    assert_eq!(state.output, None);
    state.cursor = 1;
    assert_eq!(state.on_key(&a, key(KeyCode::Enter)), ActivityKey::Ops(vec![Op::JobOutput { job: JobId(8) }]));
    assert!(state.tick(&a, later + Duration::from_secs(9)).is_empty(), "an ended job's output is not asked for again");
}

#[test]
fn masked_job_shows_nothing() {
    let mut a = app();
    let mut secret = job(5, "curl -H SECRET_TOKEN_123 https://example.test", JobState::Done { exit: 0 }, 1000);
    secret.masked = true;
    put_job(&mut a, secret);
    a.on_event(&Event::JobOutput { job: JobId(5), text: "SECRET_OUTPUT_456\n".into(), end: true });
    let mut state = opened(&a, Tab::Shell);
    let rows = panel(&a, &state, 100, 40);
    assert!(rows.iter().any(|r| r.contains("hidden command")), "{rows:?}");
    assert!(!rows.iter().any(|r| r.contains("SECRET")), "{rows:?}");
    assert_ne!(state.on_key(&a, key(KeyCode::Enter)), ActivityKey::Pass);
    let rows = panel(&a, &state, 100, 40);
    assert!(rows.iter().any(|r| r.contains("output is hidden")), "{rows:?}");
    assert!(!rows.iter().any(|r| r.contains("SECRET")), "neither the command nor the output: {rows:?}");
}

/// The numbers of the `line NNN` rows shown, in order.
fn shown_lines(rows: &[String]) -> Vec<u32> {
    rows.iter()
        .filter_map(|r| r.trim().strip_prefix("line "))
        .filter_map(|n| n.trim().parse().ok())
        .collect()
}

#[test]
fn output_follows_and_scrolls() {
    let mut a = app();
    put_job(&mut a, job(3, "make build", JobState::Done { exit: 0 }, 1000));
    let body: String = (1..=100).map(|i| format!("line {i:03}\n")).collect();
    a.on_event(&Event::JobOutput { job: JobId(3), text: body, end: true });
    let mut state = opened(&a, Tab::Shell);
    state.on_key(&a, key(KeyCode::Enter));
    assert_eq!(state.output, Some(JobId(3)));
    let rows = panel(&a, &state, 100, 24);
    let end = shown_lines(&rows);
    assert!(end.len() >= 2 && end.last() == Some(&100), "the last rows follow the end: {rows:?}");
    assert!(end.windows(2).all(|w| w[1] == w[0] + 1), "{end:?}");
    assert!(rows.iter().any(|r| r.contains("make build")), "the title is the command: {rows:?}");

    assert_ne!(state.on_key(&a, key(KeyCode::PageUp)), ActivityKey::Pass);
    let up = shown_lines(&panel(&a, &state, 100, 24));
    assert!(!up.is_empty() && up.last().is_some_and(|n| *n < 100), "PageUp moves up: {up:?}");
    assert!(up.windows(2).all(|w| w[1] == w[0] + 1), "{up:?}");
    state.on_key(&a, key(KeyCode::PageDown));
    assert_eq!(shown_lines(&panel(&a, &state, 100, 24)).last(), Some(&100), "PageDown returns to the end");
    state.on_key(&a, key(KeyCode::Up));
    let one = shown_lines(&panel(&a, &state, 100, 24));
    assert_eq!(one.last(), Some(&99), "Up moves one row: {one:?}");
}

#[test]
fn esc_closes_output_then_panel() {
    let mut a = app();
    put_job(&mut a, job(3, "make build", JobState::Done { exit: 0 }, 1000));
    a.on_event(&Event::JobOutput { job: JobId(3), text: "built\n".into(), end: true });
    let mut state = opened(&a, Tab::Shell);
    state.open = true;
    state.on_key(&a, key(KeyCode::Enter));
    assert_eq!(state.output, Some(JobId(3)));
    assert_ne!(state.on_key(&a, key(KeyCode::Esc)), ActivityKey::Pass);
    assert_eq!(state.output, None, "the first Esc closes the output");
    assert!(state.open, "and leaves the panel");
    assert_ne!(state.on_key(&a, key(KeyCode::Esc)), ActivityKey::Pass);
    assert!(!state.open, "the second Esc closes the panel");
}

#[test]
fn sessions_switch() {
    let mut a = app();
    a.on_event(&Event::Orchestrators {
        list: vec![orchestrator(1, OrchestratorState::Working), orchestrator(2, OrchestratorState::Verifying)],
        current: AgentId::from("orchestrator-1"),
    });
    let mut state = opened(&a, Tab::Sessions);
    let rows = panel(&a, &state, 100, 40);
    let current = at(&rows, "working");
    let other = at(&rows, "verifying");
    let chosen = marks::mark(Mark::Chosen, false).0;
    assert!(rows[current].contains(chosen), "the current session is marked: {rows:?}");
    assert!(!rows[other].contains(chosen), "{rows:?}");
    assert!(rows[current].contains('1') && rows[other].contains('2'), "the numbers: {rows:?}");
    assert_ne!(state.on_key(&a, key(KeyCode::Down)), ActivityKey::Pass);
    assert_eq!(
        state.on_key(&a, key(KeyCode::Enter)),
        ActivityKey::Ops(vec![Op::SwitchOrchestrator { agent: AgentId::from("orchestrator-2") }])
    );

    let mut alone = app();
    alone.on_event(&Event::Orchestrators {
        list: vec![orchestrator(1, OrchestratorState::Working)],
        current: AgentId::from("orchestrator-1"),
    });
    let state = opened(&alone, Tab::Sessions);
    let rows = panel(&alone, &state, 100, 40);
    assert!(rows.iter().any(|r| r.contains("One session. /orchestrator starts another")), "{rows:?}");
}

#[test]
fn counts_text() {
    assert_eq!(activity::counts(&app()), "");
    let mut one = app();
    start_agent(&mut one, "worker-1");
    assert_eq!(activity::counts(&one), "1 subagent");
    let mut shell = app();
    put_job(&mut shell, job(1, "sleep 60", JobState::Running, 1000));
    assert_eq!(activity::counts(&shell), "1 shell");
    let mut many = app();
    for id in ["worker-1", "worker-2", "worker-3"] {
        start_agent(&mut many, id);
    }
    stop_agent(&mut many, "worker-3", true, "done");
    for n in 1..=3 {
        put_job(&mut many, job(n, "sleep 60", JobState::Running, 1000 + u64::from(n)));
    }
    put_job(&mut many, job(9, "make lint", JobState::Done { exit: 0 }, 500));
    assert_eq!(activity::counts(&many), "2 subagents \u{b7} 3 shells", "only the running ones count");
}

#[test]
fn fits_at_four_widths() {
    let mut a = app();
    start_agent(&mut a, "worker-1");
    start_agent(&mut a, "worker-2");
    stop_agent(&mut a, "worker-2", true, &"a long summary of what the agent did ".repeat(12));
    put_job(&mut a, job(1, &format!("cargo test {}", "--all-features ".repeat(20)), JobState::Done { exit: 2 }, 1000));
    put_job(&mut a, job(2, "sleep 60", JobState::Running, 2000));
    a.on_event(&Event::Orchestrators {
        list: vec![orchestrator(1, OrchestratorState::Working), orchestrator(2, OrchestratorState::Verifying)],
        current: AgentId::from("orchestrator-1"),
    });
    for width in [60u16, 80, 120, 200] {
        for tab in [Tab::Subagents, Tab::Shell, Tab::Sessions] {
            let state = opened(&a, tab);
            let rows = panel(&a, &state, width, 40);
            for row in &rows {
                assert!(width_of(row) <= usize::from(width), "{tab:?} at {width}: {row:?}");
            }
            match tab {
                Tab::Subagents => assert!(rows.iter().any(|r| r.contains('\u{2026}')), "the activity is cut at {width}: {rows:?}"),
                Tab::Shell => {
                    assert!(rows.iter().any(|r| r.contains('\u{2026}')), "the command is cut at {width}: {rows:?}");
                    let failed = rows.iter().find(|r| r.contains('\u{2717}')).unwrap_or_else(|| panic!("no failed row: {rows:?}"));
                    assert!(failed.contains('2'), "the exit code is never cut at {width}: {failed:?}");
                }
                Tab::Sessions => {}
            }
        }
    }
}

#[test]
fn opens_over_the_first_screen() {
    let mut h = H43::new(80, 24);
    h.app.full = true;
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    h.draw();
    assert!(!h.rows().iter().any(|r| r.contains("Subagents")), "no panel yet: {:?}", h.rows());
    h.key(ctrl('t'));
    h.draw();
    let rows = h.rows();
    assert!(h.state.activity.open, "ctrl+t opens the panel before the first turn");
    assert!(rows.iter().any(|r| r.contains("Subagents") && r.contains("Sessions")), "{rows:?}");
    h.key(key(KeyCode::Esc));
    h.draw();
    let rows = h.rows();
    assert!(!h.state.activity.open, "Esc closes it");
    assert!(!rows.iter().any(|r| r.contains("Subagents")), "{rows:?}");
}
