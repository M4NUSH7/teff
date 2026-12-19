//! The codec, resume, the hook bus, session start, mode confirmation and the facts tables.

use crate::loop_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::json;
use teff_core::facts::{Facts, TurnSummary, codec};
use teff_core::hooks::{HookBus, HookDecision, HookEvent, HookKind, HookReply};
use teff_core::permission::{AskWrites, PermissionRequest, Permissions, Verdict};
use teff_core::protocol::{
    ApprovalDecision, CallId, Event, Op, OutputStyle, PermissionMode, Role, SessionId, ToolStatus,
};
use teff_core::session::{SessionOptions, open, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_pair, engine_with, text_reply, tool_reply};
use teff_provider::{Message, Opaque, Part, Role as MsgRole, WireFormat};

#[test]
fn loop_codec_round_trips_every_part() {
    let raw = "{ \"b\" : 1,\n \"a\":[2,1] }";
    let parts = vec![
        Part::Text("hello \"quoted\" \u{e9}".into()),
        Part::ToolCall {
            id: "c1".into(),
            name: "edit".into(),
            args: json!({"z": 1, "a": {"y": [1, 2], "x": null}}),
        },
        Part::ToolResult {
            id: "c1".into(),
            content: "line\nline".into(),
            is_error: true,
        },
        Part::ToolResult {
            id: "c2".into(),
            content: String::new(),
            is_error: false,
        },
        Part::Thinking {
            text: Some("hmm".into()),
            opaque: Some(Opaque {
                format: WireFormat::Messages,
                raw: raw.into(),
            }),
        },
        Part::Thinking {
            text: None,
            opaque: None,
        },
    ];
    let json = codec::to_blocks(&parts);
    let back = codec::from_blocks(&json, std::path::Path::new(".")).unwrap();
    assert_eq!(back, parts);
    let Part::Thinking { opaque: Some(o), .. } = &back[4] else { panic!() };
    assert_eq!(o.raw, raw, "the opaque payload survives byte for byte");
    assert!(codec::from_blocks("{}", std::path::Path::new(".")).is_err());
    assert!(codec::from_blocks("[{\"t\":\"nope\"}]", std::path::Path::new(".")).is_err());
}

