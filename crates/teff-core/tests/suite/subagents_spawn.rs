//! The `spawn` tool and use 12: argument checks, results in request order, the unverified flag.

use crate::loop_common;
use crate::subagents_kit as kit;

use std::sync::{Arc, Mutex};

use kit::*;
use loop_common::*;
use serde_json::{Value, json};
use teff_core::protocol::{Event, Role};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, text_reply};
use teff_gate::ask::Use;

fn minified(text: &str) -> String {
    serde_json::from_str::<Value>(text).unwrap().to_string()
}

#[tokio::test]
async fn results_come_back_in_request_order_one_block_per_agent() {
    let env = Env::new();
    // the places the scripted reports name
    std::fs::write(env.root.join("a.rs"), "fn a()\n").unwrap();
    std::fs::write(env.root.join("a.txt"), "a\n").unwrap();
    configure(&env.home(), "manual", "", None);
    let first = explore_ret("first answer");
    let second = worker_ret(&["a.txt"], "second answer");
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![agent("explore", "first"), writer("implementor", "second", &["a.txt"])]),
        text_reply("done"),
    ]);
    // The explorer's answer is held until the implementor has stopped.
    let explorer = Gated::new(ScriptedProvider::new(vec![text_reply(&first)]), |_| true);
    let implementor = ScriptedProvider::new(vec![text_reply(&second)]);
    let gated = explorer.clone();
    let ask: Ask = Arc::new(|use_, _, _| match use_ { Use::ReturnValid => noul(true), Use::NeedsPlan => choice(0), _ => unsure() });
    let fleet = Fleet::with(vec![
        (Role::Orchestrator, vec![("o", Arc::new(script.clone()) as _)]),
        (Role::Worker, vec![("w", Arc::new(explorer) as _)]),
        (Role::Implementor, vec![("i", Arc::new(implementor) as _)]),
    ]);
    let o = open(&env.home(), &env.root, fleet, ask, Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    prompt(&mut front, "two agents").await;
    let early = until(&mut front, |e| matches!(e, Event::SubagentStopped { agent, .. } if agent.0 == "implementor-1")).await;
    assert!(!lifecycle(&early).contains(&"stopped explore-1".to_string()));
    gated.release(1);
    let rest = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(errors(&rest).is_empty(), "{rest:?}");
    finish(front, handle).await;

    let last = request_text(&orchestrator_requests(&script).pop().unwrap());
    let expected = format!("explore-1 explore ok\n{}\nimplementor-1 implementor ok\n{}", minified(&first), minified(&second));
    assert!(last.contains(&expected), "{last}");
}

#[tokio::test]
async fn use_12_decides_the_unverified_flag() {
    for (answer, flag, stored) in [(Some(true), false, "1"), (Some(false), true, "0"), (None, true, "0")] {
        let env = Env::new();
        // the place the scripted report names
        std::fs::write(env.root.join("a.rs"), "fn a()\n").unwrap();
        configure(&env.home(), "manual", "", None);
        let cards: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = cards.clone();
        let ask: Ask = Arc::new(move |use_, card, _| {
            if use_ != Use::ReturnValid {
                return if use_ == Use::NeedsPlan { choice(0) } else { unsure() };
            }
            seen.lock().unwrap().push(card.text.clone());
            answer.map_or_else(unsure, noul)
        });
        let orchestrator = ScriptedProvider::new(vec![
            spawn_call("s1", vec![agent("explore", "list the parsers"), agent("reviewer", "review it")]),
            text_reply("done"),
        ]);
        let explorer = ScriptedProvider::new(vec![text_reply(&explore_ret("two parsers"))]);
        let reviewer = ScriptedProvider::new(vec![text_reply(&reviewer_ret(true, &[]))]);
        let script = orchestrator.clone();
        let fleet = Fleet::with(vec![
            (Role::Orchestrator, vec![("o", Arc::new(orchestrator) as _)]),
            (Role::Worker, vec![("w", Arc::new(explorer) as _)]),
            (Role::Reviewer, vec![("r", Arc::new(reviewer) as _)]),
        ]);
        let o = open(&env.home(), &env.root, fleet, ask, Approvals::DenyAll, |_| {});
        let (mut front, handle) = (o.front, o.handle);
        started(&mut front).await;
        let events = run_turn(&mut front, "go").await;
        assert!(errors(&events).is_empty(), "{:?}", errors(&events));
        finish(front, handle).await;

        let last = request_text(&orchestrator_requests(&script).pop().unwrap());
        assert_eq!(last.contains("explore-1 explore ok (unverified)"), flag, "{answer:?}: {last}");
        assert_eq!(last.contains("explore-1 explore ok\n"), !flag, "{answer:?}: {last}");
        assert!(last.contains("reviewer-1 reviewer ok\n"), "a reviewer return is not checked against a brief: {last}");
        let cards = cards.lock().unwrap().clone();
        assert_eq!(cards, vec!["brief: list the parsers\nreturn: two parsers".to_string()], "one card, for the explorer");
        let verified = rows(&env.db(), "SELECT agent_id, verified FROM subagent_runs ORDER BY agent_id");
        assert_eq!(verified, vec![vec!["explore-1".to_string(), stored.to_string()], vec!["reviewer-1".to_string(), "NULL".to_string()]]);
    }
}

