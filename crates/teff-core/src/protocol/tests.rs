use serde_json::{Value, json};

use super::*;

#[test]
fn plan_gate_old_plan_json_uses_additive_defaults() {
    let event: Event = serde_json::from_str(r#"{"type":"plan","tasks":0,"understanding":"change a.rs"}"#).unwrap();
    assert_eq!(event, Event::Plan { tasks:0, understanding:"change a.rs".into(), steps:Vec::new(), revision:0 });
}

/// One value of every `Op` variant, with its expected tag. The exhaustive match in
/// `op_index` makes a new variant fail to compile until it is added here.
fn all_ops() -> Vec<(Op, &'static str)> {
    vec![
        (Op::UserPrompt { images: Vec::new(), text: "hi".into() }, "user_prompt"),
        (Op::Interrupt, "interrupt"),
        (
            Op::Approval {
                request: "r1".into(),
                decision: ApprovalDecision::AllowAlways,
            },
            "approval",
        ),
        (
            Op::SlashCommand {
                name: "model".into(),
                args: "worker sonnet".into(),
            },
            "slash_command",
        ),
        (
            Op::SetMode {
                mode: PermissionMode::Yolo,
            },
            "set_mode",
        ),
        (
            Op::SetOutputStyle {
                style: OutputStyle::Descriptive,
            },
            "set_output_style",
        ),
        (Op::Compact, "compact"),
        (Op::Shutdown, "shutdown"),
        (
            Op::MenuAction {
                menu: "config".into(),
                row: Some("context.compact_at".into()),
                key: "e".into(),
                input: Some("0.5".into()),
            },
            "menu_action",
        ),
        (
            Op::AgentPrompt {
                agent: "worker-1".into(),
                text: "also check b.rs".into(),
            },
            "agent_prompt",
        ),
        (Op::AgentInterrupt { agent: "worker-1".into() }, "agent_interrupt"),
        (Op::HandoffNext { note: Some("check the loop".into()) }, "handoff_next"),
        (Op::SwitchOrchestrator { agent: "orchestrator-1".into() }, "switch_orchestrator"),
        (Op::KillOrchestrator { agent: "orchestrator-1".into() }, "kill_orchestrator"),
        (Op::AgentReply { id: 7, decision: Decision::Approve, text: "go ahead".into() }, "agent_reply"),
        (Op::Screens { on: true }, "screens"),
        (Op::JobKill { job: JobId(3) }, "job_kill"),
        (Op::JobOutput { job: JobId(3) }, "job_output"),
    ]
}

fn op_index(op: &Op) -> usize {
    match op {
        Op::UserPrompt { .. } => 0,
        Op::Interrupt => 1,
        Op::Approval { .. } => 2,
        Op::SlashCommand { .. } => 3,
        Op::SetMode { .. } => 4,
        Op::SetOutputStyle { .. } => 5,
        Op::Compact => 6,
        Op::Shutdown => 7,
        Op::MenuAction { .. } => 8,
        Op::AgentPrompt { .. } => 9,
        Op::AgentInterrupt { .. } => 10,
        Op::HandoffNext { .. } => 11,
        Op::SwitchOrchestrator { .. } => 12,
        Op::KillOrchestrator { .. } => 13,
        Op::AgentReply { .. } => 14,
        Op::Screens { .. } => 15,
        Op::JobKill { .. } => 16,
        Op::JobOutput { .. } => 17,
    }
}
const OP_VARIANTS: usize = 18;

fn all_events() -> Vec<(Event, &'static str)> {
    vec![
        (
            Event::SessionStarted {
                session: "s1".into(),
                project: "teff".into(),
                branch: Some("main".into()),
                mode: PermissionMode::Manual,
                output_style: OutputStyle::Efficient,
                model: Some("openrouter/vendor/model:free".into()),
                effort: Some("high".into()),
            },
            "session_started",
        ),
        (Event::TurnStarted { turn: "t1".into() }, "turn_started"),
        (Event::TurnEnded { turn: "t1".into() }, "turn_ended"),
        (
            Event::Status {
                role: Role::Worker,
                task: Some("k1".into()),
                verb: "editing".into(),
                target: "src/lib.rs".into(),
                reason: None,
            },
            "status",
        ),
        (
            Event::ToolStarted {
                call: "c1".into(),
                role: Role::Implementor,
                task: None,
                tool: "edit".into(),
                target: "src/lib.rs".into(),
            },
            "tool_started",
        ),
        (
            Event::ToolFinished {
                call: "c1".into(),
                status: ToolStatus::Cancelled,
                duration_ms: 42,
                summary: Some("ok".into()),
            },
            "tool_finished",
        ),
        (
            Event::Text {
                kind: TextKind::Reasoning,
                text: "because".into(),
                done: true,
            },
            "text",
        ),
        (
            Event::Diff {
                path: "a.rs".into(),
                old: "a\n".into(),
                new: "b\n".into(),
            },
            "diff",
        ),
        (
            Event::ApprovalRequested {
                request: "r1".into(),
                call: Some("c1".into()),
                action: "run cargo test".into(),
                reason: "shell".into(),
            },
            "approval_requested",
        ),
        (
            Event::Denied {
                action: "rm -rf /".into(),
                reason: "outside project".into(),
            },
            "denied",
        ),
        (
            Event::Plan {
                tasks: 3,
                understanding: "add a flag".into(),
                steps: vec!["add the flag".into(), "check it".into()],
                revision: 2,
            },
            "plan",
        ),
        (
            Event::Gate {
                verdict: GateVerdict::No,
                weight: 0.5,
                missing: vec!["tests".into()],
                conflicts: vec![],
            },
            "gate",
        ),
        (
            Event::SubagentQueued {
                agent: "a1".into(),
                role: Role::Reviewer,
                task: None,
                session: None,
            },
            "subagent_queued",
        ),
        (
            Event::SubagentStarted {
                agent: "a1".into(),
                role: Role::Utility,
                task: Some("k2".into()),
                session: Some("0123abcd".into()),
            },
            "subagent_started",
        ),
        (
            Event::SubagentStopped {
                agent: "a1".into(),
                ok: false,
                summary: "failed".into(),
            },
            "subagent_stopped",
        ),
        (
            Event::Commit {
                subject: "feat: x".into(),
                branch: "main".into(),
                sha: "abc1234".into(),
            },
            "commit",
        ),
        (
            Event::Usage {
                input: 1,
                output: 2,
                cache_read: 3,
                cache_write: 4,
                reasoning: 5,
                cost_usd: 0.25,
                context_used: 0.5,
                model: "m".into(),
            },
            "usage",
        ),
        (
            Event::Paused {
                reason: "rate limit".into(),
                until: Some("2026-10-17T12:00:00Z".into()),
            },
            "paused",
        ),
        (Event::Resumed, "resumed"),
        (
            Event::Error {
                message: "boom".into(),
            },
            "error",
        ),
        (Event::SessionEnded, "session_ended"),
        (
            Event::CommandList {
                commands: vec![CommandInfo {
                    name: "mode".into(),
                    summary: "show or set the mode".into(),
                    args: vec!["manual".into(), "auto".into(), "yolo".into()],
                    ..CommandInfo::default()
                }],
            },
            "command_list",
        ),
        (
            Event::CommandList {
                commands: vec![CommandInfo {
                    name: "session-new".into(),
                    summary: "Start a fresh session".into(),
                    args: Vec::new(),
                    kind: CommandKind::Child,
                    parent: Some("session".into()),
                    keywords: vec!["fresh".into(), "clear".into()],
                    canonical: Some("new".into()),
                    hidden: true,
                    arg_notes: vec!["a note".into()],
                }],
            },
            "command_list",
        ),
        (
            Event::Menu {
                menu: "config".into(),
                title: "Config".into(),
                columns: vec!["key".into(), "value".into(), "source".into()],
                rows: vec![MenuRow {
                    key: "context.compact_at".into(),
                    cells: vec!["context.compact_at".into(), "0.8".into(), "default".into()],
                    dim: true,
                    ..MenuRow::default()
                }],
                keys: vec![
                    MenuKey {
                        key: "e".into(),
                        label: "edit".into(),
                        prompt: Some(MenuPrompt {
                            label: "value".into(),
                            initial: "0.8".into(),
                            secret: false,
                            ..MenuPrompt::default()
                        }),
                    },
                    MenuKey {
                        key: "esc".into(),
                        label: "close".into(),
                        prompt: None,
                    },
                ],
                footer: Some("writes to the project file".into()),
                selected: Some("context.compact_at".into()),
                search: None,
                empty: None,
                tabs: vec![],
                tab: 0,
            },
            "menu",
        ),
        (
            Event::Menu {
                menu: "settings".into(),
                title: "Settings".into(),
                columns: vec!["setting".into(), "value".into()],
                rows: vec![MenuRow {
                    key: "general.update_check".into(),
                    cells: vec!["Update check".into(), "true".into()],
                    dim: false,
                    prompt: Some(MenuPrompt {
                        label: "Update check".into(),
                        initial: "true".into(),
                        secret: false,
                        choices: vec!["true".into(), "false".into()],
                    }),
                    ..MenuRow::default()
                }],
                keys: Vec::new(),
                footer: None,
                selected: None,
                search: Some(MenuSearch { query: "upd".into(), hint: "type to search".into() }),
                empty: Some(MenuEmpty {
                    status: "no servers".into(),
                    key: Some("a".into()),
                    action: Some("add one".into()),
                    cli: Some("teff mcp add <name> --command <cmd>".into()),
                }),
                tabs: vec![MenuTab { label: "Essentials".into(), run: "settings essentials".into() }],
                tab: 0,
            },
            "menu",
        ),
        (
            Event::MenuClosed {
                menu: "config".into(),
            },
            "menu_closed",
        ),
        (Event::PromptDraft { text: "/review ".into() }, "prompt_draft"),
        (
            Event::ModeChanged {
                mode: PermissionMode::Auto,
            },
            "mode_changed",
        ),
        (
            Event::Activity {
                phase: ActivityPhase::Reading,
                detail: Some("src/main.rs".into()),
            },
            "activity",
        ),
        (
            Event::ContextReport {
                report: sample_context_report(),
            },
            "context_report",
        ),
        (
            Event::StatsView {
                view: sample_stats_view(),
            },
            "stats_view",
        ),
        (
            Event::Agent {
                agent: "worker-1".into(),
                event: Box::new(Event::Status {
                    role: Role::Worker,
                    task: None,
                    verb: "reading".into(),
                    target: "a.rs".into(),
                    reason: None,
                }),
            },
            "agent",
        ),
        (
            Event::Orchestrators { list: vec![sample_orchestrator()], current: "orchestrator-1".into() },
            "orchestrators",
        ),
        (
            Event::OrchestratorSwitched { from: "orchestrator-1".into(), to: "orchestrator-2".into() },
            "orchestrator_switched",
        ),
        (Event::FocusAgent { agent: "worker-1".into() }, "focus_agent"),
        (Event::AgentMessage { message: sample_message() }, "agent_message"),
        (Event::StatusNote { key: "wave".into(), text: "wave W2 3/5".into() }, "status_note"),
        (Event::Job { job: sample_job() }, "job"),
        (Event::JobOutput { job: JobId(3), text: "done\n".into(), end: true }, "job_output"),
        (Event::ToolTail { call: "c1".into(), text: "error: no such file".into() }, "tool_tail"),
        (Event::ReplyDeadline { id: "3".into(), until_ms: 120_000 }, "reply_deadline"),
    ]
}

fn sample_message() -> MessageInfo {
    MessageInfo {
        id: 3,
        from: "worker-1".into(),
        to: "orchestrator".into(),
        kind: MessageKind::Deviation,
        task: Some("k1".into()),
        subject: "write outside the set".into(),
        blocking: true,
        status: MessageStatus::Answered,
        decision: Some(Decision::Deny),
        decided_by: Some(DecidedBy::Default),
        default_applied: true,
        due_ms: Some(1_000),
    }
}

fn sample_orchestrator() -> OrchestratorInfo {
    OrchestratorInfo {
        agent: "orchestrator-1".into(),
        n: 1,
        session: "s1".into(),
        state: OrchestratorState::HandingOff,
        started: "2026-10-26T10:00:00Z".into(),
        stopped: None,
        expires: Some("2026-10-26T10:30:00Z".into()),
    }
}

fn sample_stats_view() -> StatsView {
    let span = |text: &str, tone| StatsSpan { text: text.into(), tone };
    StatsView {
        menu: "stats".into(),
        title: "this session · since 14:02".into(),
        keys: vec![MenuKey { key: "s".into(), label: "scope".into(), prompt: None }],
        lines: vec![
            StatsViewLine { key: "spend".into(), section: true, label: "spend".into(), value: Vec::new() },
            StatsViewLine {
                key: "spend.total".into(),
                section: false,
                label: "total".into(),
                value: vec![span("$0.42", StatsTone::Plain), span(" · ", StatsTone::Dim), span("2.9%", StatsTone::Warn)],
            },
        ],
        footer: "s scope".into(),
        selected: Some("spend.total".into()),
        ..StatsView::default()
    }
}

fn sample_job() -> JobInfo {
    JobInfo {
        id: JobId(3),
        origin: JobOrigin::Agent(Some("worker-1".into())),
        command: "cargo test".into(),
        masked: false,
        background: true,
        state: JobState::Done { exit: 101 },
        started_ms: 1_000,
        ended_ms: Some(2_500),
    }
}

fn event_index(event: &Event) -> usize {
    match event {
        Event::SessionStarted { .. } => 0,
        Event::TurnStarted { .. } => 1,
        Event::TurnEnded { .. } => 2,
        Event::Status { .. } => 3,
        Event::ToolStarted { .. } => 4,
        Event::ToolFinished { .. } => 5,
        Event::Text { .. } => 6,
        Event::Diff { .. } => 7,
        Event::ApprovalRequested { .. } => 8,
        Event::Denied { .. } => 9,
        Event::Plan { .. } => 10,
        Event::Gate { .. } => 11,
        Event::SubagentQueued { .. } => 12,
        Event::SubagentStarted { .. } => 13,
        Event::SubagentStopped { .. } => 14,
        Event::Commit { .. } => 15,
        Event::Usage { .. } => 16,
        Event::Paused { .. } => 17,
        Event::Resumed => 18,
        Event::Error { .. } => 19,
        Event::SessionEnded => 20,
        Event::CommandList { .. } => 21,
        Event::Menu { .. } => 22,
        Event::MenuClosed { .. } => 23,
        Event::ModeChanged { .. } => 24,
        Event::Activity { .. } => 25,
        Event::ContextReport { .. } => 26,
        Event::StatsView { .. } => 27,
        Event::Agent { .. } => 28,
        Event::Orchestrators { .. } => 29,
        Event::OrchestratorSwitched { .. } => 30,
        Event::FocusAgent { .. } => 31,
        Event::AgentMessage { .. } => 32,
        Event::StatusNote { .. } => 33,
        Event::Job { .. } => 34,
        Event::JobOutput { .. } => 35,
        Event::ToolTail { .. } => 36,
        Event::ReplyDeadline { .. } => 37,
        Event::PromptDraft { .. } => 38,
    }
}
const EVENT_VARIANTS: usize = 39;

fn sample_context_report() -> ContextReport {
    ContextReport {
        model: "fixture/model".into(),
        window: 100_000,
        used: 10_000,
        rows: ContextCategory::ALL
            .into_iter()
            .enumerate()
            .map(|(i, category)| ContextRow {
                category,
                tokens: i as u64 * 100,
                note: (category == ContextCategory::Instructions)
                    .then(|| "TEFF.md, AGENTS.md".into()),
            })
            .collect(),
        cached_prefix: 4_000,
        prefix: 5_000,
        compact_at: 0.8,
    }
}

#[test]
fn context_report_round_trips_all_categories() {
    let report = sample_context_report();
    let encoded = serde_json::to_value(&report).unwrap();
    assert_eq!(encoded["rows"][6]["category"], "tool_results");
    assert_eq!(
        serde_json::from_value::<ContextReport>(encoded).unwrap(),
        report
    );
}

#[test]
fn menu_and_command_rows_from_before_the_new_fields_still_decode() {
    let menu: Event = serde_json::from_value(json!({
        "type": "menu", "menu": "m", "title": "t", "columns": [],
        "rows": [{"key": "k", "cells": [], "dim": false}],
        "keys": [{"key": "e", "label": "edit", "prompt": {"label": "l", "initial": "", "secret": false}}],
        "footer": null, "selected": null
    }))
    .unwrap();
    let Event::Menu { rows, keys, search, empty, .. } = menu else { panic!("not a menu") };
    assert!(search.is_none() && empty.is_none() && rows[0].prompt.is_none());
    assert!(keys[0].prompt.as_ref().unwrap().choices.is_empty());
    let list: Event = serde_json::from_value(json!({
        "type": "command_list", "commands": [{"name": "help", "summary": "s"}]
    }))
    .unwrap();
    assert_eq!(list, Event::CommandList { commands: vec![CommandInfo::new("help", "s")] });
    assert_eq!(CommandInfo::new("help", "s").kind, CommandKind::Command);
}

#[test]
fn every_op_variant_round_trips_with_its_tag() {
    let ops = all_ops();
    let mut seen = [false; OP_VARIANTS];
    for (op, tag) in ops {
        seen[op_index(&op)] = true;
        let value = serde_json::to_value(&op).unwrap();
        assert_eq!(value["type"], tag);
        let back: Op = serde_json::from_value(value).unwrap();
        assert_eq!(back, op);
    }
    assert!(seen.iter().all(|s| *s), "an Op variant has no sample");
}

#[test]
fn every_event_variant_round_trips_with_its_tag() {
    let events = all_events();
    let mut seen = [false; EVENT_VARIANTS];
    for (event, tag) in events {
        seen[event_index(&event)] = true;
        let value = serde_json::to_value(&event).unwrap();
        assert_eq!(value["type"], tag);
        let back: Event = serde_json::from_value(value).unwrap();
        assert_eq!(back, event);
    }
    assert!(seen.iter().all(|s| *s), "an Event variant has no sample");
}

#[test]
fn literal_wire_shapes() {
    let prompt: Value = serde_json::to_value(Op::UserPrompt { images: Vec::new(), text: "hi".into() }).unwrap();
    assert_eq!(prompt, json!({"type": "user_prompt", "text": "hi"}));

    let started = serde_json::to_value(Event::ToolStarted {
        call: "c1".into(),
        role: Role::Orchestrator,
        task: None,
        tool: "read".into(),
        target: "Cargo.toml".into(),
    })
    .unwrap();
    assert_eq!(
        started,
        json!({
            "type": "tool_started",
            "call": "c1",
            "role": "orchestrator",
            "task": null,
            "tool": "read",
            "target": "Cargo.toml",
        })
    );

    let gate = serde_json::to_value(Event::Gate {
        verdict: GateVerdict::Yes,
        weight: 0.5,
        missing: vec![],
        conflicts: vec!["a".into()],
    })
    .unwrap();
    assert_eq!(
        gate,
        json!({
            "type": "gate",
            "verdict": "yes",
            "weight": 0.5,
            "missing": [],
            "conflicts": ["a"],
        })
    );

    let approval = serde_json::to_value(Op::Approval {
        request: "r1".into(),
        decision: ApprovalDecision::AllowOnce,
    })
    .unwrap();
    assert_eq!(
        approval,
        json!({"type": "approval", "request": "r1", "decision": "allow_once"})
    );
}

#[test]
fn agent_wire_shapes() {
    let wrapped = serde_json::to_value(Event::Agent {
        agent: "worker-1".into(),
        event: Box::new(Event::Error { message: "boom".into() }),
    })
    .unwrap();
    assert_eq!(
        wrapped,
        json!({"type": "agent", "agent": "worker-1", "event": {"type": "error", "message": "boom"}})
    );
    let focus = serde_json::to_value(Event::FocusAgent { agent: "worker-1".into() }).unwrap();
    assert_eq!(focus, json!({"type": "focus_agent", "agent": "worker-1"}));
    let prompt = serde_json::to_value(Op::AgentPrompt { agent: "worker-1".into(), text: "hi".into() }).unwrap();
    assert_eq!(prompt, json!({"type": "agent_prompt", "agent": "worker-1", "text": "hi"}));
    let stop = serde_json::to_value(Op::AgentInterrupt { agent: "worker-1".into() }).unwrap();
    assert_eq!(stop, json!({"type": "agent_interrupt", "agent": "worker-1"}));
}

#[test]
fn orchestrator_wire_shapes() {
    let list = serde_json::to_value(Event::Orchestrators {
        list: vec![sample_orchestrator()],
        current: "orchestrator-1".into(),
    })
    .unwrap();
    assert_eq!(list["list"][0]["state"], "handing_off");
    assert_eq!(list["list"][0]["agent"], "orchestrator-1");
    assert_eq!(list["current"], "orchestrator-1");
    let handoff = serde_json::to_value(Op::HandoffNext { note: None }).unwrap();
    assert_eq!(handoff, json!({"type": "handoff_next", "note": null}));
    let switch = serde_json::to_value(Op::SwitchOrchestrator { agent: "orchestrator-2".into() }).unwrap();
    assert_eq!(switch, json!({"type": "switch_orchestrator", "agent": "orchestrator-2"}));
}

#[test]
fn image_prompt_round_trip_and_old_prompt() {
    let old = json!({"type": "user_prompt", "text": "hi"});
    assert_eq!(serde_json::from_value::<Op>(old).unwrap(), Op::UserPrompt { text: "hi".into(), images: vec![] });
    let op = Op::UserPrompt {
        text: "describe".into(),
        images: vec![super::ImageInput { mime: "image/png".into(), data: "AQID".into(), width: 4, height: 4, name: Some("clipboard".into()) }],
    };
    let value = serde_json::to_value(&op).unwrap();
    assert_eq!(value["images"][0]["data"], "AQID");
    assert_eq!(serde_json::from_value::<Op>(value).unwrap(), op);
}

#[test]
fn menu_wire_shapes() {
    let action = serde_json::to_value(Op::MenuAction {
        menu: "resume".into(),
        row: None,
        key: "enter".into(),
        input: None,
    })
    .unwrap();
    assert_eq!(
        action,
        json!({"type": "menu_action", "menu": "resume", "row": null, "key": "enter", "input": null})
    );
    let closed = serde_json::to_value(Event::MenuClosed { menu: "resume".into() }).unwrap();
    assert_eq!(closed, json!({"type": "menu_closed", "menu": "resume"}));
    let prompt = serde_json::to_value(MenuPrompt {
        label: "key".into(),
        initial: String::new(),
        secret: true,
        ..MenuPrompt::default()
    })
    .unwrap();
    assert_eq!(prompt, json!({"label": "key", "initial": "", "secret": true, "choices": []}));
}

#[test]
fn stats_view_wire_shape_has_snake_case_tones() {
    let value = serde_json::to_value(Event::StatsView { view: sample_stats_view() }).unwrap();
    assert_eq!(value["type"], "stats_view");
    assert_eq!(value["view"]["menu"], "stats");
    assert_eq!(value["view"]["lines"][0], json!({"key": "spend", "section": true, "label": "spend", "value": []}));
    assert_eq!(value["view"]["lines"][1]["value"][2], json!({"text": "2.9%", "tone": "warn"}));
    assert_eq!(value["view"]["selected"], "spend.total");
    let back: Event = serde_json::from_value(value).unwrap();
    assert_eq!(back, Event::StatsView { view: sample_stats_view() });
}

#[test]
fn command_info_args_round_trip_and_default_to_none() {
    let info = CommandInfo {
        name: "model".into(),
        summary: "pick a model".into(),
        args: vec!["worker".into(), "default".into()],
        ..CommandInfo::default()
    };
    let value = serde_json::to_value(&info).unwrap();
    assert_eq!(
        value,
        json!({
            "name": "model", "summary": "pick a model", "args": ["worker", "default"],
            "kind": "command", "parent": null, "keywords": [], "canonical": null, "hidden": false
        })
    );
    assert_eq!(serde_json::from_value::<CommandInfo>(value).unwrap(), info);
    // a front end or recording from before `args` existed still reads
    let old: CommandInfo =
        serde_json::from_value(json!({"name": "help", "summary": "list"})).unwrap();
    assert!(old.args.is_empty());
}

#[test]
fn session_started_model_and_effort_default_to_none() {
    let old = json!({"type": "session_started", "session": "s1", "project": "p", "branch": null,
                     "mode": "manual", "output_style": "efficient"});
    let Event::SessionStarted { model, effort, .. } = serde_json::from_value(old).unwrap() else {
        panic!("not SessionStarted");
    };
    assert_eq!((model, effort), (None, None));
    let full = Event::SessionStarted {
        session: "s1".into(),
        project: "p".into(),
        branch: None,
        mode: PermissionMode::Auto,
        output_style: OutputStyle::Descriptive,
        model: Some("p/m".into()),
        effort: Some("low".into()),
    };
    let wire = serde_json::to_value(&full).unwrap();
    assert_eq!(wire["model"], json!("p/m"));
    assert_eq!(wire["effort"], json!("low"));
    assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), full);
}

