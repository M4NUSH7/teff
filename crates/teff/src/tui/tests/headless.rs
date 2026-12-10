//! `teff run`'s printer, and the trust prompt, against scripted events.

use std::io::Cursor;

use teff_core::protocol::{
    Engine, Event, GateVerdict, Op, OutputStyle, PermissionMode, Role, TextKind, ToolStatus,
    channel,
};

use super::*;
use crate::headless::{color_wanted, run_with};
use crate::tui::prompt::trust_prompt_with;

/// Plays `events` after the prompt arrives; answers `Shutdown` with `SessionEnded`. Returns
/// the ops it saw.
async fn engine(mut engine: Engine, events: Vec<Event>, end_on_shutdown: bool) -> Vec<Op> {
    let mut seen = Vec::new();
    let first = engine.ops.recv().await.expect("a prompt");
    seen.push(first);
    for ev in events {
        engine.events.send(ev).await.unwrap();
    }
    if !end_on_shutdown {
        return seen;
    }
    while let Some(op) = engine.ops.recv().await {
        let stop = op == Op::Shutdown;
        seen.push(op);
        if stop {
            engine.events.send(Event::SessionEnded).await.unwrap();
            break;
        }
    }
    seen
}

async fn run(events: Vec<Event>, end: bool, color: bool) -> (String, i32, Vec<Op>) {
    let (front, eng) = channel(64);
    let mut out = Vec::new();
    let play = engine(eng, events, end);
    let (code, ops) = tokio::join!(
        run_with(
            front,
            "do it".into(),
            &mut out,
            OutputStyle::Efficient,
            color
        ),
        play
    );
    (String::from_utf8(out).unwrap(), code, ops)
}

fn good_turn() -> Vec<Event> {
    let mut events = vec![
        started("shop-api", Some("main"), PermissionMode::Manual),
        turn_started(),
        plan(2, "u"),
        gate(GateVerdict::Yes, 0.91),
        tool("c1", Role::Worker, Some("T1"), "edit", "src/a.rs"),
        finished("c1", ToolStatus::Ok, None),
        text(TextKind::Finding, "Done: **2** files changed.", false),
        text(TextKind::Finding, "", true),
        usage(900, 100, 0.0213, 0.2, "anthropic/sonnet-5-5"),
        usage(100, 400, 0.0087, 0.3, "anthropic/sonnet-5-5"),
    ];
    events.push(turn_ended());
    events
}

#[tokio::test(flavor = "current_thread")]
async fn repeated_failure_status_prints_exact_line_and_exits_one() {
    let events = vec![
        started("shop-api", Some("main"), PermissionMode::Auto),
        turn_started(),
        Event::Status { role: Role::Orchestrator, task: None, verb: "stopped:".into(),
            target: "plan failed 8 times in a row".into(), reason: None },
        turn_ended(),
    ];
    let (out, code, ops) = run(events, true, false).await;
    assert_eq!(code, 1);
    assert_eq!(out.lines().filter(|line| *line == "stopped: plan failed 8 times in a row").count(), 1);
    assert_eq!(ops.last(), Some(&Op::Shutdown));
}

#[tokio::test(flavor = "current_thread")]
async fn prints_the_transcript_and_the_usage_line_and_exits_zero() {
    let (out, code, ops) = run(good_turn(), true, false).await;
    assert_eq!(code, 0);
    assert_eq!(
        out,
        "plan  2 tasks  gate yes 0.91\n\
         \u{25cf} T1 worker  Edit(src/a.rs)\n\
         Done: 2 files changed.\n\
         tokens in 1000 out 20  cache 33%  $0.03\n"
    );
    assert_eq!(
        ops,
        [
            Op::UserPrompt {
                images: Vec::new(),
                text: "do it".into()
            },
            Op::Shutdown
        ]
    );
    assert!(!out.contains('\x1b'));
}