#[tokio::test]
async fn loop_resume_rebuilds_an_identical_history() {
    let env = Env::new();
    let first = ScriptedProvider::new(vec![
        tool_reply("looking", &[("c1", "echo", json!({"text": "x", "n": 2}))]),
        text_reply("done"),
        text_reply("unused"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, first.clone());
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "one").await;
    finish(front, handle).await;
    let full = {
        let reqs = first.requests();
        let last = reqs.last().unwrap();
        let mut h = last.messages[..last.messages.len() - 1].to_vec();
        h.push(Message {
            role: MsgRole::Assistant,
            parts: vec![Part::Text("done".into())],
        });
        h
    };

    let second = ScriptedProvider::new(vec![text_reply("resumed")]);
    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let provider = second.clone();
    let (mut front, handle) = open(
        prepared,
        SessionOptions {
            resume: Some(session.clone()),
            builder: Some(Box::new(move |b| {
                b.models(Arc::new(StaticModels::new(Arc::new(provider))));
                b.tools(Arc::new(teff_core::testing::EchoTools));
            })),
            ..Default::default()
        },
    )
    .unwrap();
    let (resumed, _) = started(&mut front).await;
    assert_eq!(resumed, session);
    let events = run_turn(&mut front, "two").await;
    assert!(events.iter().any(|e| matches!(e, Event::TurnStarted { turn } if turn.0 == "2")));
    finish(front, handle).await;

    let req = &second.requests()[0];
    let history = &req.messages[..req.messages.len() - 1];
    assert_eq!(&history[..full.len()], &full[..], "the stored history comes back unchanged");
    assert_eq!(history.len(), full.len() + 1);
    assert_eq!(history.last().unwrap(), &Message::user("two"));
}

fn bus_event(tool: &str) -> HookEvent {
    HookEvent::PreTool {
        session: SessionId("s".into()),
        turn: 1,
        call: CallId("c".into()),
        role: Role::Orchestrator,
        tool: tool.into(),
        input: json!({"v": 0}),
    }
}

#[tokio::test]
async fn loop_hook_bus_merge_rule() {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    let first = FnHook::new("first", &[HookKind::PreTool], move |ev| {
        if let HookEvent::PreTool { input, .. } = ev {
            log.lock().unwrap().push(("first", input.clone()));
        }
        HookReply {
            decision: Some(HookDecision::Ask),
            reason: Some("ask first".into()),
            input: Some(json!({"v": 1})),
            context: Some("ctx one".into()),
        }
    });
    let log = seen.clone();
    let second = FnHook::new("second", &[HookKind::PreTool], move |ev| {
        if let HookEvent::PreTool { input, .. } = ev {
            log.lock().unwrap().push(("second", input.clone()));
        }
        HookReply {
            decision: Some(HookDecision::Deny),
            reason: Some("deny second".into()),
            input: Some(json!({"v": 2})),
            context: Some("ctx two".into()),
        }
    });
    let boom = FnHook::new("boom", &[HookKind::PreTool], |_| panic!("hook bug"));
    let third = FnHook::new("third", &[HookKind::PreTool], |_| HookReply {
        decision: Some(HookDecision::Allow),
        reason: Some("allow third".into()),
        context: Some("ctx three".into()),
        ..Default::default()
    });
    let other = FnHook::new("other", &[HookKind::TurnEnd], |_| panic!("not asked"));
    let bus = HookBus::new(vec![first, second, boom, third, other], None);

    let out = bus.fire(&bus_event("edit")).await;
    assert_eq!(out.decision, Some(HookDecision::Deny), "the strongest decision wins");
    assert_eq!(out.reason.as_deref(), Some("deny second"), "its reason is kept");
    assert_eq!(out.input, Some(json!({"v": 2})), "rewrites chain");
    assert_eq!(out.context, ["ctx one", "ctx two", "ctx three"], "in registration order");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen, [("first", json!({"v": 0})), ("second", json!({"v": 1}))], "each sees the earlier rewrite");

    // Decisions and rewrites count only where they are defined.
    let post = HookEvent::PostTool {
        session: SessionId("s".into()),
        turn: 1,
        call: CallId("c".into()),
        role: Role::Orchestrator,
        tool: "edit".into(),
        input: json!({}),
        status: ToolStatus::Ok,
        exit_code: None,
        summary: None,
        error: None,
        paths: vec![],
        touched: vec![],
        bytes_before: None,
        bytes_after: None,
        compression: None,
    };
    let deny_all = FnHook::new("deny", &[HookKind::PostTool], |_| HookReply {
        decision: Some(HookDecision::Deny),
        input: Some(json!(1)),
        context: Some("kept".into()),
        ..Default::default()
    });
    let out = HookBus::new(vec![deny_all], None).fire(&post).await;
    assert_eq!(out.decision, None);
    assert_eq!(out.input, None);
    assert_eq!(out.context, ["kept"]);
}

#[tokio::test]
async fn loop_a_panicking_hook_is_logged_and_the_turn_continues() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("fine")]);
    let (mut front, handle) = engine_with(
        &env.root,
        script,
        teff_core::session::Approvals::Interactive,
        |b| {
            b.hook(FnHook::new("boom", &[HookKind::UserPrompt], |_| panic!("hook bug")));
        },
    );
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert!(events.iter().any(|e| matches!(e, Event::Text { text, .. } if text == "fine")));
    let errors = env.db().read(|c| teff_store::rows::errors(c, 10)).unwrap();
    assert!(errors.iter().any(|e| e.kind == "hook" && e.message.contains("boom")), "{errors:?}");
}

#[tokio::test]
async fn loop_user_prompt_hook_can_block_and_add_context() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("answered")]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), teff_core::session::Approvals::Interactive, |b| {
        b.hook(FnHook::new("gate", &[HookKind::UserPrompt], |ev| match ev {
            HookEvent::UserPrompt { prompt, .. } if prompt.contains("forbidden") => HookReply {
                decision: Some(HookDecision::Deny),
                reason: Some("blocked word".into()),
                ..Default::default()
            },
            _ => HookReply {
                context: Some("house rule: be brief".into()),
                ..Default::default()
            },
        }));
    });
    started(&mut front).await;
    let blocked = run_turn(&mut front, "this is forbidden").await;
    assert!(blocked.iter().any(|e| matches!(
        e,
        Event::Denied { reason, .. }
            if reason == "blocked word; next: change the prompt the hook named, or ask the user"
    )));
    assert_eq!(script.requests().len(), 0, "a blocked prompt never reaches the model");
    run_turn(&mut front, "fine prompt").await;
    finish(front, handle).await;
    let req = &script.requests()[0];
    let Part::Text(last) = &req.messages.last().unwrap().parts[0] else { panic!() };
    assert!(last.contains("house rule: be brief"), "hook context lands in the dynamic block: {last}");
}