#[test]
fn subagent_events_carry_an_optional_session_that_is_skipped_when_none() {
    let old = json!({"type": "subagent_started", "agent": "a1", "role": "worker", "task": null});
    let Event::SubagentStarted { session, .. } = serde_json::from_value(old).unwrap() else {
        panic!("not SubagentStarted");
    };
    assert_eq!(session, None);
    let bare = Event::SubagentQueued { agent: "a1".into(), role: Role::Worker, task: None, session: None };
    assert!(serde_json::to_value(&bare).unwrap().get("session").is_none());
    let full = Event::SubagentQueued { agent: "a1".into(), role: Role::Worker, task: None, session: Some("s9".into()) };
    let wire = serde_json::to_value(&full).unwrap();
    assert_eq!(wire["session"], json!("s9"));
    assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), full);
}

#[test]
fn activity_phases_round_trip_in_snake_case() {
    let phases = [
        (ActivityPhase::Thinking, "thinking"),
        (ActivityPhase::Writing, "writing"),
        (ActivityPhase::Working, "working"),
        (ActivityPhase::Reading, "reading"),
        (ActivityPhase::Editing, "editing"),
        (ActivityPhase::Orchestrating, "orchestrating"),
        (ActivityPhase::Compacting, "compacting"),
        (ActivityPhase::HandingOff, "handing_off"),
        (ActivityPhase::Waiting, "waiting"),
        (ActivityPhase::Retrying, "retrying"),
        (ActivityPhase::Paused, "paused"),
        (ActivityPhase::Idle, "idle"),
    ];
    for (phase, name) in phases {
        let ev = Event::Activity {
            phase,
            detail: None,
        };
        let wire = serde_json::to_value(&ev).unwrap();
        assert_eq!(wire, json!({"type": "activity", "phase": name, "detail": null}));
        assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), ev);
    }
    // `detail` may be left out on the wire
    let bare: Event = serde_json::from_value(json!({"type": "activity", "phase": "idle"})).unwrap();
    assert_eq!(
        bare,
        Event::Activity {
            phase: ActivityPhase::Idle,
            detail: None
        }
    );
}

