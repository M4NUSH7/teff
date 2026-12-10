//! `transcript::Builder`: one test per row of the rendering table, plus the helpers.

use teff_core::protocol::{
    AgentId, Event, GateVerdict, OutputStyle, Role, TaskId, TextKind, ToolStatus,
};

use super::*;
use crate::transcript::{
    Builder, LineKind, Style, paths, prefix, styled, tool_action, tool_name, verb,
};

fn efficient() -> Builder {
    Builder::new(OutputStyle::Efficient)
}

#[test]
fn transcript_plan_gate_forms_and_tool_line_visibility() {
    for style in [OutputStyle::Efficient, OutputStyle::Descriptive] {
        for (steps,revision,expected) in [
            (vec![],0,vec!["plan  change a.rs"]),
            (vec!["inspect".to_string(),"change".to_string()],0,vec!["plan  change a.rs","  1. inspect","  2. change"]),
            (vec![],1,vec!["plan  revised  change a.rs"]),
        ] {
            let mut b = Builder::new(style);
            let mut lines = b.push(&tool("p",Role::Orchestrator,None,"plan","change a.rs"));
            lines.extend(b.push(&Event::Plan { tasks:0, understanding:"change a.rs".into(), steps, revision }));
            lines.extend(b.push(&finished("p",ToolStatus::Ok,None)));
            assert_eq!(texts(&lines),expected);
            assert!(lines.iter().all(|l|l.kind==LineKind::Plan));
            assert!(b.running().is_empty());
            assert!(b.flush().is_empty());
        }
        let mut b = Builder::new(style);
        b.push(&tool("p",Role::Orchestrator,None,"plan","invalid"));
        let lines = b.push(&finished("p",ToolStatus::Failed,Some("bad summary")));
        assert!(texts(&lines)[0].contains("Plan(invalid) bad summary"));
        let mut b = Builder::new(style);
        b.push(&plan(3,"task work"));
        let lines = b.flush();
        assert_eq!(texts(&lines)[0],"plan  3 tasks");
    }
}

fn push_all(b: &mut Builder, events: &[Event]) -> Vec<String> {
    events.iter().flat_map(|e| texts(&b.push(e))).collect()
}

#[test]
fn a_tool_line_waits_for_the_end_and_shows_the_state_dot() {
    let mut b = efficient();
    let started = tool(
        "c1",
        Role::Worker,
        Some("T1"),
        "edit",
        "src/auth/refresh.ts",
    );
    assert!(b.push(&started).is_empty(), "nothing until the call ends");
    assert_eq!(b.running().len(), 1);
    let lines = b.push(&finished("c1", ToolStatus::Ok, None));
    assert_eq!(
        texts(&lines),
        ["\u{25cf} T1 worker  Edit(src/auth/refresh.ts)"]
    );
    assert_eq!(lines[0].kind, LineKind::Status);
    let style_of = |text: &str| {
        lines[0]
            .spans
            .iter()
            .find(|s| s.text == text)
            .unwrap()
            .style
    };
    assert_eq!(style_of("\u{25cf}"), Style::Ok);
    assert_eq!(style_of("T1 worker  "), Style::Dim);
    assert_eq!(style_of("Edit"), Style::Bold);
    assert_eq!(style_of("src/auth/refresh.ts"), Style::Path);
    assert_eq!(style_of("("), Style::Plain, "punctuation is not coloured");
    assert!(b.running().is_empty());
}

#[test]
fn orchestrator_tool_lines_have_no_prefix_and_results_hang_under_them() {
    let mut b = efficient();
    b.push(&tool("c1", Role::Orchestrator, None, "read", "Cargo.toml"));
    let lines = b.push(&finished("c1", ToolStatus::Ok, Some("outline · 214 lines")));
    assert_eq!(
        texts(&lines),
        [
            "\u{25cf} Read(Cargo.toml)",
            "  \u{23bf}  outline · 214 lines"
        ]
    );
    assert_eq!(lines[1].spans[0].style, Style::Dim);
}