#[tokio::test]
async fn loop_post_tool_hook_context_reaches_the_next_call_only_in_the_dynamic_block() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("c1", "echo", json!({}))]),
        text_reply("ok"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), teff_core::session::Approvals::Interactive, |b| {
        b.hook(FnHook::new("note", &[HookKind::PostTool], |_| HookReply {
            context: Some("post-tool note".into()),
            ..Default::default()
        }));
    });
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let reqs = script.requests();
    let text = |m: &Message| match &m.parts[0] {
        Part::Text(t) => t.clone(),
        _ => String::new(),
    };
    assert!(!text(reqs[0].messages.last().unwrap()).contains("post-tool note"));
    assert!(text(reqs[1].messages.last().unwrap()).contains("post-tool note"));
    assert!(reqs[1].messages[..reqs[1].messages.len() - 1]
        .iter()
        .all(|m| !text(m).contains("post-tool note")));
}

#[tokio::test]
async fn loop_session_started_carries_project_branch_mode_and_style() {
    let env = Env::new();
    let git = env.root.join(".git");
    std::fs::create_dir_all(&git).unwrap();
    std::fs::write(git.join("HEAD"), "ref: refs/heads/feature/x\n").unwrap();
    let (mut front, handle) = engine_pair(&env.root, ScriptedProvider::new(vec![]));
    let (_, event) = started(&mut front).await;
    finish(front, handle).await;
    let Event::SessionStarted { project, branch, mode, output_style, .. } = event else { panic!() };
    assert_eq!(project, "proj");
    assert_eq!(branch.as_deref(), Some("feature/x"));
    assert_eq!(mode, PermissionMode::Manual);
    assert_eq!(output_style, OutputStyle::Efficient);
}

#[tokio::test]
async fn loop_session_started_reads_the_branch_of_a_worktree() {
    let env = Env::new();
    let gitdir = env.tmp.path().join("gitdirs").join("wt");
    std::fs::create_dir_all(&gitdir).unwrap();
    std::fs::write(gitdir.join("HEAD"), "ref: refs/heads/topic\n").unwrap();
    std::fs::write(env.root.join(".git"), "gitdir: ../gitdirs/wt\n").unwrap();
    let (mut front, handle) = engine_pair(&env.root, ScriptedProvider::new(vec![]));
    let (_, event) = started(&mut front).await;
    finish(front, handle).await;
    let Event::SessionStarted { branch, .. } = event else { panic!() };
    assert_eq!(branch.as_deref(), Some("topic"));
}

#[tokio::test]
async fn loop_no_repository_means_no_branch() {
    let env = Env::new();
    let (mut front, handle) = engine_pair(&env.root, ScriptedProvider::new(vec![]));
    let (_, event) = started(&mut front).await;
    finish(front, handle).await;
    let Event::SessionStarted { branch, .. } = event else { panic!() };
    assert_eq!(branch, None);
}

#[tokio::test]
async fn loop_summary_check_rejects_more_than_two_hundred_characters() {
    let env = Env::new();
    let (mut front, handle) = engine_pair(&env.root, ScriptedProvider::new(vec![text_reply("x")]));
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let facts = Facts::new(Arc::new(env.db()));
    let mut s = TurnSummary {
        session: session.clone(),
        turn: 1,
        status: "SUCCESS".into(),
        summary: "a".repeat(200),
        sot_tags: vec!["loop".into()],
        model: Some("m".into()),
    };
    facts.put_summary(&s).unwrap();
    assert_eq!(facts.summary(&session, 1).unwrap(), Some(s.clone()));
    s.summary = "a".repeat(201);
    assert!(facts.put_summary(&s).is_err());
    s.summary = "ok".into();
    s.status = "WRONG".into();
    assert!(facts.put_summary(&s).is_err());
    assert_eq!(facts.summary(&session, 2).unwrap(), None);
}

struct ConfirmPolicy {
    confirmed: AtomicUsize,
    set: std::sync::Mutex<Vec<PermissionMode>>,
}

