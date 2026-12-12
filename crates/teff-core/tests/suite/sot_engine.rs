//! Through the engine with the scripted provider: the phase 3b check on `edit` and `write`,
//! the prompt block, `sot_propose` in each mode, and the `sot:` search filter.

use crate::commands_common;

use std::sync::Arc;

use commands_common::*;
use serde_json::json;
use teff_core::protocol::{ApprovalDecision, Event, FrontEnd, Op, PermissionMode, Role};
use teff_core::session::Approvals;
use teff_core::sot::{ProposeTools, SotFilter, SotState, Vocabulary};
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};
use teff_core::tool::{AgentInfo, ToolProvider};
use teff_core::tools::SearchFilter;
use teff_provider::Part;

const SOT: &str = "[[keyword]]\nname = \"AUTH\"\ndescription = \"Login and sessions\"\npaths = [\"src/auth/**\"]\n\n\
[[keyword]]\nname = \"LEGACY\"\ndescription = \"Old code\"\nstate = \"inactive\"\n";

fn setup() -> Env {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::create_dir_all(env.root.join("src/auth")).unwrap();
    std::fs::write(env.root.join(".teff/sot.toml"), SOT).unwrap();
    std::fs::write(env.root.join("src/a.rs"), "fn a() {}\n").unwrap();
    env
}

async fn turn(front: &mut FrontEnd) -> Vec<Event> {
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: "go".into() }).await.unwrap();
    until(front, |e| matches!(e, Event::TurnEnded { .. })).await
}

fn denied(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Denied { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .collect()
}

fn edit(id: &str, new: &str) -> Vec<teff_provider::StreamEvent> {
    tool_reply("", &[(id, "edit", json!({"path": "src/a.rs", "old": "fn a() {}", "new": new}))])
}

#[tokio::test]
async fn an_edit_writing_an_unknown_or_inactive_tag_is_denied_and_a_valid_one_passes() {
    let env = setup();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[plan]\nenforce = false\n").unwrap();
    let script = ScriptedProvider::new(vec![
        edit("e1", "// [SOT:NOPE]\nfn a() {}"),
        text_reply("ok"),
        edit("e2", "// [SOT:LEGACY]\nfn a() {}"),
        text_reply("ok"),
        tool_reply("", &[("w1", "write", json!({"path": "src/new.rs", "content": "fn n() {}\n"}))]),
        text_reply("ok"),
        edit("e3", "// [SOT:AUTH]\nfn a() {}"),
        text_reply("ok"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
    start(&mut front).await;

    let first = turn(&mut front).await;
    let next = "; next: change the action the hook named, or ask the user";
    assert_eq!(denied(&first), [format!("sot: src/a.rs:1 unknown keyword [SOT:NOPE]{next}")]);
    let second = turn(&mut front).await;
    assert_eq!(denied(&second), [format!("sot: src/a.rs:1 inactive keyword [SOT:LEGACY]{next}")]);
    let third = turn(&mut front).await;
    assert_eq!(denied(&third), [format!("sot: src/new.rs:1 new file needs a [SOT:...] tag{next}")]);
    assert!(!env.root.join("src/new.rs").exists());
    assert_eq!(std::fs::read_to_string(env.root.join("src/a.rs")).unwrap(), "fn a() {}\n");

    // A valid tag goes on to the permission check (manual asks), then runs.
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: "go".into() }).await.unwrap();
    let asked = until(&mut front, |e| matches!(e, Event::ApprovalRequested { .. })).await;
    let Some(Event::ApprovalRequested { request, .. }) = asked.last().cloned() else { panic!() };
    front
        .ops
        .send(Op::Approval { request, decision: ApprovalDecision::AllowOnce })
        .await
        .unwrap();
    let rest = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(denied(&rest).is_empty());
    finish(front, handle).await;
    assert_eq!(
        std::fs::read_to_string(env.root.join("src/a.rs")).unwrap(),
        "// [SOT:AUTH]\nfn a() {}\n"
    );

    // The model saw the sot: reason, and the vocabulary block (active keywords only).
    let reqs = script.requests();
    let system: String = reqs[0]
        .system
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.clone()),
            _ => None,
        })
        .collect();
    assert!(
        system.contains("vocabulary (tag files with [SOT:KEYWORD]; use these words, not synonyms):\nAUTH: Login and sessions"),
        "{system}"
    );
    assert!(!system.contains("LEGACY"));
    let tool_result = reqs[1].messages.iter().flat_map(|m| &m.parts).find_map(|p| match p {
        Part::ToolResult { content, .. } => Some(content.clone()),
        _ => None,
    });
    assert!(tool_result.unwrap().contains("sot: src/a.rs:1 unknown keyword"));
}

#[tokio::test]
async fn sot_toml_stays_closed_to_write() {
    let env = setup();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("w", "write", json!({"path": ".teff/sot.toml", "content": "x"}))]),
        text_reply("ok"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |_| {});
    start(&mut front).await;
    let events = turn(&mut front).await;
    finish(front, handle).await;
    assert_eq!(denied(&events).len(), 1);
    assert_eq!(std::fs::read_to_string(env.root.join(".teff/sot.toml")).unwrap(), SOT);
}

// ---- sot_propose ----

fn propose() -> Vec<teff_provider::StreamEvent> {
    tool_reply(
        "",
        &[(
            "p",
            "sot_propose",
            json!({"name": "BILLING", "description": "Invoices and payments", "paths": ["src/billing/**"]}),
        )],
    )
}

