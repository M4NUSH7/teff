//! Tests of the shell: transcript rows, markdown, keys, the screen, the colour rule, the
//! guard and the headless printer. They live here, not in `tests/`, because `teff` is a
//! binary crate and an integration test cannot reach its modules.

mod agents;
mod agent_ids;
mod app;
mod attach;
mod cli;
mod colour;
mod editor;
mod engine;
mod f41_07_screen_harness;
mod f43_01_blocks_store;
mod f43_02_frame_layout;
mod f43_03_alt_screen;
mod f43_04_resize_one_redraw;
mod f43_05a_scroll_follow;
mod f43_05b_search_copy;
mod f43_07a_dialog_stack;
mod f43_07b_command_palette;
mod f43_08_markdown_blocks;
mod f43_09_diff_blocks;
mod f43_10_shell_blocks;
mod f43_11_welcome_context_blocks;
mod f43_12_resume_transcript;
mod f43_13_screen_setting;
mod f43_14_rebase_frame_tests;
mod f43_15_rebase_content_tests;
mod f43_16_review_fixes;
mod f43_17_review_fixes;
mod f43_18_review_fixes;
mod f50_01_home;
mod f50_02_prompt;
mod f50_03_select;
mod f50_04_controls;
mod f50_06_activity;
mod f50_13_review_fixes;
mod f53_01_conversation;
mod f53_03_menus;
mod f53_02_prompt_home;
mod f53_04_lists_panels;
mod f53_05_screen_states;
mod f53_12_review_fixes;
mod f53_13_menus_picture;
mod f53_14_last_picture;
mod f53_rules;
mod f54_07_providers_screen;
mod f54_08_decisions_screen;
mod f54_09_ranked_lists;
mod f54_10_session_screen;
mod f54_11_model_rows_scene;
mod f54_13_popup_and_paste;
mod f54_22_resume_scene;
mod f54_28_worker_rows;
mod f54_42_review_fixes;
mod f56_03_paste_timing;
mod f55_01_list_rows;
mod f55_03_pause_block;
mod f55_12_w1_fixes;
mod w50_notices;
mod w50_tabs;
mod w50_wheel;

/// The alternate-screen and wheel flags are process-wide: every test that sets or clears them holds this lock.
pub(super) static ALT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

mod full_content;
mod full_frame;
mod focus;
mod frames;
mod guard;
mod h43;
mod headless;
mod highlight;
mod context_grid;
mod streaming;
mod markdown;
mod menu;
mod menu_empty;
mod menu_search;
mod messages;
mod layout;
mod p45_03b_slash_agent_list_rows;
mod pinned;
mod popup;
mod resize;
mod rules;
mod screen;
mod shell_mode;
mod stats_view;
mod strip;
mod term;
mod transcript;
mod ux;
mod vt;
mod welcome;

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::backend::TestBackend;
use teff_core::protocol::{
    CallId, Event, GateVerdict, OutputStyle, PermissionMode, Role, SessionId, TaskId, TextKind,
    ToolStatus, TurnId,
};

use teff_core::protocol::{MenuKey, MenuRow, Op};

use crate::transcript::Line;
use crate::tui::ShellInfo;
use crate::tui::app::App;

/// The clock of a layout that reads no time-driven text.
pub fn frame_time() -> Instant {
    Instant::now()
}

pub fn texts(lines: &[Line]) -> Vec<String> {
    lines.iter().map(Line::text).collect()
}

pub fn started(project: &str, branch: Option<&str>, mode: PermissionMode) -> Event {
    Event::SessionStarted {
        session: SessionId::from("s1"),
        project: project.into(),
        branch: branch.map(str::to_owned),
        mode,
        output_style: OutputStyle::Efficient,
        model: None,
        effort: None,
    }
}

/// `SessionStarted` with the orchestrator's model and effort.
pub fn started_with(model: Option<&str>, effort: Option<&str>) -> Event {
    Event::SessionStarted {
        session: SessionId::from("s1"),
        project: "shop-api".into(),
        branch: Some("feat/x".into()),
        mode: PermissionMode::Manual,
        output_style: OutputStyle::Efficient,
        model: model.map(str::to_owned),
        effort: effort.map(str::to_owned),
    }
}

pub fn tool(call: &str, role: Role, task: Option<&str>, name: &str, target: &str) -> Event {
    Event::ToolStarted {
        call: CallId::from(call),
        role,
        task: task.map(TaskId::from),
        tool: name.into(),
        target: target.into(),
    }
}

pub fn finished(call: &str, status: ToolStatus, summary: Option<&str>) -> Event {
    Event::ToolFinished {
        call: CallId::from(call),
        status,
        duration_ms: 5,
        summary: summary.map(str::to_owned),
    }
}

