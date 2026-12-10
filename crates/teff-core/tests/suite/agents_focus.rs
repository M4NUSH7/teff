//! `/agents`: Enter on an agent row asks the front end to focus that agent and closes the menu;
//! Enter on a role row still prints the role's prompt.

use crate::loop_common;
use crate::subagents_kit as kit;

use kit::*;
use loop_common::*;
use teff_core::protocol::{Event, FrontEnd, Op};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, Step};

async fn enter(front: &mut FrontEnd, row: &str) {
    front
        .ops
        .send(Op::MenuAction { menu: "agents".into(), row: Some(row.into()), key: "enter".into(), input: None })
        .await
        .unwrap();
}

#[tokio::test]
async fn enter_on_an_agent_row_focuses_it_and_closes_the_menu_and_a_role_row_prints_its_prompt() {
    let env = Env::new();
    configure(&env.home(), "manual", "[subagents]\nmax = 1\n", None);
    let script = ScriptedProvider::steps(vec![
        Step::Respond(spawn_call("s1", vec![agent("explore", "first"), agent("worker", "second")])),
        Step::Hang(vec![]),
        Step::Hang(vec![]),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "explore").await;
    until(&mut front, |e| matches!(e, Event::SubagentQueued { .. })).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;

    front.ops.send(Op::SlashCommand { name: "agents".into(), args: String::new() }).await.unwrap();
    until(&mut front, |e| matches!(e, Event::Menu { menu, .. } if menu == "agents")).await;

    enter(&mut front, "agent:explore-1").await;
    let chosen = until(&mut front, |e| matches!(e, Event::MenuClosed { menu } if menu == "agents")).await;
    let focus = chosen.iter().position(|e| matches!(e, Event::FocusAgent { agent } if agent.0 == "explore-1"));
    let closed = chosen.len() - 1;
    assert!(focus.is_some_and(|at| at < closed), "FocusAgent, then the menu closes: {chosen:?}");

    // the menu is gone from the engine's side, so open it again for a role row
    front.ops.send(Op::SlashCommand { name: "agents".into(), args: String::new() }).await.unwrap();
    until(&mut front, |e| matches!(e, Event::Menu { menu, .. } if menu == "agents")).await;
    enter(&mut front, "role:worker").await;
    let printed = until(&mut front, |e| matches!(e, Event::Text { text, .. } if text.contains("You are a worker"))).await;
    assert!(!printed.iter().any(|e| matches!(e, Event::FocusAgent { .. })), "{printed:?}");
    finish(front, handle).await;
}
