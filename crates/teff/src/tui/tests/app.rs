//! Key handling and shell state.

use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use teff_core::protocol::{
    AgentId, ApprovalDecision, Event, Op, OutputStyle, PermissionMode, RequestId, Role,
};

use super::*;
use crate::tui::ShellInfo;
use crate::tui::app::{App, Out};

fn info() -> ShellInfo {
    ShellInfo {
        style: OutputStyle::Efficient,
        initial_prompt: None,
        clear_on_start: false,
    }
}

fn app() -> App {
    let mut app = App::new(&info());
    app.on_event(&started("shop-api", Some("main"), PermissionMode::Manual));
    app
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn mod_key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, modifiers)
}

fn type_text(app: &mut App, text: &str, now: Instant) {
    for c in text.chars() {
        app.on_key(key(KeyCode::Char(c)), now);
    }
}

fn send(app: &mut App, text: &str, now: Instant) -> Out {
    type_text(app, text, now);
    app.on_key(key(KeyCode::Enter), now)
}

fn ask(request: &str) -> Event {
    Event::ApprovalRequested {
        request: RequestId::from(request),
        call: None,
        action: format!("run {request}"),
        reason: "not allow-listed".into(),
    }
}

#[test]
fn enter_sends_a_prompt_and_echoes_it() {
    let mut app = app();
    let now = Instant::now();
    let out = send(&mut app, "add refresh tokens", now);
    assert_eq!(
        out.ops,
        [Op::UserPrompt {
            images: Vec::new(),
            text: "add refresh tokens".into()
        }]
    );
    assert_eq!(texts(&out.lines), ["› add refresh tokens", ""]);
    assert!(app.input.is_empty());
}

#[test]
fn an_empty_line_sends_nothing() {
    let mut app = app();
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert!(out.ops.is_empty() && out.lines.is_empty());
    let out = send(&mut app, "   ", Instant::now());
    assert!(out.ops.is_empty());
}

#[test]
fn a_slash_line_becomes_a_slash_command() {
    let mut app = app();
    let now = Instant::now();
    let out = send(&mut app, "/mode auto", now);
    assert_eq!(
        out.ops,
        [Op::SlashCommand {
            name: "mode".into(),
            args: "auto".into()
        }]
    );
    let out = send(&mut app, "/help", now);
    assert_eq!(
        out.ops,
        [Op::SlashCommand {
            name: "help".into(),
            args: String::new()
        }]
    );
    let out = send(&mut app, "/note  two  spaces ", now);
    assert_eq!(
        out.ops,
        [Op::SlashCommand {
            name: "note".into(),
            args: " two  spaces ".into()
        }]
    );
}

#[test]
fn alt_and_shift_enter_insert_a_newline() {
    let mut app = app();
    let now = Instant::now();
    type_text(&mut app, "a", now);
    app.on_key(mod_key(KeyCode::Enter, KeyModifiers::ALT), now);
    type_text(&mut app, "b", now);
    app.on_key(mod_key(KeyCode::Enter, KeyModifiers::SHIFT), now);
    type_text(&mut app, "c", now);
    assert_eq!(app.input.text(), "a\nb\nc");
    let out = app.on_key(key(KeyCode::Enter), now);
    assert_eq!(
        out.ops,
        [Op::UserPrompt {
            images: Vec::new(),
            text: "a\nb\nc".into()
        }]
    );
    assert_eq!(texts(&out.lines), ["› a", "  b", "  c", ""]);
}

#[test]
fn up_and_down_walk_this_sessions_prompts() {
    let mut app = app();
    let now = Instant::now();
    send(&mut app, "one", now);
    send(&mut app, "two", now);
    type_text(&mut app, "draft", now);
    app.on_key(key(KeyCode::Up), now);
    assert_eq!(app.input.text(), "two");
    app.on_key(key(KeyCode::Up), now);
    assert_eq!(app.input.text(), "one");
    app.on_key(key(KeyCode::Up), now);
    assert_eq!(app.input.text(), "one");
    app.on_key(key(KeyCode::Down), now);
    assert_eq!(app.input.text(), "two");
    app.on_key(key(KeyCode::Down), now);
    assert_eq!(app.input.text(), "draft");
}