#[tokio::test(flavor = "current_thread")]
async fn context_report_prints_the_grid_lines_without_ansi_colours() {
    let report = super::context_grid::report();
    let expected = crate::tui::context_grid::lines(&report, 80)
        .iter()
        .map(|line| line.text())
        .collect::<Vec<_>>()
        .join("\n");
    let (out, code, _) = run(
        vec![Event::ContextReport { report }, turn_ended()],
        true,
        true,
    )
    .await;
    assert_eq!(code, 0);
    assert!(
        !out.contains('\x1b'),
        "a context report is plain in the headless printer"
    );
    assert!(out.starts_with(&expected), "{out}");
}

#[tokio::test(flavor = "current_thread")]
async fn an_error_event_makes_the_exit_code_one() {
    let mut events = vec![
        started("p", None, PermissionMode::Manual),
        turn_started(),
        Event::Error {
            message: "no model is configured".into(),
        },
    ];
    events.push(turn_ended());
    let (out, code, _) = run(events, true, false).await;
    assert_eq!(code, 1);
    assert!(out.starts_with("error  no model is configured\n"), "{out}");
    assert!(out.ends_with("tokens in 0 out 0  cache 0%  $0.00\n"));
}

#[tokio::test(flavor = "current_thread")]
async fn a_failed_task_line_makes_the_exit_code_one() {
    let events = vec![
        started("p", None, PermissionMode::Manual),
        turn_started(),
        text(TextKind::Error, "task T1 failed review twice", true),
        turn_ended(),
    ];
    let (out, code, ops) = run(events, true, false).await;
    assert_eq!(code, 1);
    assert_eq!(
        out,
        "error  task T1 failed review twice\ntokens in 0 out 0  cache 0%  $0.00\n"
    );
    assert_eq!(ops.last(), Some(&Op::Shutdown));
}

#[tokio::test(flavor = "current_thread")]
async fn a_gate_question_makes_the_exit_code_one() {
    let events = vec![
        started("p", None, PermissionMode::Manual),
        turn_started(),
        text(TextKind::Question, "the gate did not pass the plan", true),
        turn_ended(),
    ];
    let (out, code, ops) = run(events, true, false).await;
    assert_eq!(code, 1);
    assert!(out.contains("the gate did not pass the plan"), "{out}");
    assert_eq!(ops.last(), Some(&Op::Shutdown));
}

#[tokio::test(flavor = "current_thread")]
async fn shutdown_is_sent_once_after_the_first_turn_ends() {
    let mut events = good_turn();
    events.push(turn_started());
    events.push(turn_ended());
    let (_, code, ops) = run(events, true, false).await;
    assert_eq!(code, 0);
    assert_eq!(ops.iter().filter(|o| **o == Op::Shutdown).count(), 1);
}

#[tokio::test(flavor = "current_thread")]
async fn an_engine_that_vanishes_before_the_turn_ends_is_a_failure() {
    let events = vec![started("p", None, PermissionMode::Manual), turn_started()];
    let (out, code, _) = run(events, false, false).await;
    assert_eq!(code, 1);
    assert!(out.ends_with("tokens in 0 out 0  cache 0%  $0.00\n"));
}

#[tokio::test(flavor = "current_thread")]
async fn colour_is_added_only_when_asked() {
    let (plain, _, _) = run(good_turn(), true, false).await;
    let (coloured, _, _) = run(good_turn(), true, true).await;
    assert!(!plain.contains('\x1b'));
    assert!(
        coloured.contains("\x1b[38;2;31;213;240msrc/a.rs\x1b[0m"),
        "{coloured:?}"
    );
    let stripped: String = {
        let mut s = String::new();
        let mut chars = coloured.chars();
        while let Some(c) = chars.next() {
            if c == '\x1b' {
                for c in chars.by_ref() {
                    if c == 'm' {
                        break;
                    }
                }
            } else {
                s.push(c);
            }
        }
        s
    };
    assert_eq!(stripped, plain);
}

#[test]
fn colour_needs_a_terminal_and_no_no_color() {
    use std::ffi::OsString;
    assert!(color_wanted(true, None));
    assert!(color_wanted(true, Some(OsString::new())));
    assert!(!color_wanted(true, Some(OsString::from("1"))));
    assert!(!color_wanted(false, None));
}

