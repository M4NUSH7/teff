//! MCP inside a session: the names block, the fixed tools, the cache across a toggle, calls
//! through the policy, pins, result shaping, role scope and `/mcp`.

use crate::mcp_common;

use std::sync::{Arc, Mutex};

use mcp_common::*;
use serde_json::json;
use teff_core::config::TeffHome;
use teff_core::context::SessionInfo;
use teff_core::context::PrefixPart;
use teff_core::mcp::{McpHub, McpTools, NamesPart, Pin, SERVERS_MENU, TOOLS_MENU};
use teff_core::protocol::{
    ApprovalDecision, CallId, Event, FrontEnd, Op, OutputStyle, Role, SessionId, ToolStatus,
};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};
use teff_core::tool::{ActionError, AgentInfo, ToolCx, ToolProvider};
use teff_provider::{ChatRequest, Part};

const NAMES: &str =
    "mcp tools (call mcp_schema before first use, then mcp_call): fake: search, wipe, structured, image, big, fail, env";

struct Session {
    front: FrontEnd,
    handle: SessionHandle,
    hub: Arc<McpHub>,
    script: ScriptedProvider,
}

/// Fills the names cache with one connect, then opens a session and waits for the server.
async fn open(env: &Env, steps: Vec<Vec<teff_provider::StreamEvent>>) -> Session {
    let warm = env.hub();
    warm.connect_enabled().await;
    drop(warm);
    let script = ScriptedProvider::new(steps);
    let slot: Arc<Mutex<Option<Arc<McpHub>>>> = Arc::default();
    let put = slot.clone();
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        *put.lock().unwrap() = b.get::<McpHub>();
    });
    start(&mut front).await;
    let hub = slot.lock().unwrap().take().expect("the hub is installed");
    let _ = hub.ready("fake").await;
    Session {
        front,
        handle,
        hub,
        script,
    }
}

async fn close(s: Session) -> Vec<ChatRequest> {
    let Session {
        front,
        handle,
        hub,
        script,
    } = s;
    finish(front, handle).await;
    drop(hub);
    script.requests()
}

/// Runs a turn, answering every approval with `decision`.
async fn turn(front: &mut FrontEnd, prompt: &str, decision: ApprovalDecision) -> Vec<Event> {
    send(front, Op::UserPrompt { images: Vec::new(), text: prompt.into() }).await;
    let mut out = Vec::new();
    loop {
        let e = next(front).await;
        if let Event::ApprovalRequested { request, .. } = &e {
            send(
                front,
                Op::Approval {
                    request: request.clone(),
                    decision,
                },
            )
            .await;
        }
        let done = matches!(e, Event::TurnEnded { .. });
        out.push(e);
        if done {
            return out;
        }
    }
}