#[test]
fn up_inside_multi_line_text_moves_the_cursor_first() {
    let mut app = app();
    let now = Instant::now();
    send(&mut app, "old", now);
    type_text(&mut app, "a", now);
    app.on_key(mod_key(KeyCode::Enter, KeyModifiers::ALT), now);
    type_text(&mut app, "b", now);
    app.on_key(key(KeyCode::Up), now);
    assert_eq!(
        app.input.text(),
        "a\nb",
        "the first Up moves within the text"
    );
    app.on_key(key(KeyCode::Up), now);
    assert_eq!(app.input.text(), "old");
}

#[test]
fn escape_clears_the_input() {
    let mut app = app();
    let now = Instant::now();
    type_text(&mut app, "oops", now);
    app.on_key(key(KeyCode::Esc), now);
    assert!(app.input.is_empty());
}

#[test]
fn ctrl_c_interrupts_a_running_turn() {
    let mut app = app();
    let now = Instant::now();
    app.on_event(&turn_started());
    let out = app.on_key(mod_key(KeyCode::Char('c'), KeyModifiers::CONTROL), now);
    assert_eq!(out.ops, [Op::Interrupt]);
    assert!(app.notice(now).is_none());
    app.on_event(&turn_ended());
    let out = app.on_key(mod_key(KeyCode::Char('c'), KeyModifiers::CONTROL), now);
    assert!(
        out.ops.is_empty(),
        "the first press with no turn only warns"
    );
}

#[test]
fn two_ctrl_c_within_two_seconds_quit() {
    let mut app = app();
    let t0 = Instant::now();
    let ctrl_c = mod_key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let out = app.on_key(ctrl_c, t0);
    assert!(out.ops.is_empty());
    assert_eq!(app.notice(t0), Some("press ctrl+c again to quit"));
    let out = app.on_key(ctrl_c, t0 + Duration::from_millis(1900));
    assert_eq!(out.ops, [Op::Shutdown]);
}

#[test]
fn a_late_second_ctrl_c_only_warns_again() {
    let mut app = app();
    let t0 = Instant::now();
    let ctrl_c = mod_key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    app.on_key(ctrl_c, t0);
    let late = t0 + Duration::from_millis(2100);
    app.tick(late);
    assert!(app.notice(late).is_none());
    let out = app.on_key(ctrl_c, late);
    assert!(out.ops.is_empty());
    assert!(app.notice(late).is_some());
}

#[test]
fn typing_between_ctrl_c_presses_resets_the_quit() {
    let mut app = app();
    let t0 = Instant::now();
    let ctrl_c = mod_key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    app.on_key(ctrl_c, t0);
    app.on_key(key(KeyCode::Char('x')), t0);
    let out = app.on_key(ctrl_c, t0 + Duration::from_millis(500));
    assert!(out.ops.is_empty());
}

#[test]
fn ctrl_d_quits_only_on_an_empty_input() {
    let mut app = app();
    let now = Instant::now();
    let ctrl_d = mod_key(KeyCode::Char('d'), KeyModifiers::CONTROL);
    assert_eq!(app.on_key(ctrl_d, now).ops, [Op::Shutdown]);
    type_text(&mut app, "text", now);
    assert!(app.on_key(ctrl_d, now).ops.is_empty());
}

#[test]
fn shift_tab_toggles_manual_and_auto() {
    let mut app = app();
    let now = Instant::now();
    let tab = key(KeyCode::BackTab);
    let out = app.on_key(tab, now);
    assert_eq!(
        out.ops,
        [Op::SetMode {
            mode: PermissionMode::Auto
        }]
    );
    assert_eq!(app.mode, PermissionMode::Manual, "the bar waits for the engine");
    app.on_event(&Event::ModeChanged {
        mode: PermissionMode::Auto,
    });
    assert_eq!(app.mode, PermissionMode::Auto);
    let out = app.on_key(tab, now);
    assert_eq!(
        out.ops,
        [Op::SetMode {
            mode: PermissionMode::Manual
        }]
    );
    app.on_event(&Event::ModeChanged {
        mode: PermissionMode::Manual,
    });
    assert_eq!(app.mode, PermissionMode::Manual);
}

#[test]
fn shift_tab_from_yolo_goes_to_manual() {
    let mut app = App::new(&info());
    app.on_event(&started("p", None, PermissionMode::Yolo));
    let now = Instant::now();
    let out = app.on_key(key(KeyCode::BackTab), now);
    assert_eq!(
        out.ops,
        [Op::SetMode {
            mode: PermissionMode::Manual
        }]
    );
}