#[test]
fn a_failed_tool_has_an_err_dot_and_says_why() {
    let mut b = efficient();
    b.push(&tool(
        "c1",
        Role::Implementor,
        Some("T2"),
        "shell",
        "cargo test",
    ));
    let lines = b.push(&finished("c1", ToolStatus::Failed, Some("exit 101")));
    assert_eq!(
        texts(&lines),
        ["\u{25cf} T2 impl    Shell(cargo test) exit 101"]
    );
    assert_eq!(lines[0].spans[0].style, Style::Err);
    assert_eq!(lines[0].spans.last().unwrap().style, Style::Err);
    b.push(&tool("c2", Role::Orchestrator, None, "write", "a.txt"));
    let lines = b.push(&finished("c2", ToolStatus::Failed, None));
    assert_eq!(texts(&lines), ["\u{25cf} Write(a.txt) failed"]);
}

#[test]
fn a_cancelled_tool_has_a_warn_dot() {
    let mut b = efficient();
    b.push(&tool("c1", Role::Worker, Some("T1"), "search", "TODO"));
    let lines = b.push(&finished("c1", ToolStatus::Cancelled, None));
    assert_eq!(
        texts(&lines),
        ["\u{25cf} T1 worker  Search(TODO) cancelled"]
    );
    assert_eq!(lines[0].spans[0].style, Style::Warn);
}

#[test]
fn a_denial_before_the_call_started_prints_once() {
    let mut b = efficient();
    assert!(b.push(&finished("c9", ToolStatus::Denied, None)).is_empty());
    b.push(&tool("c2", Role::Worker, Some("T1"), "edit", "a.rs"));
    let lines = b.push(&finished("c2", ToolStatus::Denied, None));
    assert_eq!(texts(&lines), ["\u{25cf} T1 worker  Edit(a.rs) denied"]);
    assert_eq!(lines[0].spans[0].style, Style::Warn);
}

#[test]
fn a_tool_still_running_at_the_end_is_flushed_as_interrupted() {
    let mut b = efficient();
    b.push(&tool("c1", Role::Orchestrator, None, "shell", "sleep 9"));
    assert_eq!(texts(&b.flush()), ["\u{25cf} Shell(sleep 9) interrupted"]);
    assert!(b.flush().is_empty());
}

#[test]
fn an_edit_shows_its_counts_and_then_its_diff() {
    let mut b = efficient();
    b.push(&tool(
        "c1",
        Role::Orchestrator,
        None,
        "edit",
        "src/auth/refresh.ts",
    ));
    let diff = Event::Diff {
        path: "src/auth/refresh.ts".into(),
        old: "a\nb\n".into(),
        new: "a\nc\nd\n".into(),
    };
    assert!(b.push(&diff).is_empty(), "the diff waits for its call");
    let lines = b.push(&finished("c1", ToolStatus::Ok, None));
    let all = texts(&lines);
    assert_eq!(all[0], "\u{25cf} Edit(src/auth/refresh.ts) +2 \u{2212}1");
    let style_of = |text: &str| {
        lines[0]
            .spans
            .iter()
            .find(|s| s.text == text)
            .unwrap()
            .style
    };
    assert_eq!(style_of("+2"), Style::Ok);
    assert_eq!(style_of("\u{2212}1"), Style::Err);
    assert!(
        lines[1..].iter().all(|l| l.kind == LineKind::Diff),
        "{all:?}"
    );
    // 80 columns stack: four rows, the old line above the new ones
    assert_eq!(lines.len(), 1 + 4, "{all:?}");
    assert!(
        all[2].starts_with("2 - b") && all[3].starts_with("2 + c"),
        "{all:?}"
    );
}