#[test]
fn section_text_kind_round_trips() {
    let ev = Event::Text {
        kind: TextKind::Section,
        text: "this session".into(),
        done: true,
    };
    let wire = serde_json::to_value(&ev).unwrap();
    assert_eq!(
        wire,
        json!({"type": "text", "kind": "section", "text": "this session", "done": true})
    );
    assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), ev);
}

#[test]
fn ids_are_transparent_strings() {
    assert_eq!(
        serde_json::to_value(SessionId::from("s")).unwrap(),
        json!("s")
    );
    assert_eq!(serde_json::to_value(TurnId::from("t")).unwrap(), json!("t"));
    assert_eq!(serde_json::to_value(CallId::from("c")).unwrap(), json!("c"));
    assert_eq!(serde_json::to_value(TaskId::from("k")).unwrap(), json!("k"));
    assert_eq!(
        serde_json::to_value(AgentId::from("a")).unwrap(),
        json!("a")
    );
    assert_eq!(
        serde_json::to_value(RequestId::from("r")).unwrap(),
        json!("r")
    );
}

#[tokio::test]
async fn channel_carries_ops_and_events() {
    let (mut front, mut engine) = channel(4);

    front.ops.send(Op::Interrupt).await.unwrap();
    assert_eq!(engine.ops.recv().await, Some(Op::Interrupt));

    engine.events.send(Event::Resumed).await.unwrap();
    assert_eq!(front.events.recv().await, Some(Event::Resumed));
}