#[test]
fn a_refused_switch_leaves_the_bar_however_late_the_error_comes() {
    let mut app = app();
    let now = Instant::now();
    app.on_key(key(KeyCode::BackTab), now);
    // an unrelated error, then time passing, then the refusal: the bar never moved
    app.on_event(&Event::Error {
        message: "something else".into(),
    });
    app.tick(now + Duration::from_secs(5));
    app.on_event(&Event::Error {
        message: "mode change refused".into(),
    });
    assert_eq!(app.mode, PermissionMode::Manual);
    // the next toggle starts from the shown mode again
    let out = app.on_key(key(KeyCode::BackTab), now);
    assert_eq!(
        out.ops,
        [Op::SetMode {
            mode: PermissionMode::Auto
        }]
    );
    app.on_event(&Event::ModeChanged {
        mode: PermissionMode::Auto,
    });
    assert_eq!(app.mode, PermissionMode::Auto);
}

#[test]
fn approval_keys_map_to_decisions_in_arrival_order() {
    let mut app = app();
    let now = Instant::now();
    for r in ["r1", "r2", "r3"] {
        assert!(app.on_event(&ask(r)).is_empty());
    }
    let decide = |app: &mut App, c: char| app.on_key(key(KeyCode::Char(c)), now).ops;
    assert_eq!(
        decide(&mut app, 'y'),
        [Op::Approval {
            request: "r1".into(),
            decision: ApprovalDecision::AllowOnce
        }]
    );
    assert_eq!(
        decide(&mut app, 'a'),
        [Op::Approval {
            request: "r2".into(),
            decision: ApprovalDecision::AllowAlways
        }]
    );
    assert_eq!(
        decide(&mut app, 'n'),
        [Op::Approval {
            request: "r3".into(),
            decision: ApprovalDecision::Deny
        }]
    );
    assert!(app.approvals.is_empty());
}

#[test]
fn an_open_prompt_keeps_the_input_and_does_not_send_it() {
    let mut app = app();
    let now = Instant::now();
    type_text(&mut app, "half a thought", now);
    app.on_event(&ask("r1"));
    let out = app.on_key(key(KeyCode::Enter), now);
    assert!(out.ops.is_empty());
    let out = app.on_key(key(KeyCode::Char('x')), now);
    assert!(out.ops.is_empty());
    assert_eq!(app.input.text(), "half a thought");
    assert_eq!(app.approvals.len(), 1);
    app.on_key(key(KeyCode::Char('y')), now);
    let out = app.on_key(key(KeyCode::Enter), now);
    assert_eq!(
        out.ops,
        [Op::UserPrompt {
            images: Vec::new(),
            text: "half a thought".into()
        }]
    );
}

#[test]
fn key_releases_are_ignored() {
    let mut app = app();
    let mut release = key(KeyCode::Char('x'));
    release.kind = KeyEventKind::Release;
    app.on_key(release, Instant::now());
    assert!(app.input.is_empty());
}

#[test]
fn a_paste_goes_into_the_input_unless_a_prompt_is_open() {
    let mut app = app();
    app.on_paste("line one\r\nline two");
    assert_eq!(app.input.text(), "line one\nline two");
    app.on_event(&ask("r1"));
    app.on_paste("ignored");
    assert_eq!(app.input.text(), "line one\nline two");
}

#[test]
fn the_bar_state_follows_events() {
    let mut app = app();
    assert_eq!(
        (app.project.as_str(), app.branch.as_deref()),
        ("shop-api", Some("main"))
    );
    app.on_event(&status(
        Role::Implementor,
        Some("T1"),
        "editing",
        "a.rs",
        None,
    ));
    assert_eq!(app.role, Role::Implementor);
    let id = AgentId::from("a1");
    let started = |agent: &AgentId| Event::SubagentStarted {
        agent: agent.clone(),
        role: Role::Worker,
        task: None,
        session: None,
    };
    let stopped = |agent: &AgentId| Event::SubagentStopped {
        agent: agent.clone(),
        ok: true,
        summary: String::new(),
    };
    app.on_event(&started(&id));
    app.on_event(&started(&AgentId::from("a2")));
    app.on_event(&started(&id));
    assert_eq!(app.subagents_running, 2);
    app.on_event(&stopped(&id));
    app.on_event(&stopped(&id));
    assert_eq!(app.subagents_running, 1);
    assert!(!app.ended);
    app.on_event(&Event::SessionEnded);
    assert!(app.ended);
}