#[test]
fn a_diff_goes_to_the_call_that_edits_its_file() {
    let mut b = efficient();
    b.push(&tool("c1", Role::Orchestrator, None, "edit", "a.rs"));
    b.push(&tool("c2", Role::Orchestrator, None, "read", "b.rs"));
    b.push(&Event::Diff {
        path: "a.rs".into(),
        old: "x\n".into(),
        new: "y\n".into(),
    });
    assert_eq!(
        texts(&b.push(&finished("c2", ToolStatus::Ok, None))),
        ["\u{25cf} Read(b.rs)"]
    );
    let lines = b.push(&finished("c1", ToolStatus::Ok, None));
    assert_eq!(texts(&lines)[0], "\u{25cf} Edit(a.rs) +1 \u{2212}1");
    assert_eq!(lines.len(), 3, "the removed and the added row");
}

#[test]
fn status_line_with_and_without_reason() {
    let mut b = efficient();
    let lines = b.push(&status(
        Role::Worker,
        Some("T1"),
        "editing",
        "a.rs",
        Some("gate"),
    ));
    assert_eq!(texts(&lines), ["T1 worker  editing a.rs (gate)"]);
    let lines = b.push(&status(Role::Reviewer, Some("T1"), "approved", "", None));
    assert_eq!(texts(&lines), ["T1 review  approved"]);
    let lines = b.push(&status(
        Role::Reviewer,
        Some("T1"),
        "",
        "",
        Some("refresh.ts:42 failed typecheck"),
    ));
    assert_eq!(
        texts(&lines),
        ["T1 review  (refresh.ts:42 failed typecheck)"]
    );
}

#[test]
fn findings_are_buffered_until_done_then_rendered_as_markdown() {
    let mut b = efficient();
    assert!(
        b.push(&text(TextKind::Finding, "The **bug** is ", false))
            .is_empty()
    );
    assert_eq!(b.live(), Some("The **bug** is "));
    assert!(
        b.push(&text(TextKind::Finding, "in `parse`.", false))
            .is_empty()
    );
    let lines = b.push(&text(TextKind::Finding, "", true));
    assert_eq!(texts(&lines), ["The bug is in parse."]);
    assert_eq!(lines[0].kind, LineKind::Finding);
    assert_eq!(b.live(), None);
}

#[test]
fn questions_render_as_question_lines() {
    let mut b = efficient();
    let lines = b.push(&text(TextKind::Question, "Which branch?", true));
    assert_eq!(texts(&lines), ["Which branch?"]);
    assert_eq!(lines[0].kind, LineKind::Question);
}

#[test]
fn reasoning_shows_only_in_the_descriptive_style() {
    let mut b = efficient();
    assert!(
        b.push(&text(TextKind::Reasoning, "thinking it over", false))
            .is_empty()
    );
    assert_eq!(b.live(), None);
    assert!(b.push(&text(TextKind::Reasoning, "", true)).is_empty());

    let mut d = Builder::new(OutputStyle::Descriptive);
    d.push(&text(TextKind::Reasoning, "thinking", false));
    assert_eq!(d.live(), Some("thinking"));
    let lines = d.push(&text(TextKind::Reasoning, " it over", true));
    assert_eq!(texts(&lines), ["thinking it over"]);
    assert_eq!(lines[0].kind, LineKind::Reasoning);
    assert_eq!(lines[0].spans[0].style, Style::Dim);
}

#[test]
fn errors_are_error_lines_in_err() {
    let mut b = efficient();
    let lines = b.push(&Event::Error {
        message: "no model".into(),
    });
    assert_eq!(texts(&lines), ["error  no model"]);
    assert_eq!(lines[0].spans[0].style, Style::Error);
    assert_eq!(
        lines[0].spans[1].style,
        Style::Plain,
        "the message is prose"
    );
    let lines = b.push(&text(TextKind::Error, "bad", false));
    assert!(lines.is_empty());
    let lines = b.push(&text(TextKind::Error, " thing", true));
    assert_eq!(texts(&lines), ["error  bad thing"]);
    assert_eq!(lines[0].kind, LineKind::Error);
}