fn slider() -> Control {
    let stop = |value: &str, label: &str| ControlStop { value: value.into(), label: label.into() };
    Control {
        kind: ControlKind::Slider,
        stops: vec![stop("0.45", "45%"), stop("0.65", "65%"), stop("0.85", "85%")],
        current: Some(1),
        recommended: Some(1),
        typed: true,
        key: "enter".into(),
    }
}

#[test]
fn control_rows_and_tabs_round_trip() {
    let row = MenuRow {
        key: "context.compact_at".into(),
        cells: vec!["Compact at".into(), "65%".into()],
        group: Some("Context".into()),
        hint: Some("65%".into()),
        mark: RowMark::On,
        control: Some(slider()),
        changed: true,
        help: Some("When the context is this full, it is compacted.".into()),
        ..MenuRow::default()
    };
    let menu = Event::Menu {
        menu: "settings".into(),
        title: "Settings".into(),
        columns: vec![],
        rows: vec![row],
        keys: vec![],
        footer: None,
        selected: None,
        search: None,
        empty: None,
        tabs: vec![
            MenuTab { label: "Essentials".into(), run: "settings essentials".into() },
            MenuTab { label: "Changed".into(), run: "settings changed".into() },
        ],
        tab: 1,
    };
    let wire = serde_json::to_value(&menu).unwrap();
    assert_eq!(wire["rows"][0]["control"]["kind"], "slider");
    assert_eq!(wire["rows"][0]["mark"], "on");
    assert_eq!(wire["tabs"][1]["run"], "settings changed");
    assert_eq!(wire["tab"], 1);
    assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), menu);
    let toggle = Control { kind: ControlKind::Toggle, ..slider() };
    assert_eq!(serde_json::to_value(&toggle).unwrap()["kind"], "toggle");
}