pub fn status(
    role: Role,
    task: Option<&str>,
    verb: &str,
    target: &str,
    reason: Option<&str>,
) -> Event {
    Event::Status {
        role,
        task: task.map(TaskId::from),
        verb: verb.into(),
        target: target.into(),
        reason: reason.map(str::to_owned),
    }
}

pub fn text(kind: TextKind, text: &str, done: bool) -> Event {
    Event::Text {
        kind,
        text: text.into(),
        done,
    }
}

pub fn plan(tasks: u32, understanding: &str) -> Event {
    Event::Plan {
        tasks,
        understanding: understanding.into(),
        steps: Vec::new(),
        revision: 0,
    }
}

pub fn gate(verdict: GateVerdict, weight: f32) -> Event {
    Event::Gate {
        verdict,
        weight,
        missing: Vec::new(),
        conflicts: Vec::new(),
    }
}

pub fn turn_started() -> Event {
    Event::TurnStarted {
        turn: TurnId::from("t1"),
    }
}

pub fn turn_ended() -> Event {
    Event::TurnEnded {
        turn: TurnId::from("t1"),
    }
}

pub fn usage(input: u64, cache_read: u64, cost: f64, ctx: f32, model: &str) -> Event {
    Event::Usage {
        input,
        output: 10,
        cache_read,
        cache_write: 0,
        reasoning: 0,
        cost_usd: cost,
        context_used: ctx,
        model: model.into(),
    }
}

/// The screen of a test backend, one string per row with trailing spaces trimmed.
pub fn screen_rows(backend: &TestBackend) -> Vec<String> {
    buffer_rows(backend.buffer())
}

/// The scrollback of a test backend (what scrolled off the top), oldest row first.
pub fn scrollback_rows(backend: &TestBackend) -> Vec<String> {
    buffer_rows(backend.scrollback())
}

fn buffer_rows(buffer: &ratatui::buffer::Buffer) -> Vec<String> {
    let width = usize::from(buffer.area.width);
    buffer
        .content
        .chunks(width)
        .map(|row| {
            row.iter()
                .map(|c| c.symbol())
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}

/// The plan 17 sample as events (the user's prompt is sent by the shell).
pub fn sample_events() -> Vec<Event> {
    vec![
        started(
            "shop-api",
            Some("feat/refresh-tokens"),
            PermissionMode::Manual,
        ),
        turn_started(),
        plan(4, "refresh tokens"),
        gate(GateVerdict::Yes, 0.88),
        tool(
            "c1",
            Role::Worker,
            Some("T1"),
            "edit",
            "src/auth/refresh.ts",
        ),
        finished("c1", ToolStatus::Ok, None),
        tool(
            "c2",
            Role::Implementor,
            Some("T2"),
            "edit",
            "src/auth/session.ts",
        ),
        finished("c2", ToolStatus::Ok, None),
        status(
            Role::Reviewer,
            Some("T1"),
            "",
            "",
            Some("refresh.ts:42 failed typecheck"),
        ),
        tool(
            "c3",
            Role::Implementor,
            Some("T1"),
            "edit",
            "src/auth/refresh.ts",
        ),
        finished("c3", ToolStatus::Ok, None),
        status(Role::Reviewer, Some("T1"), "approved", "", None),
        Event::Commit {
            subject: "feat: add refresh token rotation".into(),
            branch: "feat/refresh-tokens".into(),
            sha: "abc1234".into(),
        },
        turn_ended(),
    ]
}

/// The plan 17 example in the ADR 0007 look: the prompt, a blank line, then the seven
/// transcript lines, tool calls as `● Name(target)`.
pub const SAMPLE: [&str; 9] = [
    "› add refresh tokens to auth",
    "",
    "plan  4 tasks  gate yes 0.88",
    "● T1 worker  Edit(src/auth/refresh.ts)",
    "● T2 impl    Edit(src/auth/session.ts)",
    "T1 review  (refresh.ts:42 failed typecheck)",
    "● T1 impl    Edit(src/auth/refresh.ts)",
    "T1 review  approved",
    "commit     feat: add refresh token rotation",
];

pub fn app() -> App {
    let mut app = App::new(&ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
        resize_settle_ms: 0,
    });
    app.on_event(&started("shop-api", Some("main"), PermissionMode::Manual));
    app
}

pub fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

pub fn press(app: &mut App, code: KeyCode) -> Vec<Op> {
    app.on_key(key(code), Instant::now()).ops
}

pub fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        app.on_key(key(KeyCode::Char(c)), Instant::now());
    }
}

pub fn row(key: &str, cells: &[&str]) -> MenuRow {
    MenuRow {
        key: key.into(),
        cells: cells.iter().map(|c| (*c).to_string()).collect(),
        dim: false,
        ..MenuRow::default()
    }
}

pub fn plain_key(key: &str, label: &str) -> MenuKey {
    MenuKey {
        key: key.into(),
        label: label.into(),
        prompt: None,
    }
}