#[test]
fn denied_line_carries_action_and_reason() {
    let mut b = efficient();
    let lines = b.push(&Event::Denied {
        action: "git push --force".into(),
        reason: "never in yolo".into(),
    });
    assert_eq!(
        texts(&lines),
        ["\u{25cf} git push --force denied \u{b7} never in yolo"]
    );
    assert_eq!(lines[0].kind, LineKind::Denied);
    assert_eq!(lines[0].spans[0].style, Style::Warn);
    let denied = lines[0].spans.iter().find(|s| s.text == " denied").unwrap();
    assert_eq!(denied.style, Style::Warn);
    assert_eq!(lines[0].spans.last().unwrap().style, Style::Dim);
}

#[test]
fn a_gate_after_a_plan_joins_the_plan_line() {
    let mut b = efficient();
    assert!(b.push(&plan(4, "u")).is_empty());
    let lines = b.push(&gate(GateVerdict::Yes, 0.88));
    assert_eq!(texts(&lines), ["plan  4 tasks  gate yes 0.88"]);
    assert_eq!(lines[0].kind, LineKind::Plan);
    b.push(&plan(2, "u"));
    let lines = b.push(&gate(GateVerdict::No, 0.5));
    assert_eq!(texts(&lines), ["plan  2 tasks  gate no 0.50"]);
}

#[test]
fn a_plan_without_a_gate_prints_when_the_next_line_arrives() {
    let mut b = efficient();
    b.push(&plan(3, "u"));
    // events that print nothing do not release it
    assert!(b.push(&usage(1, 0, 0.0, 0.1, "m")).is_empty());
    let lines = b.push(&status(Role::Worker, Some("T1"), "reading", "a.rs", None));
    assert_eq!(texts(&lines), ["plan  3 tasks", "T1 worker  reading a.rs"]);
    b.push(&plan(1, "u"));
    assert_eq!(texts(&b.flush()), ["plan  1 tasks"]);
    assert!(b.flush().is_empty());
}

#[test]
fn descriptive_plan_adds_understanding_missing_and_conflicts() {
    let mut b = Builder::new(OutputStyle::Descriptive);
    b.push(&plan(2, "add refresh tokens"));
    let lines = b.push(&Event::Gate {
        verdict: GateVerdict::No,
        weight: 0.6,
        missing: vec!["token expiry".into()],
        conflicts: vec!["session.ts owned by T2".into()],
    });
    assert_eq!(
        texts(&lines),
        [
            "plan  2 tasks  gate no 0.60",
            "  add refresh tokens",
            "  missing token expiry",
            "  conflict session.ts owned by T2",
        ]
    );
}

#[test]
fn commit_line_pads_to_the_prefix_column() {
    let mut b = efficient();
    let lines = b.push(&Event::Commit {
        subject: "feat: x".into(),
        branch: "main".into(),
        sha: "abc1234".into(),
    });
    assert_eq!(texts(&lines), ["commit     feat: x"]);
    assert_eq!(lines[0].kind, LineKind::Commit);
}

#[test]
fn subagent_lines_use_the_prefix_of_their_task() {
    let mut b = efficient();
    let id = AgentId::from("a1");
    let queued = Event::SubagentQueued {
        agent: id.clone(),
        role: Role::Worker,
        task: Some(TaskId::from("T1")),
        session: None,
    };
    let started = Event::SubagentStarted {
        agent: id.clone(),
        role: Role::Worker,
        task: Some(TaskId::from("T1")),
        session: None,
    };
    let stopped = Event::SubagentStopped {
        agent: id.clone(),
        ok: true,
        summary: "fine".into(),
    };
    assert_eq!(texts(&b.push(&queued)), ["T1 worker  queued"]);
    assert_eq!(texts(&b.push(&started)), ["T1 worker  started"]);
    assert_eq!(texts(&b.push(&stopped)), ["T1 worker  done"]);

    b.push(&started);
    let failed = Event::SubagentStopped {
        agent: id,
        ok: false,
        summary: "typecheck".into(),
    };
    let lines = b.push(&failed);
    assert_eq!(texts(&lines), ["T1 worker  failed (typecheck)"]);
    assert_eq!(lines[0].kind, LineKind::Subagent);
}

