//! Ctrl+C in the shell, the wheel over the activity panel, lines while a menu is open, the list window, the last output of a job.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Size;
use ratatui::text::Line as RLine;
use teff_core::protocol::{CommandInfo, Event, JobId, JobInfo, JobOrigin, JobState, Op, PermissionMode, TextKind};

use super::h43::H43;
use super::{app, plain_key, row, started, text, texts};
use crate::tui::activity::{ActivityKey, ActivityState, Tab};
use crate::tui::app::App;
use crate::tui::complete;
use crate::tui::space;

fn job(id: u32, state: JobState) -> JobInfo {
    let ended_ms = (state != JobState::Running).then_some(1500);
    JobInfo {
        id: JobId(id),
        origin: JobOrigin::User,
        command: format!("cmd {id}"),
        masked: false,
        background: false,
        state,
        started_ms: 1000,
        ended_ms,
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

fn line_text(line: &RLine<'static>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

/// An open panel on the Shell tab with the cursor on its first row.
fn shell_panel(app: &App) -> ActivityState {
    let mut state = ActivityState::default();
    state.open(app);
    state.tab = Tab::Shell;
    state.cursor = 0;
    state
}

// ---- 1: Ctrl+C in the shell ----

#[cfg(windows)]
#[test]
fn hold_ctrl_c_holds_both_listeners() {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let _enter = rt.enter();
    let (ctrl_c, ctrl_break) = crate::tui::handover::hold_ctrl_c();
    assert!(ctrl_c.is_some(), "the Ctrl+C listener is held");
    assert!(ctrl_break.is_some(), "the Ctrl+Break listener is held");
}

// ---- 2: the wheel over the activity panel ----

#[test]
fn wheel_up_never_closes_the_panel() {
    let mut h = H43::new(80, 24);
    h.app.full = true;
    h.event(&started("shop-api", Some("main"), PermissionMode::Manual));
    for id in 1..=4 {
        h.app.on_event(&Event::Job { job: job(id, JobState::Done { exit: 0 }) });
    }
    h.state.activity.open(&h.app);
    h.state.activity.tab = Tab::Shell;
    h.state.activity.cursor = 1;
    h.state.wheel(&mut h.app, true, Size::new(80, 24), Instant::now());
    assert!(h.state.activity.open, "one notch up leaves the panel open");
    assert_eq!(h.state.activity.cursor, 0, "the cursor stops on the first row");
}

// ---- 3: lines while a menu is open ----

#[test]
fn shell_text_reaches_the_transcript_while_a_menu_is_open() {
    let mut a = app();
    a.full = true;
    a.on_event(&menu_event());
    assert!(a.menu.is_some(), "the menu is open");
    let lines = a.on_event(&text(TextKind::Shell, "job 1 ended: exit 0", true));
    assert!(texts(&lines).iter().any(|t| t.contains("job 1 ended")), "the line is in the transcript: {lines:?}");
    assert!(a.menu_note.is_none(), "and it is not the note of the menu");
    a.on_event(&text(TextKind::ShellMasked, "job 2 ended: exit 0", true));
    assert!(a.menu_note.is_none(), "a masked line is not the note either");

    let finding = a.on_event(&text(TextKind::Finding, "saved", true));
    assert!(finding.is_empty(), "every other kind is still the note: {finding:?}");
    assert!(a.menu_note.is_some(), "the note of the menu is set");
}

// ---- 4: the window of the `/` list ----

#[test]
fn the_picked_row_is_always_in_the_list() {
    let list: Vec<CommandInfo> = (0..40).map(|i| CommandInfo::new(&format!("cmd{i:02}"), &format!("Summary {i}"))).collect();
    let mut drawn = None;
    for selected in [0, 9, 10, 12, 25, 39] {
        let rows: Vec<String> = complete::lines_full(&list, "/", selected, 60, 30).iter().map(line_text).collect();
        let picked = format!("/cmd{selected:02}");
        let marked: Vec<&String> = rows.iter().filter(|r| r.contains('\u{2503}')).collect();
        assert_eq!(marked.len(), 1, "one picked row at {selected}: {rows:#?}");
        assert!(marked[0].contains(&picked), "the picked row {picked} is the marked one: {rows:#?}");
        let bar = usize::from(space::ROW_BAR);
        let text = usize::from(space::TEXT);
        assert_eq!(marked[0].chars().nth(bar), Some('\u{2503}'), "the bar stands in the first column: {rows:#?}");
        assert!(marked[0].chars().skip(text).collect::<String>().starts_with(&picked), "the text stands in the text column: {rows:#?}");
        let shown = rows.iter().filter(|r| r.contains("/cmd")).count();
        assert_eq!(shown, 10, "ten rows at {selected}: {rows:#?}");
        let more = format!("{}+30 more", " ".repeat(text));
        assert_eq!(rows.iter().filter(|r| r.trim_end() == more).count(), 1, "the count stands in the text column: {rows:#?}");
        drawn.get_or_insert(rows.len());
        assert_eq!(drawn, Some(rows.len()), "the number of drawn rows does not change");
    }
}

// ---- 5: the last output of a job ----

#[test]
fn an_ended_job_is_asked_for_until_its_end_is_in() {
    let mut a = app();
    a.on_event(&Event::Job { job: job(7, JobState::Running) });
    let mut state = shell_panel(&a);
    assert_ne!(state.on_key(&a, KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)), ActivityKey::Pass);
    assert_eq!(state.output, Some(JobId(7)));
    a.on_event(&Event::JobOutput { job: JobId(7), text: "early\n".into(), end: false });
    a.on_event(&Event::Job { job: job(7, JobState::Done { exit: 0 }) });

    let later = Instant::now() + Duration::from_secs(2);
    assert_eq!(state.tick(&a, later), vec![Op::JobOutput { job: JobId(7) }], "the end is not in: ask once more");
    assert!(state.tick(&a, later + Duration::from_millis(500)).is_empty(), "at most once a second");
    assert_eq!(state.tick(&a, later + Duration::from_millis(1100)), vec![Op::JobOutput { job: JobId(7) }], "still not in");

    a.on_event(&Event::JobOutput { job: JobId(7), text: "early\nlate\n".into(), end: true });
    assert!(state.tick(&a, later + Duration::from_secs(9)).is_empty(), "the end is in: nothing more is asked");
}

#[test]
fn a_text_of_another_job_is_not_its_end() {
    let mut a = app();
    a.on_event(&Event::Job { job: job(7, JobState::Running) });
    a.on_event(&Event::Job { job: job(8, JobState::Done { exit: 0 }) });
    let mut state = shell_panel(&a);
    state.output = Some(JobId(7));
    a.on_event(&Event::Job { job: job(7, JobState::Done { exit: 0 }) });
    a.on_event(&Event::JobOutput { job: JobId(8), text: "other\n".into(), end: true });
    let later = Instant::now() + Duration::from_secs(2);
    assert_eq!(state.tick(&a, later), vec![Op::JobOutput { job: JobId(7) }], "the end of job 8 is not the end of job 7");
}

// ---- 6: an ended job never runs again ----

#[test]
fn an_ended_job_never_goes_back_to_running() {
    let mut a = app();
    a.on_event(&Event::Job { job: job(3, JobState::Done { exit: 0 }) });
    a.on_event(&Event::Job { job: job(3, JobState::Running) });
    assert_eq!(a.jobs.len(), 1, "one entry per id");
    assert_eq!(a.jobs[0].state, JobState::Done { exit: 0 }, "the late running event is ignored");

    a.on_event(&Event::Job { job: job(4, JobState::Running) });
    a.on_event(&Event::Job { job: job(4, JobState::Killed) });
    let known = a.jobs.iter().find(|j| j.id == JobId(4)).expect("job 4");
    assert_eq!(known.state, JobState::Killed, "a running entry still takes its end");
}