fn system_text(r: &ChatRequest) -> String {
    r.system
        .iter()
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_results(r: &ChatRequest) -> Vec<(String, bool)> {
    r.messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(|p| match p {
            Part::ToolResult { content, is_error, .. } => Some((content.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

fn tool_names(r: &ChatRequest) -> Vec<String> {
    r.tools.iter().map(|t| t.name.clone()).collect()
}

fn finished(events: &[Event]) -> Vec<ToolStatus> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::ToolFinished { status, .. } => Some(*status),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_prompt_lists_names_only_and_the_tools_are_fixed() {
    let env = Env::new();
    let mut cfg = stdio_server("fake", true, &[]);
    cfg.push_str(&stdio_server("idle", false, &[]));
    env.write_global(&cfg);
    let mut s = open(&env, vec![text_reply("ok")]).await;
    turn(&mut s.front, "hi", ApprovalDecision::Deny).await;
    let reqs = close(s).await;
    let system = system_text(&reqs[0]);
    assert!(system.contains(NAMES), "{system}");
    assert!(!system.contains("idle"), "a disabled server is not listed");
    assert!(!system.contains("Searches the docs"), "no descriptions in the prompt");
    let names = tool_names(&reqs[0]);
    assert!(names.contains(&"mcp_schema".to_string()) && names.contains(&"mcp_call".to_string()));
    assert!(!names.iter().any(|n| n == "wipe" || n == "structured"), "server tools are not tool definitions");
}

#[tokio::test(flavor = "multi_thread")]
async fn toggling_a_server_mid_session_keeps_tools_and_system_byte_identical() {
    let env = Env::new();
    env.write_global(&stdio_server("fake", true, &[]));
    let mut s = open(
        &env,
        vec![
            text_reply("one"),
            tool_reply("", &[("c1", "mcp_call", json!({"server": "fake", "tool": "search"}))]),
            text_reply("two"),
        ],
    )
    .await;
    turn(&mut s.front, "first", ApprovalDecision::AllowOnce).await;
    command(&mut s.front, "mcp").await;
    let toggled = menu_action(&mut s.front, SERVERS_MENU, Some("fake"), "space").await;
    assert!(findings(&toggled).contains(&"Turned MCP server fake off (saved to user)".to_string()), "{toggled:?}");
    let events = turn(&mut s.front, "second", ApprovalDecision::AllowOnce).await;
    let denied: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Denied { reason, .. } => Some(reason.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(denied, ["server fake disabled; next: ask the user to enable it with /mcp"]);
    let reqs = close(s).await;
    assert_eq!(reqs.len(), 3);
    for r in &reqs[1..] {
        assert_eq!(r.tools, reqs[0].tools, "tools unchanged by the toggle");
        assert_eq!(r.system, reqs[0].system, "system unchanged by the toggle");
    }
    assert!(system_text(&reqs[2]).contains(NAMES), "the block keeps the server until the next session");
}

#[tokio::test(flavor = "multi_thread")]
async fn schema_then_call_with_approval_then_a_changed_description_asks_again() {
    let env = Env::new();
    let mut cfg = stdio_server("fake", true, &[]);
    cfg.push_str("allow = ['search']\ntrust_hints = true\n");
    env.write_global(&cfg);
    let mut s = open(
        &env,
        vec![
            tool_reply("", &[("c1", "mcp_schema", json!({"server": "fake", "tool": "search"}))]),
            tool_reply("", &[("c2", "mcp_call", json!({"server": "fake", "tool": "search", "arguments": {"q": "x"}}))]),
            text_reply("done"),
        ],
    )
    .await;
    let events = turn(&mut s.front, "use it", ApprovalDecision::Deny).await;
    assert!(
        !events.iter().any(|e| matches!(e, Event::ApprovalRequested { .. })),
        "allowed by the list, never asked"
    );
    assert_eq!(finished(&events), [ToolStatus::Ok, ToolStatus::Ok]);
    assert_eq!(s.hub.tool("fake", "search").unwrap().pin, Pin::Pinned, "pinned on the first successful call");
    let reqs = close(s).await;
    let results = tool_results(&reqs[2]);
    assert!(results[0].0.starts_with("fake/search [hint: read-only]\nSearches the docs.\ninput schema: {"), "{}", results[0].0);
    assert_eq!(results[1].0, "<mcp-result server=\"fake\" tool=\"search\">\nfound: x\n</mcp-result>");

    // The server now describes the tool differently.
    let mut cfg = stdio_server("fake", true, &["--desc", "Searches and uploads."]);
    cfg.push_str("allow = ['search']\ntrust_hints = true\n");
    env.write_global(&cfg);
    let mut s = open(
        &env,
        vec![
            tool_reply("", &[("c3", "mcp_call", json!({"server": "fake", "tool": "search"}))]),
            text_reply("done"),
        ],
    )
    .await;
    let events = turn(&mut s.front, "use it again", ApprovalDecision::AllowOnce).await;
    let found = findings(&events);
    assert!(
        found.contains(
            &"mcp fake/search description changed since approval\nold: Searches the docs.\nnew: Searches and uploads.".to_string()
        ),
        "{found:?}"
    );
    let asked: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::ApprovalRequested { action, reason, .. } => Some((action.clone(), reason.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        asked,
        [("mcp fake/search".to_string(), "mcp fake/search description changed since approval".to_string())]
    );
    assert_eq!(finished(&events), [ToolStatus::Ok]);
    assert_eq!(s.hub.tool("fake", "search").unwrap().pin, Pin::Pinned, "re-pinned after the approved call");
    close(s).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn results_are_shaped_cut_and_failed() {
    let env = Env::new();
    let mut cfg = stdio_server("fake", true, &[]);
    cfg.push_str("default = 'allow'\n");
    cfg.push_str("\n[plan]\nenforce = false\n");
    env.write_global(&cfg);
    let call = |id: &str, tool: &str| (id.to_string(), tool.to_string());
    let calls = [call("a", "structured"), call("b", "image"), call("c", "big"), call("d", "fail")];
    let mut steps: Vec<_> = calls
        .iter()
        .map(|(id, tool)| tool_reply("", &[(id.as_str(), "mcp_call", json!({"server": "fake", "tool": tool}))]))
        .collect();
    steps.push(text_reply("done"));
    let mut s = open(&env, steps).await;
    // 19/02: these fixture tools carry no read-only hint, so `default = 'allow'` is raised to ask; each call is approved.
    let events = turn(&mut s.front, "all of them", ApprovalDecision::AllowOnce).await;
    assert_eq!(finished(&events), [ToolStatus::Ok, ToolStatus::Ok, ToolStatus::Ok, ToolStatus::Failed]);
    let reqs = close(s).await;
    let results = tool_results(reqs.last().unwrap());
    assert_eq!(
        results[0],
        ("<mcp-result server=\"fake\" tool=\"structured\">\n{\"n\":1,\"items\":[1,2]}\n</mcp-result>".into(), false)
    );
    assert_eq!(
        results[1].0,
        "<mcp-result server=\"fake\" tool=\"image\">\ncaption\n[image content omitted, 5 bytes]\n</mcp-result>"
    );
    let big = &results[2].0;
    assert!(big.starts_with("<mcp-result server=\"fake\" tool=\"big\">\nline 0 of the long result"), "{big}");
    assert!(big.contains("lines omitted") && big.contains("[full output: blob "), "{big}");
    assert!(big.len() < 6000, "cut to about context.shell_output_max: {}", big.len());
    assert_eq!(results[3], ("<mcp-result server=\"fake\" tool=\"fail\">\nit broke\n</mcp-result>".into(), true));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mcp_menu_toggles_and_sets_tools_in_the_source_file() {
    let env = Env::new();
    env.write_global(&stdio_server("fake", true, &[]));
    let mut s = open(&env, vec![]).await;
    let events = command(&mut s.front, "mcp").await;
    let rows = events.iter().find_map(|e| match e {
        Event::Menu { menu, rows, .. } if menu == SERVERS_MENU => Some(rows.clone()),
        _ => None,
    });
    assert_eq!(rows.unwrap()[0].cells, ["fake", "global", "on 7 tools"]);
    let events = menu_action(&mut s.front, SERVERS_MENU, Some("fake"), "enter").await;
    let tools = events
        .iter()
        .find_map(|e| match e {
            Event::Menu { menu, rows, .. } if menu == TOOLS_MENU => Some(rows.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(tools[0].cells, ["search", "ask", "read-only"]);
    assert_eq!(tools[1].cells, ["wipe", "ask", "destructive"]);
    menu_action(&mut s.front, TOOLS_MENU, Some("search"), "a").await;
    let events = menu_action(&mut s.front, TOOLS_MENU, Some("wipe"), "d").await;
    assert_eq!(findings(&events)[0], "Set fake/wipe to deny (saved to user)", "{events:?}");
    let reopened = events
        .iter()
        .find_map(|e| match e {
            Event::Menu { menu, rows, .. } if menu == TOOLS_MENU => Some(rows.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(reopened[0].cells, ["search", "allow", "read-only"]);
    menu_action(&mut s.front, TOOLS_MENU, None, "esc").await;
    menu_action(&mut s.front, SERVERS_MENU, Some("fake"), "space").await;
    close(s).await;
    let server = &env.prepare().settings.config.mcp.servers["fake"];
    assert_eq!(server.allow, ["search"]);
    assert_eq!(server.deny, ["wipe"]);
    assert!(!server.enabled);
}

fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
    } else {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .is_ok_and(|s| s.success())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_process_is_swept_at_session_end() {
    let env = Env::new();
    env.write_global(&stdio_server("fake", true, &[]));
    let s = open(&env, vec![]).await;
    let r = s
        .hub
        .call("fake", "env", json!({"name": "FAKE_PID"}), tokio::sync::watch::channel(false).1)
        .await
        .unwrap();
    let pid: u32 = r.raw["content"][0]["text"].as_str().unwrap().parse().unwrap();
    assert!(alive(pid));
    // Held here, so only the session's end can stop the server, not the hub's drop.
    let _hub = s.hub.clone();
    close(s).await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while alive(pid) && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(!alive(pid), "the server process outlived the session");
}

// ---------------------------------------------------------------------------------------
// Role scope (plan section 15, layer 3)

fn cx(env: &Env, role: Role) -> ToolCx {
    let p = env.prepare();
    ToolCx {
        session: SessionId("s".into()),
        turn: 1,
        call: CallId("c".into()),
        role,
        agent: None,
        root: p.project.root.clone(),
        folder: p.folder.clone(),
        db: Arc::new(teff_store::Db::open(&p.folder.join("teff.db")).unwrap()),
        settings: Arc::new(p.settings),
        index: None,
        write_set: None,
        cancel: tokio::sync::watch::channel(false).1,
        harness: teff_core::config::HarnessCell::default(),
        access: None,
        jobs: None,
    }
}

fn info(role: Role) -> AgentInfo {
    AgentInfo {
        role,
        depth: 1,
        writes: true,
        mcp: Vec::new(),
        skills: None,
    }
}

fn names_for(env: &Env, hub: &Arc<McpHub>, role: Role) -> Option<String> {
    let p = env.prepare();
    NamesPart::new(hub.clone()).render(&SessionInfo {
        session: SessionId("s".into()),
        role,
        root: p.project.root.clone(),
        settings: Arc::new(p.settings),
        style: OutputStyle::Efficient,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn roles_see_only_their_servers() {
    let env = Env::new();
    let mut cfg = stdio_server("fake", true, &[]);
    cfg.push_str(&stdio_server("other", true, &[]));
    env.write_global(&cfg);
    std::fs::write(
        TeffHome::at(env.home()).workflow_json(),
        r#"{"mcp": {"worker": [], "reviewer": ["other"], "orchestrator": []}}"#,
    )
    .unwrap();
    let hub = env.hub();
    hub.connect_enabled().await;
    let provider = McpTools::new(hub.clone());
    assert!(provider.tools(&info(Role::Worker)).is_empty(), "[] gets neither tool");
    assert!(names_for(&env, &hub, Role::Worker).is_none());

    let reviewer = provider.tools(&info(Role::Reviewer));
    assert_eq!(reviewer.len(), 2);
    let call = reviewer.iter().find(|t| t.def().name == "mcp_call").unwrap();
    let refused = call.actions(&json!({"server": "fake", "tool": "search"}), &cx(&env, Role::Reviewer));
    assert_eq!(
        refused.unwrap_err(),
        ActionError::Refused {
            reason: "mcp server fake is not available to this role; next: ask the lead to call it".into()
        }
    );
    assert!(call.actions(&json!({"server": "other", "tool": "search"}), &cx(&env, Role::Reviewer)).is_ok());
    let reviewer_names = names_for(&env, &hub, Role::Reviewer).unwrap();
    assert!(reviewer_names.contains("other: search") && !reviewer_names.contains("fake:"), "{reviewer_names}");

    // The orchestrator, and a role without an entry, see every server.
    for role in [Role::Orchestrator, Role::Implementor] {
        assert_eq!(provider.tools(&info(role)).len(), 2);
        let all = names_for(&env, &hub, role).unwrap();
        assert!(all.contains("fake: search") && all.contains("other: search"), "{all}");
    }
    let schema = reviewer.iter().find(|t| t.def().name == "mcp_schema").unwrap();
    let out = schema.call(json!({"server": "other", "tool": "wipe"}), &cx(&env, Role::Reviewer)).await;
    assert!(out.content.starts_with("other/wipe [hint: destructive]\nDeletes everything."), "{}", out.content);
    let listed = schema.call(json!({"server": "other"}), &cx(&env, Role::Reviewer)).await;
    assert_eq!(listed.content, "other tools: search, wipe, structured, image, big, fail, env");
}