#[test]
fn paused_and_resumed_lines() {
    let mut b = efficient();
    let lines = b.push(&Event::Paused {
        reason: "every model is rate limited".into(),
        until: Some("2026-10-22T17:30:12Z".into()),
    });
    assert_eq!(
        texts(&lines),
        ["paused  until 17:30 UTC (every model is rate limited)"]
    );
    let lines = b.push(&Event::Paused {
        reason: "limit".into(),
        until: Some("2026-10-22T17:30:12+02:00".into()),
    });
    assert_eq!(texts(&lines), ["paused  until 17:30 (limit)"]);
    let lines = b.push(&Event::Paused {
        reason: "limit".into(),
        until: None,
    });
    assert_eq!(texts(&lines), ["paused  (limit)"]);
    assert_eq!(texts(&b.push(&Event::Resumed)), ["resumed"]);
}

#[test]
fn a_diff_without_a_call_prints_its_header_then_its_rows() {
    let mut b = efficient();
    let lines = b.push(&Event::Diff {
        path: "src/auth/refresh.ts".into(),
        old: "a".into(),
        new: "b".into(),
    });
    assert_eq!(texts(&lines)[0], "  src/auth/refresh.ts +1 \u{2212}1");
    assert_eq!(lines[0].spans[1].style, Style::Path);
    assert!(lines.iter().all(|l| l.kind == LineKind::Diff));
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(
        texts(&lines)[1..],
        ["1 - a", "1 + b"],
        "stacked rows, as wide as their text"
    );
    assert!(b.take_diff().is_none());
    // the removed and added halves carry their line styles
    let styles: Vec<Style> = lines[1..]
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.style))
        .collect();
    assert!(
        styles
            .iter()
            .any(|s| matches!(s, Style::Removed(_) | Style::RemovedSpan(_))),
        "{styles:?}"
    );
    assert!(
        styles
            .iter()
            .any(|s| matches!(s, Style::Added(_) | Style::AddedSpan(_))),
        "{styles:?}"
    );
    assert!(styles.contains(&Style::GutterRemoved) && styles.contains(&Style::GutterAdded));
}

#[test]
fn diff_lines_keep_their_syntax_colour_on_the_line_background() {
    let mut b = efficient();
    let lines = b.push(&Event::Diff {
        path: "src/a.rs".into(),
        old: "fn f() -> u8 { 1 }\n".into(),
        new: "fn f() -> u8 { 2 }\n".into(),
    });
    let styles: Vec<Style> = lines[1..]
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.style))
        .collect();
    use crate::transcript::Tok;
    assert!(
        styles.contains(&Style::Removed(Some(Tok::Keyword))),
        "{styles:?}"
    );
    assert!(
        styles.contains(&Style::Added(Some(Tok::Keyword))),
        "{styles:?}"
    );
    assert!(
        styles.contains(&Style::AddedSpan(Some(Tok::Number))),
        "the changed number keeps its colour on the brighter background: {styles:?}"
    );
}

#[test]
fn a_clipped_diff_is_handed_over_with_only_its_header_printed() {
    let mut b = efficient();
    b.set_width(40);
    let long = "x".repeat(120);
    let lines = b.push(&Event::Diff {
        path: "a.rs".into(),
        old: format!(
            "{long}
"
        ),
        new: format!(
            "{long}y
"
        ),
    });
    assert_eq!(texts(&lines), ["  a.rs +1 \u{2212}1"]);
    let view = b.take_diff().expect("clipped");
    assert!(view.clipped());
    assert!(b.take_diff().is_none(), "taken once");
}