#[test]
fn a_plain_row_leaves_the_new_fields_off_the_wire() {
    let wire = serde_json::to_value(MenuRow { key: "k".into(), ..MenuRow::default() }).unwrap();
    assert_eq!(wire, json!({"key": "k", "cells": [], "dim": false, "prompt": null}));
    let back: MenuRow = serde_json::from_value(wire).unwrap();
    assert_eq!(back, MenuRow { key: "k".into(), ..MenuRow::default() });
    assert_eq!(RowMark::default(), RowMark::None);
}

#[test]
fn a_v030_menu_without_the_new_fields_still_parses() {
    let menu: Event = serde_json::from_value(json!({
        "type": "menu", "menu": "m", "title": "t", "columns": ["a"],
        "rows": [{"key": "k", "cells": ["x"], "dim": false}],
        "keys": [], "footer": null, "selected": null, "search": null, "empty": null
    }))
    .unwrap();
    let Event::Menu { rows, tabs, tab, .. } = menu else { panic!("not a menu") };
    assert!(tabs.is_empty() && tab == 0);
    let row = &rows[0];
    assert!(row.group.is_none() && row.hint.is_none() && row.control.is_none() && row.help.is_none());
    assert!(!row.changed && row.mark == RowMark::None);
    let stats: Event = serde_json::from_value(json!({
        "type": "stats_view",
        "view": {"menu": "stats", "title": "t", "keys": [], "lines": [], "footer": "", "selected": null}
    }))
    .unwrap();
    let Event::StatsView { view } = stats else { panic!("not a stats view") };
    assert!(view.tabs.is_empty() && view.tab == 0 && view.period.is_none());
}