#[test]
fn the_initial_prompt_is_sent_like_a_typed_one() {
    let mut app = app();
    let out = app.submit("fix the build".into());
    assert_eq!(
        out.ops,
        [Op::UserPrompt {
            images: Vec::new(),
            text: "fix the build".into()
        }]
    );
    assert_eq!(texts(&out.lines), ["› fix the build", ""]);
}

// ---- the diff in the live area ----

fn long_edit() -> Event {
    let old: String = (0..30).map(|i| format!("word{i} ")).collect();
    let new = old.replace("word20", "changed20");
    Event::Diff {
        path: "src/auth/refresh.ts".into(),
        old: format!("a\n{old}\nz\n"),
        new: format!("a\n{new}\nz\n"),
    }
}

fn live(app: &App) -> Vec<String> {
    let plan = crate::tui::view::Plan::new_full(app, 60, 24, 0, false, Instant::now());
    plan.popup
        .unwrap_or(plan.live)
        .iter()
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
        .collect()
}

fn diff_kinds(lines: &[crate::transcript::Line]) -> usize {
    lines
        .iter()
        .filter(|l| l.kind == crate::transcript::LineKind::Diff)
        .count()
}

#[test]
fn a_diff_that_fits_goes_straight_to_the_scrollback() {
    let mut app = app();
    app.set_width(80);
    let lines = app.on_event(&Event::Diff {
        path: "src/a.rs".into(),
        old: "fn a() {}\nlet x = 1;\n".into(),
        new: "fn a() {}\nlet x = 2;\n".into(),
    });
    assert!(app.diff.is_none());
    assert_eq!(texts(&lines)[0], "  src/a.rs +1 −1");
    assert!(lines.len() > 2 && diff_kinds(&lines) == lines.len());
    // 80 columns stack: the old line above the new one
    let all = texts(&lines);
    let old = all.iter().position(|t| t.starts_with("2 - let x = 1;")).unwrap();
    assert!(all[old + 1].starts_with("2 + let x = 2;"), "{all:?}");
}

#[test]
fn a_clipped_diff_stays_live_scrolls_and_commits_on_esc() {
    let mut app = app();
    app.full = true;
    app.set_width(60);
    let now = Instant::now();
    let lines = app.on_event(&long_edit());
    assert_eq!(texts(&lines), ["  src/auth/refresh.ts +1 −1"], "only the header is final");
    assert!(app.diff.is_some());

    let first = live(&app);
    assert!(!first.is_empty() && first.len() <= 16, "{first:?}");
    assert!(first.iter().any(|r| r.contains('…')), "{first:?}");

    app.on_key(key(KeyCode::Right), now);
    let moved = live(&app);
    assert_ne!(first, moved, "Right scrolled the text");
    assert_eq!(app.diff.as_ref().unwrap().offset(), 8);
    let num = |rows: &[String]| rows.iter().map(|r| r.chars().take(4).collect::<String>()).collect::<Vec<_>>();
    assert_eq!(num(&first), num(&moved), "the numbers and gutters stay");
    app.on_key(key(KeyCode::Left), now);
    assert_eq!(live(&app), first);
    app.on_key(key(KeyCode::Right), now);

    let out = app.on_key(key(KeyCode::Esc), now);
    assert!(app.diff.is_none());
    assert_eq!(diff_kinds(&out.lines), out.lines.len());
    assert_eq!(texts(&out.lines)[..moved.len()], moved[..], "committed at the offset it was left at");
    assert!(live(&app).is_empty());
}