#[test]
fn bar_and_control_events_print_nothing() {
    let mut b = efficient();
    let events = [
        started("p", None, teff_core::protocol::PermissionMode::Manual),
        turn_started(),
        usage(1, 2, 0.1, 0.2, "m"),
        Event::ApprovalRequested {
            request: "r1".into(),
            call: None,
            action: "x".into(),
            reason: "y".into(),
        },
        turn_ended(),
        Event::SessionEnded,
    ];
    assert!(push_all(&mut b, &events).is_empty());
}

#[test]
fn usage_is_summed_and_keeps_the_latest_model_and_context() {
    let mut b = efficient();
    b.push(&usage(100, 300, 0.10, 0.2, "anthropic/sonnet-5-5"));
    b.push(&usage(50, 100, 0.05, 0.4, "openrouter/free-model"));
    let t = b.totals();
    assert_eq!((t.input, t.output, t.cache_read), (150, 20, 400));
    assert!((t.cost_usd - 0.15).abs() < 1e-9);
    assert_eq!(t.model, "openrouter/free-model");
    assert_eq!(t.context_percent(), 40);
    assert_eq!(t.cache_percent(), 73);
}

#[test]
fn prefix_pads_to_eleven_columns() {
    assert_eq!(prefix(Role::Worker, Some("T1")), "T1 worker  ");
    assert_eq!(prefix(Role::Implementor, Some("T2")), "T2 impl    ");
    assert_eq!(prefix(Role::Reviewer, Some("T1")), "T1 review  ");
    assert_eq!(prefix(Role::Utility, None), "util       ");
    assert_eq!(prefix(Role::Orchestrator, None), "");
    assert_eq!(prefix(Role::Orchestrator, Some("T3")), "T3         ");
    assert_eq!(prefix(Role::Worker, Some("T100")), "T100 worker ");
    assert_eq!(prefix(Role::Worker, Some("setup")), "setup worker ");
}

#[test]
fn verb_table() {
    for (tool, want) in [
        ("read", "reading"),
        ("search", "searching"),
        ("edit", "editing"),
        ("write", "writing"),
        ("shell", "running"),
        ("code", "looking up"),
        ("spawn", "spawning"),
        ("sot_propose", "proposing"),
    ] {
        assert_eq!(verb(tool), want, "{tool}");
    }
}

#[test]
fn mcp_names_say_calling_and_unknown_tools_say_running_tool() {
    assert_eq!(verb("github/create_issue"), "calling");
    assert_eq!(verb("mcp__github__create_issue"), "calling");
    assert_eq!(tool_action("github/create_issue", "repo"), "calling repo");
    assert_eq!(tool_action("frobnicate", "x"), "running frobnicate x");
    // tool lines name the tool itself; MCP names stay as they are
    assert_eq!(tool_name("read"), "Read");
    assert_eq!(
        tool_name("mcp__github__create_issue"),
        "mcp__github__create_issue"
    );
    assert_eq!(tool_name("github/create_issue"), "github/create_issue");
}

#[test]
fn paths_finds_slash_tokens_with_an_extension_and_optional_position() {
    let text = "see src/auth/refresh.ts:42:7, (crates\\teff\\main.rs) and a/b but not http://x.com/y.html or and/or";
    let found: Vec<&str> = paths(text).into_iter().map(|r| &text[r]).collect();
    assert_eq!(found, ["src/auth/refresh.ts:42:7", "crates\\teff\\main.rs"]);
    assert!(paths("refresh.ts alone").is_empty());
    assert!(paths("v1.2/3.4 versions").is_empty());
    let drive = "edit C:\\work\\a.py.";
    let found: Vec<&str> = paths(drive).into_iter().map(|r| &drive[r]).collect();
    assert_eq!(found, ["C:\\work\\a.py"]);
}