#[tokio::test]
async fn the_tool_takes_one_to_six_agents_with_known_roles_and_goals() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let seven: Vec<Value> = (0..7).map(|i| agent("explore", &format!("look {i}"))).collect();
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![]),
        spawn_call("s2", seven),
        spawn_call("s3", vec![json!({"role": "wizard", "goal": "x", "context": []})]),
        spawn_call("s4", vec![json!({"role": "explore", "goal": "  ", "context": []})]),
        spawn_call("s5", vec![json!({"role": "explore", "goal": "x", "context": [1]})]),
        text_reply("giving up"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;

    assert!(lifecycle(&events).is_empty(), "nothing started: {events:?}");
    let last = request_text(&orchestrator_requests(&script).pop().unwrap());
    for expected in [
        "`agents` takes 1 to 6 entries, got 0",
        "`agents` takes 1 to 6 entries, got 7",
        "agents[0]: unknown role `wizard`",
        "agents[0]: missing `goal`",
        "agents[0]: `context` must be an array of strings",
    ] {
        assert!(last.contains(expected), "{expected} in {last}");
    }
    assert_eq!(agent_requests(&script).len(), 0);
}

#[tokio::test]
async fn the_brief_a_subagent_receives_is_the_template() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call(
            "s1",
            vec![json!({"role": "worker", "goal": "add the flag", "context": ["src/main.rs"], "write_set": ["src/flag.rs"], "checks": ["cargo check"]})],
        ),
        text_reply(&worker_ret(&["src/flag.rs"], "added")),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let brief = request_text(&agent_requests(&script)[0]);
    let root = teff_store::project::canonical(&env.root).unwrap_or_else(|_| env.root.clone());
    let main = root.join("src/main.rs").display().to_string();
    assert!(brief.starts_with("scope: add the flag\ntouch only: src/flag.rs\n"), "{brief}");
    assert!(brief.contains(&format!("context: {main}\nchecks: cargo check\nreturn: one JSON object with exactly these fields, nothing else, under 1000 tokens: ")), "{brief}");
    assert!(brief.contains("\ndone: when the JSON is your whole reply"));
}

#[tokio::test]
async fn a_task_brief_lists_the_return_fields() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![json!({"role": "worker", "goal": "add the flag", "write_set": ["src/flag.rs"]})]),
        text_reply(&worker_ret(&["src/flag.rs"], "added")),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let brief = request_text(&agent_requests(&script)[0]);
    for field in ["files_changed", "check_output", "summary"] {
        assert!(brief.contains(field), "{field} in {brief}");
    }
}

const DOCS_WRITER: &str = r#"description = "Writes docs"
tools = ["read", "shell"]
exec = ["make docs"]
id_prefix = "d"
"#;