#[test]
fn stats_view_carries_tabs_and_a_period() {
    let view = StatsView {
        menu: "stats".into(),
        tabs: vec![MenuTab { label: "Session".into(), run: "stats".into() }],
        period: Some(slider()),
        ..StatsView::default()
    };
    let wire = serde_json::to_value(Event::StatsView { view: view.clone() }).unwrap();
    assert_eq!(wire["view"]["period"]["stops"][1]["label"], "65%");
    assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), Event::StatsView { view });
}

#[test]
fn command_info_arg_notes_default_to_empty_and_stay_off_the_wire() {
    let bare = CommandInfo::new("model", "pick a model");
    assert!(serde_json::to_value(&bare).unwrap().get("arg_notes").is_none());
    let noted = CommandInfo { args: vec!["main".into()], arg_notes: vec!["the lead model".into()], ..bare };
    let wire = serde_json::to_value(&noted).unwrap();
    assert_eq!(wire["arg_notes"], json!(["the lead model"]));
    assert_eq!(serde_json::from_value::<CommandInfo>(wire).unwrap(), noted);
}

#[test]
fn job_events_and_ops_have_their_wire_shapes() {
    let wire = serde_json::to_value(Event::Job { job: sample_job() }).unwrap();
    assert_eq!(wire["type"], "job");
    assert_eq!(wire["job"]["id"], 3);
    assert_eq!(wire["job"]["origin"], json!({"agent": "worker-1"}));
    assert_eq!(wire["job"]["state"], json!({"done": {"exit": 101}}));
    assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), Event::Job { job: sample_job() });
    let lead = JobInfo { origin: JobOrigin::Agent(None), state: JobState::TimedOut, ..sample_job() };
    let wire = serde_json::to_value(&lead).unwrap();
    assert_eq!(wire["origin"], json!({"agent": null}));
    assert_eq!(wire["state"], "timed_out");
    assert_eq!(serde_json::from_value::<JobInfo>(wire).unwrap(), lead);
    let user = JobInfo { origin: JobOrigin::User, state: JobState::Failed { reason: "no shell".into() }, ..sample_job() };
    assert_eq!(serde_json::from_value::<JobInfo>(serde_json::to_value(&user).unwrap()).unwrap(), user);
    for state in [JobState::Running, JobState::Killed] {
        let wire = serde_json::to_value(&state).unwrap();
        assert_eq!(serde_json::from_value::<JobState>(wire).unwrap(), state);
    }
    assert_eq!(serde_json::to_value(Op::JobKill { job: JobId(3) }).unwrap(), json!({"type": "job_kill", "job": 3}));
    assert_eq!(serde_json::to_value(Op::Screens { on: true }).unwrap(), json!({"type": "screens", "on": true}));
    let output = serde_json::to_value(Event::JobOutput { job: JobId(3), text: "x".into(), end: false }).unwrap();
    assert_eq!(output, json!({"type": "job_output", "job": 3, "text": "x", "end": false}));
}