impl Permissions for ConfirmPolicy {
    fn check<'a>(&'a self, req: &'a PermissionRequest<'a>) -> BoxFuture<'a, Verdict> {
        AskWrites.check(req)
    }
    fn remember(&self, _req: &PermissionRequest<'_>) {}
    fn initial_mode(&self) -> PermissionMode {
        PermissionMode::Manual
    }
    fn set_mode(&self, mode: PermissionMode) -> Result<(), String> {
        self.set.lock().unwrap().push(mode);
        Ok(())
    }
    fn needs_confirm(&self, mode: PermissionMode) -> Option<String> {
        (mode == PermissionMode::Yolo).then(|| "yolo skips every prompt".into())
    }
    fn confirm_mode(&self, _mode: PermissionMode) {
        self.confirmed.fetch_add(1, Ordering::SeqCst);
    }
}

#[tokio::test]
async fn loop_set_mode_asks_first_when_the_policy_wants_confirmation() {
    let env = Env::new();
    let policy = Arc::new(ConfirmPolicy {
        confirmed: AtomicUsize::new(0),
        set: Default::default(),
    });
    let p = policy.clone();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), teff_core::session::Approvals::Interactive, move |b| {
        b.permissions(p);
    });
    started(&mut front).await;

    front.ops.send(Op::SetMode { mode: PermissionMode::Auto }).await.unwrap();
    front.ops.send(Op::SetMode { mode: PermissionMode::Yolo }).await.unwrap();
    let ev = until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Some(Event::ApprovalRequested { request, call, reason, .. }) = ev.last().cloned() else { panic!() };
    assert_eq!(call, None);
    assert_eq!(reason, "yolo skips every prompt");
    approve(&mut front, &request, ApprovalDecision::Deny).await;
    front.ops.send(Op::SetMode { mode: PermissionMode::Yolo }).await.unwrap();
    let ev = until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Some(Event::ApprovalRequested { request, .. }) = ev.last().cloned() else { panic!() };
    approve(&mut front, &request, ApprovalDecision::AllowOnce).await;
    finish(front, handle).await;
    assert_eq!(*policy.set.lock().unwrap(), [PermissionMode::Auto, PermissionMode::Yolo]);
    assert_eq!(policy.confirmed.load(Ordering::SeqCst), 1, "a denial keeps the old mode");
}

#[tokio::test]
async fn loop_refused_mode_unknown_command_and_missing_compactor_are_errors() {
    let env = Env::new();
    let (mut front, handle) = engine_pair(&env.root, ScriptedProvider::new(vec![]));
    started(&mut front).await;
    front.ops.send(Op::SetMode { mode: PermissionMode::Auto }).await.unwrap();
    front
        .ops
        .send(Op::SlashCommand {
            name: "nope".into(),
            args: String::new(),
        })
        .await
        .unwrap();
    front.ops.send(Op::Compact).await.unwrap();
    let mut errors = Vec::new();
    loop {
        match next_event(&mut front).await {
            Event::Error { message } => errors.push(message),
            // the session is empty, so there is nothing to compact
            event if format!("{event:?}").contains("Nothing to compact yet.") => break,
            Event::Status { verb, .. } if verb == "compacted" => panic!("an empty session was compacted"),
            _ => {}
        }
    }
    finish(front, handle).await;
    assert_eq!(errors, ["unknown command /nope"]);
}

#[tokio::test]
async fn loop_a_second_prompt_queues_one_deep() {
    let env = Env::new();
    let (mut slow, _) = ProbeTool::new("slow", true);
    slow.wait_for_cancel = true;
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("s", "slow", json!({}))]),
        text_reply("second answered"),
    ]);
    let tools = Tools(vec![Arc::new(slow)]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), teff_core::session::Approvals::Interactive, move |b| {
        b.tools(Arc::new(tools));
    });
    started(&mut front).await;
    prompt(&mut front, "first").await;
    until(&mut front, |e| matches!(e, Event::ToolStarted { .. })).await;
    prompt(&mut front, "second").await;
    prompt(&mut front, "third").await;
    until(&mut front, |e| matches!(e, Event::Error { message } if message.contains("queued"))).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    let rest = until(&mut front, |e| matches!(e, Event::Text { text, .. } if text == "second answered")).await;
    assert!(rest.iter().any(|e| matches!(e, Event::TurnStarted { turn } if turn.0 == "2")));
    finish(front, handle).await;
}
