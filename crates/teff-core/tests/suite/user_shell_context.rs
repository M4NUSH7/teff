//! `!` output in the next turn's block 6 only: once, at most three records, capped, never in the history.

use crate::loop_common;

use loop_common::*;
use teff_core::overrides::OverrideGate;
use teff_core::protocol::{Event, FrontEnd, Op, TextKind};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};
use teff_provider::{ChatRequest, Part};

const HEADING: &str = "User ran in the shell (not by you):";

/// A shell line that prints `n` numbered lines in both shells.
fn lines_cmd(n: usize) -> String {
    if cfg!(windows) {
        format!("1..{n} | ForEach-Object {{ \"line $_ padded out text\" }}")
    } else {
        format!("i=0; while [ $i -lt {n} ]; do echo \"line $i padded out text\"; i=$((i+1)); done")
    }
}

async fn shell(front: &mut FrontEnd, args: &str) {
    front
        .ops
        .send(Op::SlashCommand {
            name: "shell".into(),
            args: args.into(),
        })
        .await
        .unwrap();
    until(front, |e| matches!(e, Event::Text { kind: TextKind::Shell, done: true, .. } | Event::Error { .. })).await;
}

fn text_of(part: &Part) -> &str {
    match part {
        Part::Text(t) => t,
        _ => "",
    }
}

/// The dynamic message the request ends with, and every message before it.
fn split(request: &ChatRequest) -> (String, String) {
    let (last, history) = request.messages.split_last().expect("messages");
    let last = last.parts.iter().map(text_of).collect::<Vec<_>>().join("\n");
    (last, format!("{history:?}"))
}

fn without_plan(env: &Env, extra: &str) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), format!("[local]\n[plan]\nenforce = false\n{extra}")).unwrap();
}

fn opened(env: &Env, replies: usize) -> (FrontEnd, teff_core::session::SessionHandle, ScriptedProvider) {
    let provider = ScriptedProvider::new((0..replies).map(|_| text_reply("ok")).collect());
    let (front, handle) = engine_with(&env.root, provider.clone(), Approvals::Interactive, |_| {});
    (front, handle, provider)
}

#[tokio::test]
async fn the_next_turn_sees_the_run_once_and_four_runs_show_the_latest_three_oldest_first() {
    let env = Env::new();
    without_plan(&env, "");
    let (mut front, handle, provider) = opened(&env, 3);
    started(&mut front).await;

    shell(&mut front, "echo zq7marker").await;
    run_turn(&mut front, "hello").await;
    run_turn(&mut front, "and again").await;
    for n in 1..=4 {
        shell(&mut front, &format!("echo run-{n}")).await;
    }
    run_turn(&mut front, "third").await;
    finish(front, handle).await;

    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    let (dynamic, _) = split(&requests[0]);
    assert!(dynamic.contains(HEADING), "{dynamic}");
    assert!(dynamic.contains("$ echo zq7marker") && dynamic.contains("exit 0"), "{dynamic}");
    assert!(dynamic.lines().any(|l| l.trim() == "zq7marker"), "{dynamic}");
    let (dynamic, _) = split(&requests[1]);
    assert!(!dynamic.contains(HEADING) && !dynamic.contains("zq7marker"), "gone after one turn: {dynamic}");

    let (dynamic, _) = split(&requests[2]);
    let at = |needle: &str| dynamic.find(needle).unwrap_or_else(|| panic!("{needle} missing: {dynamic}"));
    assert!(!dynamic.contains("run-1"), "only three: {dynamic}");
    assert!(at("$ echo run-2") < at("$ echo run-3") && at("$ echo run-3") < at("$ echo run-4"), "{dynamic}");
}

#[tokio::test]
async fn a_long_result_renders_at_most_1500_characters() {
    let env = Env::new();
    without_plan(&env, "");
    let (mut front, handle, provider) = opened(&env, 1);
    started(&mut front).await;
    shell(&mut front, &lines_cmd(300)).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;

    let (dynamic, _) = split(&provider.requests()[0]);
    let shown = dynamic.split_once("exit 0\n").map(|(_, rest)| rest).expect(&dynamic);
    let output = shown.split("\n\n").next().unwrap();
    assert!(!output.is_empty() && output.chars().count() <= 1500, "{}", output.chars().count());
}

#[tokio::test]
async fn the_output_is_not_in_messages_or_the_history() {
    let env = Env::new();
    without_plan(&env, "");
    let (mut front, handle, provider) = opened(&env, 2);
    let (session, _) = started(&mut front).await;
    shell(&mut front, "echo zq7marker").await;
    run_turn(&mut front, "hello").await;
    run_turn(&mut front, "again").await;
    finish(front, handle).await;

    for (i, request) in provider.requests().iter().enumerate() {
        let (_, history) = split(request);
        assert!(!history.contains("zq7marker") && !history.contains(HEADING), "request {i}: {history}");
    }
    let stored = format!("{:?}", read_session(&env.db(), &session));
    assert!(!stored.contains("zq7marker") && !stored.contains(HEADING), "{stored}");
}

type FactRow = (Option<i64>, Option<i64>, Option<i64>, String);

fn fact_rows(env: &Env) -> Vec<FactRow> {
    env.db()
        .read(|c| {
            let mut q = c.prepare(
                "SELECT exit_code, bytes_before, bytes_after, json_extract(detail, '$.refused')
                 FROM turn_facts WHERE tool = 'user_shell' AND kind = 'tool' ORDER BY seq",
            )?;
            let rows = q.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, Option<i64>>(3)?.unwrap_or(-1).to_string()))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

#[tokio::test]
async fn a_fact_per_run_and_a_refused_run_has_no_context_entry_and_no_user_text() {
    let env = Env::new();
    without_plan(&env, "[permissions]\ndeny = [\"shell(echo nope*)\"]\n");
    let slot: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<OverrideGate>>>> = Default::default();
    let into = slot.clone();
    let provider = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_with(&env.root, provider.clone(), Approvals::Interactive, move |b| {
        *into.lock().unwrap() = b.get::<OverrideGate>();
    });
    let (session, _) = started(&mut front).await;

    shell(&mut front, "echo fine").await;
    shell(&mut front, "exit 3").await;
    shell(&mut front, "echo nope here").await;
    let gate = slot.lock().unwrap().clone().expect("the override gate is installed");
    assert!(gate.log().current_turn(Some(&session.0)).is_empty(), "a ! line is not a prompt");
    run_turn(&mut front, "go").await;
    finish(front, handle).await;

    let rows = fact_rows(&env);
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert_eq!((rows[0].0, rows[0].3.as_str()), (Some(0), "0"), "{rows:?}");
    assert!(rows[0].1.is_some() && rows[0].2.is_some(), "{rows:?}");
    assert_eq!((rows[1].0, rows[1].3.as_str()), (Some(3), "0"), "{rows:?}");
    assert_eq!((rows[2].0, rows[2].3.as_str()), (None, "1"), "refused: {rows:?}");

    let (dynamic, _) = split(&provider.requests()[0]);
    assert!(dynamic.contains("$ echo fine") && dynamic.contains("$ exit 3"), "{dynamic}");
    assert!(!dynamic.contains("nope"), "a refused run is not in the context: {dynamic}");
}