fn result_text(script: &ScriptedProvider) -> String {
    script.requests()[1]
        .messages
        .iter()
        .flat_map(|m| &m.parts)
        .find_map(|p| match p {
            Part::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .unwrap()
}

/// Sets the mode (yolo's confirmation approved), runs one `sot_propose` turn approving any
/// question, and returns whether it was asked and with what.
async fn propose_in(mode: PermissionMode) -> (Option<String>, Env, String) {
    let env = setup();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[plan]\nenforce = false\n").unwrap();
    let script = ScriptedProvider::new(vec![propose(), text_reply("ok")]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
    start(&mut front).await;
    if mode != PermissionMode::Manual {
        front.ops.send(Op::SetMode { mode }).await.unwrap();
        let events = until(&mut front, |e| {
            matches!(e, Event::ModeChanged { .. } | Event::ApprovalRequested { .. })
        })
        .await;
        if let Some(Event::ApprovalRequested { request, .. }) = events.last().cloned() {
            front.ops.send(Op::Approval { request, decision: ApprovalDecision::AllowOnce }).await.unwrap();
            until(&mut front, |e| matches!(e, Event::ModeChanged { .. })).await;
        }
    }
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: "add a keyword for billing".into() }).await.unwrap();
    let mut asked = None;
    loop {
        match next(&mut front).await {
            Event::ApprovalRequested { request, reason, action, .. } => {
                assert_eq!(action, "add keyword BILLING: Invoices and payments");
                asked = Some(reason);
                front.ops.send(Op::Approval { request, decision: ApprovalDecision::AllowOnce }).await.unwrap();
            }
            Event::TurnEnded { .. } => break,
            _ => {}
        }
    }
    finish(front, handle).await;
    (asked, env, result_text(&script))
}

#[tokio::test]
async fn sot_propose_asks_in_manual_and_auto_and_not_in_yolo_then_writes_the_file() {
    for mode in [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo] {
        let (asked, env, result) = propose_in(mode).await;
        match mode {
            PermissionMode::Yolo => assert_eq!(asked, None, "yolo skips the question"),
            _ => assert_eq!(asked.as_deref(), Some("add keyword BILLING: Invoices and payments"), "{mode:?}"),
        }
        assert_eq!(result, "added BILLING", "{mode:?}");
        let v = Vocabulary::load(&env.root).unwrap();
        let k = v.get("BILLING").expect("saved");
        assert!(k.active);
        assert_eq!(k.paths, ["src/billing/**"]);
        let text = std::fs::read_to_string(env.root.join(".teff/sot.toml")).unwrap();
        assert!(text.starts_with(SOT), "the file is appended to, not rewritten:\n{text}");
    }
}

#[tokio::test]
async fn sot_propose_refuses_a_bad_name_or_a_duplicate() {
    for (input, want) in [
        (json!({"name": "billing", "description": "x"}), "not a keyword name"),
        (json!({"name": "AUTH", "description": "x"}), "already a keyword"),
        (json!({"name": "NEW", "description": "x", "paths": ["["]}), "bad glob"),
    ] {
        let env = setup();
        let script = ScriptedProvider::new(vec![tool_reply("", &[("p", "sot_propose", input)]), text_reply("ok")]);
        let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
        start(&mut front).await;
        let events = turn(&mut front).await;
        finish(front, handle).await;
        assert!(!events.iter().any(|e| matches!(e, Event::ApprovalRequested { .. })));
        assert!(result_text(&script).contains(want), "{}", result_text(&script));
        assert_eq!(std::fs::read_to_string(env.root.join(".teff/sot.toml")).unwrap(), SOT);
    }
}

#[test]
fn sot_propose_is_only_for_the_session_agent() {
    let state = Arc::new(SotState::new(std::env::temp_dir(), Vocabulary::default(), None, None));
    let tools = ProposeTools::new(state);
    let info = |depth| AgentInfo {
        role: Role::Orchestrator,
        depth,
        writes: true,
        mcp: Vec::new(),
        skills: None,
    };
    let names: Vec<String> = tools.tools(&info(0)).iter().map(|t| t.def().name.clone()).collect();
    assert_eq!(names, ["sot_propose"]);
    assert!(tools.tools(&info(1)).is_empty());
}

// ---- sot: filter ----

#[test]
fn the_filter_takes_its_prefix_only() {
    let env = setup();
    let state = Arc::new(SotState::load(env.root.clone(), None));
    let f = SotFilter::new(state);
    let (rest, keep) = f.take("sot:AUTH fn \\w+").unwrap();
    assert_eq!(rest, "fn \\w+");
    assert!(keep("src/auth/x.rs"));
    assert!(!keep("src/a.rs"));
    assert_eq!(f.take("sot:AUTH").unwrap().0, "");
    assert!(f.take("fn sot:AUTH").is_none());
    assert!(f.take("sot:lower x").is_none());
}

#[tokio::test]
async fn search_with_sot_keeps_path_rule_and_tagged_files() {
    let env = setup();
    std::fs::write(env.root.join("src/auth/login.rs"), "fn login() {}\n").unwrap();
    std::fs::write(env.root.join("src/other.rs"), "// [SOT:AUTH]\nfn other() {}\n").unwrap();
    std::fs::write(env.root.join("src/plain.rs"), "fn plain() {}\n").unwrap();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("s", "search", json!({"pattern": "sot:AUTH fn"}))]),
        text_reply("ok"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
    start(&mut front).await;
    turn(&mut front).await;
    finish(front, handle).await;
    let out = result_text(&script);
    assert!(out.contains("src/auth/login.rs"), "{out}");
    assert!(out.contains("src/other.rs"), "{out}");
    assert!(!out.contains("plain"), "{out}");
    assert!(!out.contains("src/a.rs"), "{out}");
}