fn trust(input: &str) -> (bool, String) {
    let summary = vec![
        "hook: post_tool -> fmt.sh".to_owned(),
        "mcp server: docs".to_owned(),
    ];
    let mut out = Vec::new();
    let answer = trust_prompt_with(&mut out, &mut Cursor::new(input.as_bytes()), &summary).unwrap();
    (answer, String::from_utf8(out).unwrap())
}

#[test]
fn the_trust_prompt_lists_the_additions_and_defaults_to_no() {
    let (answer, shown) = trust("\n");
    assert!(!answer);
    assert_eq!(
        shown,
        "this project's .teff/ adds:\n  hook: post_tool -> fmt.sh\n  mcp server: docs\ntrust it? [y/N] "
    );
}

#[test]
fn only_y_trusts_the_project() {
    assert!(trust("y\n").0);
    assert!(trust("Y\n").0);
    for no in ["n\n", "N\n", "yes\n", "\n", "", "maybe\n", " no\n"] {
        assert!(!trust(no).0, "{no:?}");
    }
}

// ---- --yolo run ----

/// An engine that speaks first (the mode switch happens at session start), then records the ops.
async fn early_engine(mut engine: Engine, events: Vec<Event>) -> Vec<Op> {
    for ev in events {
        engine.events.send(ev).await.unwrap();
    }
    let mut seen = Vec::new();
    while let Some(op) = engine.ops.recv().await {
        let stop = op == Op::Shutdown;
        let ask = matches!(op, Op::UserPrompt { .. });
        seen.push(op);
        if ask {
            for ev in [turn_started(), turn_ended()] {
                engine.events.send(ev).await.unwrap();
            }
        }
        if stop {
            engine.events.send(Event::SessionEnded).await.unwrap();
            break;
        }
    }
    seen
}

async fn run_requiring_yolo(events: Vec<Event>) -> (String, i32, Vec<Op>) {
    let (front, eng) = channel(64);
    let mut out = Vec::new();
    let play = early_engine(eng, events);
    let (code, ops) = tokio::join!(
        crate::headless::run_requiring(
            front,
            "do it".into(),
            &mut out,
            OutputStyle::Efficient,
            false,
            Some(PermissionMode::Yolo)
        ),
        play
    );
    (String::from_utf8(out).unwrap(), code, ops)
}

#[tokio::test(flavor = "current_thread")]
async fn a_refused_yolo_stops_before_the_prompt_is_sent() {
    let refusal = "cannot switch to yolo mode: no one to approve (headless); confirm it once in a session with /mode yolo";
    let (out, code, ops) = run_requiring_yolo(vec![
        started("p", None, PermissionMode::Manual),
        Event::Error { message: refusal.into() },
    ])
    .await;
    assert_eq!(code, 1);
    assert_eq!(out, format!("error  {refusal}\n"), "no usage line either");
    assert_eq!(ops, [Op::Shutdown], "the prompt was never sent");
}

#[tokio::test(flavor = "current_thread")]
async fn a_confirmed_yolo_runs_the_prompt() {
    let (out, code, ops) = run_requiring_yolo(vec![
        started("p", None, PermissionMode::Manual),
        Event::ModeChanged { mode: PermissionMode::Yolo },
    ])
    .await;
    assert_eq!(code, 0, "{out}");
    assert_eq!(ops, [Op::UserPrompt { images: Vec::new(), text: "do it".into() }, Op::Shutdown]);
    // a session that already starts in yolo needs no switch
    let (_, code, ops) = run_requiring_yolo(vec![started("p", None, PermissionMode::Yolo)]).await;
    assert_eq!(code, 0);
    assert_eq!(ops[0], Op::UserPrompt { images: Vec::new(), text: "do it".into() });
}

#[tokio::test(flavor = "current_thread")]
async fn a_windows_path_in_a_finding_prints_byte_for_byte() {
    let path = r"E:\Builds\teff-e2e\.teff\workflow.json";
    let events = vec![
        started("p", None, PermissionMode::Manual),
        turn_started(),
        text(TextKind::Finding, &format!("saved {path}"), true),
        turn_ended(),
    ];
    let (out, code, _) = run(events, true, false).await;
    assert_eq!(code, 0);
    assert!(out.starts_with(&format!("saved {path}\n")), "{out}");
}