/// Writes the docs-writer and boss agent files and the orchestrator's spawn list.
fn docs_agents(home: &std::path::Path) {
    write_agent(home, "orchestrator.orchestrator.toml", r#"may_spawn = ["explore", "worker", "implementor", "reviewer", "docs-writer", "boss"]"#);
    write_agent(home, "worker.docs-writer.toml", DOCS_WRITER);
    write_agent(home, "orchestrator.boss.toml", "");
}

fn tool_text(req: &teff_provider::ChatRequest) -> (String, String) {
    let spawn = req.tools.iter().find(|t| t.name == "spawn").expect("the orchestrator has spawn");
    (spawn.description.clone(), spawn.schema.to_string())
}

#[tokio::test]
async fn a_named_agent_runs_under_its_entry_and_the_entry_is_stored_with_the_run() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    docs_agents(&env.home());
    let doc = |goal: &str, file: &str| json!({"agent": "docs-writer", "goal": goal, "context": [], "write_set": [file]});
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![doc("write the guide", "docs/guide.md"), doc("write the faq", "docs/faq.md")]),
        text_reply(&worker_ret(&["docs/guide.md"], "written")),
        text_reply(&worker_ret(&["docs/faq.md"], "written")),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    finish(front, handle).await;

    let started_ids: Vec<String> = lifecycle(&events).into_iter().filter(|l| l.starts_with("started ")).collect();
    assert_eq!(started_ids.len(), 2, "{events:?}");
    assert!(started_ids.iter().all(|l| l.starts_with("started docs-writer-")), "a user agent is numbered under its own name: {started_ids:?}");
    let last = request_text(&orchestrator_requests(&script).pop().unwrap());
    assert!(last.contains("docs-writer-1 docs-writer ok") && last.contains("docs-writer-2 docs-writer ok"), "{last}");

    let (description, schema) = tool_text(&orchestrator_requests(&script)[0]);
    assert!(description.contains("docs-writer (Writes docs)"), "{description}");
    assert!(schema.contains("\"agent\"") && schema.contains("docs-writer"), "{schema}");

    let stored = rows(&env.db(), "SELECT contract FROM subagent_runs WHERE agent_id = 'docs-writer-1'");
    let contract: Value = serde_json::from_str(&stored[0][0]).unwrap();
    let resolved = &contract["resolved"];
    assert_eq!((resolved["name"].as_str(), resolved["base"].as_str(), resolved["id_prefix"].as_str()), (Some("docs-writer"), Some("worker"), Some("D")));
    assert_eq!(resolved["access"]["tools"], json!(["read"]), "shell is above the worker ceiling and was dropped");
    assert_eq!(resolved["access"]["exec"], json!(["make docs"]));
}

#[tokio::test]
async fn an_agent_outside_may_spawn_is_refused_by_name_and_by_role() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    write_agent(&env.home(), "orchestrator.orchestrator.toml", "may_spawn = [\"worker\"]\n");
    write_agent(&env.home(), "worker.docs-writer.toml", "");
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![json!({"agent": "docs-writer", "goal": "x", "context": []})]),
        spawn_call("s2", vec![agent("explore", "look")]),
        text_reply("giving up"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;

    assert!(lifecycle(&events).is_empty(), "nothing started: {events:?}");
    assert_eq!(agent_requests(&script).len(), 0);
    let last = request_text(&orchestrator_requests(&script).pop().unwrap());
    assert!(last.contains("agents[0]: `docs-writer` is not in may_spawn of the orchestrator (worker)"), "{last}");
    assert!(last.contains("agents[0]: `explore` is not in may_spawn of the orchestrator (worker)"), "{last}");
    let (description, _) = tool_text(&orchestrator_requests(&script)[0]);
    assert!(description.contains("Agents you may start: worker"), "{description}");
}

#[tokio::test]
async fn a_role_that_disagrees_an_unknown_name_and_an_unspawnable_base_are_errors() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    docs_agents(&env.home());
    let script = ScriptedProvider::new(vec![
        spawn_call("s1", vec![json!({"agent": "docs-writer", "role": "implementor", "goal": "x", "context": []})]),
        spawn_call("s2", vec![json!({"agent": "ghost", "goal": "x", "context": []})]),
        spawn_call("s3", vec![json!({"agent": "boss", "goal": "x", "context": []})]),
        spawn_call("s4", vec![json!({"goal": "x", "context": []})]),
        text_reply("giving up"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;

    assert!(lifecycle(&events).is_empty(), "nothing started: {events:?}");
    let last = request_text(&orchestrator_requests(&script).pop().unwrap());
    for expected in [
        "agents[0]: `role` says implementor but agent `docs-writer` is a worker",
        "agents[0]: unknown agent `ghost`",
        "agents[0]: `boss` has base orchestrator and cannot be spawned",
        "agents[0]: missing `role` or `agent`",
    ] {
        assert!(last.contains(expected), "{expected} in {last}");
    }
}

#[tokio::test]
async fn without_an_agents_table_the_spawn_tool_reads_as_it_always_did() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![text_reply("hello")]);
    let o = open(&env.home(), &env.root, Fleet::single(script.clone()), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    run_turn(&mut front, "hi").await;
    finish(front, handle).await;

    let (description, schema) = tool_text(&orchestrator_requests(&script)[0]);
    assert!(description.contains("Agents you may start: "), "{description}");
    assert!(description.contains("scout (") && description.contains("verifier ("), "{description}");
    assert!(!description.contains("scribe"), "{description}");
    assert!(schema.contains("\"agent\"") && schema.contains("scout"), "{schema}");
    assert!(schema.contains("\"required\":[\"goal\",\"context\"]"), "{schema}");
}
