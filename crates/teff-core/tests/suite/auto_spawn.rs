//! `spawn` is a write-in action: Allow in Auto and Yolo, Ask in Manual, and a headless Auto session runs a subagent (ADR 0022).

use crate::loop_common;
use crate::policy_common;
use crate::subagents_kit as kit;

use std::sync::Arc;
use std::time::Duration;

use loop_common::{Env, finish, prompt, started, until};
use policy_common::{Harness, check, input, is_allow, is_ask};
use teff_core::protocol::{Event, PermissionMode, Role};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, text_reply};
use teff_core::tool::{Action, ActionKind};

fn spawn_action() -> Action {
    Action::new(ActionKind::Other, "spawn 1 agents")
}

#[tokio::test]
async fn spawn_is_allowed_in_auto_and_asks_in_manual() {
    let h = Harness::new();
    let (spawn, other) = ([spawn_action()], [Action::new(ActionKind::Other, "something else")]);
    let i = input();
    for (mode, allowed) in [(PermissionMode::Auto, true), (PermissionMode::Yolo, true), (PermissionMode::Manual, false)] {
        let v = check(&h.policy, mode, &spawn, "spawn", &h.root, &i).await;
        assert_eq!(is_allow(&v), allowed, "spawn in {mode:?}: {v:?}");
        assert_eq!(is_ask(&v), !allowed, "spawn in {mode:?}: {v:?}");
    }
    // Any other `Other` action stays Unknown, which asks in every mode.
    for mode in [PermissionMode::Auto, PermissionMode::Manual] {
        let v = check(&h.policy, mode, &other, "frob", &h.root, &i).await;
        assert!(is_ask(&v), "an unknown tool in {mode:?}: {v:?}");
    }
}

#[tokio::test]
async fn a_headless_auto_session_runs_a_subagent() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        "[local]\n[plan]\nenforce=false\n[permissions]\nmode='auto'\n",
    )
    .unwrap();
    let orch = ScriptedProvider::new(vec![kit::spawn_call("s1", vec![kit::agent("explore", "look around")]), text_reply("done")]);
    let explorer = ScriptedProvider::new(vec![text_reply(&kit::explore_ret("looked around"))]);
    let fleet = kit::Fleet::with(vec![
        (Role::Orchestrator, vec![("o", Arc::new(orch) as _)]),
        (Role::Worker, vec![("w", Arc::new(explorer) as _)]),
    ]);
    let o = kit::open(&env.home(), &env.root, fleet, kit::direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    let events = tokio::time::timeout(Duration::from_secs(10), async {
        started(&mut front).await;
        prompt(&mut front, "go").await;
        until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await
    })
    .await
    .expect("the turn did not end within 10 s");
    finish(front, handle).await;

    assert!(kit::errors(&events).is_empty(), "{events:?}");
    assert!(events.iter().any(|e| matches!(e, Event::SubagentStarted { .. })), "no subagent started: {events:?}");
    assert!(
        events.iter().any(|e| matches!(e, Event::SubagentStopped { ok: true, .. })),
        "no subagent stopped ok: {events:?}"
    );
}