#[test]
fn styled_marks_only_the_path_spans() {
    let spans = styled("open src/a.rs now");
    let kinds: Vec<(&str, Style)> = spans.iter().map(|s| (s.text.as_str(), s.style)).collect();
    assert_eq!(
        kinds,
        [
            ("open ", Style::Plain),
            ("src/a.rs", Style::Path),
            (" now", Style::Plain)
        ]
    );
}

fn wrapped(id: &str, event: Event) -> Event {
    Event::Agent { agent: AgentId::from(id), event: Box::new(event) }
}

#[test]
fn wrapped_errors_show_with_the_agent_name_and_other_wrapped_events_show_nothing() {
    let mut b = efficient();
    let lines = b.push(&wrapped("worker-1", Event::Error { message: "boom".into() }));
    assert_eq!(texts(&lines), ["worker-1 error  boom"]);
    let approval = Event::ApprovalRequested {
        request: "r1".into(),
        call: None,
        action: "write a.txt".into(),
        reason: String::new(),
    };
    assert!(b.push(&wrapped("worker-1", approval)).is_empty(), "the prompt itself is the shell's");
    let silent = [
        Event::Status { role: Role::Worker, task: None, verb: "reading".into(), target: "a.rs".into(), reason: None },
        tool("c1", Role::Worker, None, "read", "a.rs"),
        finished("c1", ToolStatus::Ok, None),
        Event::Text { kind: TextKind::Finding, text: "hello
".into(), done: true },
        Event::Activity { phase: teff_core::protocol::ActivityPhase::Reading, detail: None },
    ];
    for event in silent {
        assert!(b.push(&wrapped("worker-1", event)).is_empty());
    }
    assert!(b.running().is_empty(), "a wrapped call is not one of the session's running calls");
}

#[test]
fn each_wrapped_agent_keeps_its_own_lines() {
    let mut b = efficient();
    b.push(&wrapped("worker-1", tool("c1", Role::Worker, None, "read", "a.rs")));
    b.push(&wrapped("worker-1", finished("c1", ToolStatus::Ok, Some("12 lines"))));
    b.push(&wrapped("worker-2", Event::Text { kind: TextKind::Finding, text: "second agent
".into(), done: true }));
    let one = texts(b.agent_lines(&AgentId::from("worker-1")));
    assert!(one.iter().any(|l| l.contains("a.rs")), "{one:?}");
    assert!(!one.iter().any(|l| l.contains("second agent")));
    let two = texts(b.agent_lines(&AgentId::from("worker-2")));
    assert!(two.iter().any(|l| l.contains("second agent")), "{two:?}");
    assert!(b.agent_lines(&AgentId::from("nobody")).is_empty());
    // Usage adds to the session's cost but does not change its model or context.
    b.push(&Event::Usage {
        input: 1, output: 1, cache_read: 0, cache_write: 0, reasoning: 0, cost_usd: 0.5, context_used: 0.1, model: "main".into(),
    });
    b.push(&wrapped(
        "worker-1",
        Event::Usage { input: 2, output: 2, cache_read: 0, cache_write: 0, reasoning: 0, cost_usd: 0.25, context_used: 0.9, model: "sub".into() },
    ));
    assert_eq!(b.totals().input, 3);
    assert!((b.totals().cost_usd - 0.75).abs() < 1e-9);
    assert_eq!(b.totals().model, "main");
    assert!((b.totals().context_used - 0.1).abs() < 1e-6);
}

#[test]
fn an_agents_lines_are_capped_at_2000_oldest_first() {
    let mut b = efficient();
    for i in 0..2100 {
        b.push(&wrapped("worker-1", Event::Error { message: format!("m{i}") }));
    }
    let lines = texts(b.agent_lines(&AgentId::from("worker-1")));
    assert_eq!(lines.len(), 2000);
    assert_eq!(lines[0], "error  m100");
    assert_eq!(lines[1999], "error  m2099");
}