#[test]
fn the_next_transcript_line_commits_the_live_diff_first() {
    let mut app = app();
    app.full = true;
    app.set_width(60);
    app.on_event(&long_edit());
    app.on_key(key(KeyCode::Right), Instant::now());
    let shown = live(&app);
    // no line, no commit
    assert!(app.on_event(&usage(1, 0, 0.0, 0.1, "m")).is_empty());
    assert!(app.diff.is_some());
    let lines = app.on_event(&Event::Error { message: "boom".into() });
    assert!(app.diff.is_none());
    let t = texts(&lines);
    assert_eq!(t[..shown.len()], shown[..]);
    assert!(lines.last().is_some_and(|l| l.slot.is_some()), "the error note: {lines:?}");
    // the note opened the sink the full screen draws its blocks from: the next diff is a block at once and never waits
    let next = app.on_event(&long_edit());
    assert!(app.diff.is_none() && next.iter().any(|l| l.slot.is_some()), "{next:?}");
    // a prompt submitted with a diff up commits it too
    let mut app = self::app();
    app.full = true;
    app.set_width(60);
    app.on_event(&long_edit());
    let mut out = app.on_key(key(KeyCode::Char('x')), Instant::now());
    out.lines.clear();
    assert!(app.diff.is_some(), "typing keeps it pending");
    assert!(live(&app).iter().all(|r| !r.contains('│')), "but the input has the area");
    let submitted = app.submit("hello".into());
    assert!(app.diff.is_none());
    assert!(diff_kinds(&submitted.lines) > 0);
    let sink = app.builder.enable_sink();
    let blocks = crate::tui::blocks::resolve(&sink, submitted.lines.clone());
    let rows: Vec<String> = blocks
        .iter()
        .flat_map(|b| crate::tui::blocks::layout(b, 60))
        .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>())
        .collect();
    assert!(rows.iter().any(|t| t.trim_end() == "\u{2503}  hello"), "{rows:?}");
}

#[test]
fn a_live_diff_follows_the_terminal_width() {
    let mut app = app();
    app.set_width(60);
    app.on_event(&long_edit());
    app.on_key(key(KeyCode::Right), Instant::now());
    app.on_key(key(KeyCode::Right), Instant::now());
    app.set_width(600);
    assert_eq!(app.diff.as_ref().unwrap().offset(), 0, "the offset is re-clamped");
    assert!(!app.diff.as_ref().unwrap().clipped());
}

fn shell_op(args: &str) -> Op {
    Op::SlashCommand {
        name: "shell".into(),
        args: args.into(),
    }
}

#[test]
fn a_bang_line_sends_the_shell_command_with_the_text_after_it() {
    let mut app = app();
    let now = Instant::now();
    let out = send(&mut app, "!ls", now);
    assert_eq!(out.ops, [shell_op("ls")]);
    assert!(texts(&out.lines).iter().any(|l| l == "› !ls"), "echoed as typed: {:?}", texts(&out.lines));
    let out = send(&mut app, "!   ls -la", now);
    assert_eq!(out.ops, [shell_op("ls -la")]);
}

#[test]
fn a_lone_bang_sends_nothing_and_shows_the_hint() {
    let mut app = app();
    let now = Instant::now();
    for line in ["!", "!  "] {
        let out = send(&mut app, line, now);
        assert!(out.ops.is_empty(), "{line:?}: {:?}", out.ops);
        assert!(
            texts(&out.lines).iter().any(|l| l.contains("type a command after !")),
            "{line:?}: {:?}",
            texts(&out.lines)
        );
    }
}

#[test]
fn a_leading_space_keeps_a_bang_line_an_ordinary_prompt() {
    let mut app = app();
    let out = send(&mut app, " !ls", Instant::now());
    assert!(matches!(out.ops.as_slice(), [Op::UserPrompt { .. }]), "{:?}", out.ops);
}

#[test]
fn a_bang_line_reaches_the_shell_while_a_subagent_is_focused() {
    let mut app = app();
    let now = Instant::now();
    app.on_event(&Event::SubagentStarted {
        agent: AgentId::from("implementor-1"),
        role: Role::Implementor,
        task: None,
        session: None,
    });
    app.on_key(key(KeyCode::Down), now);
    app.on_key(key(KeyCode::Enter), now);
    assert!(app.focus.is_some());
    let out = send(&mut app, "!ls", now);
    assert_eq!(out.ops, [shell_op("ls")]);
}

#[test]
fn slash_direct_sends_the_direct_command_with_its_prompt() {
    let mut app = app();
    let out = send(&mut app, "/direct x", Instant::now());
    assert_eq!(
        out.ops,
        [Op::SlashCommand {
            name: "direct".into(),
            args: "x".into()
        }]
    );
}
