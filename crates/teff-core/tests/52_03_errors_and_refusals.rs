//! Every error and refusal reaches the screen in the form what, why, next; what the model reads stays as it was.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "../../teff-provider/tests/support/mod.rs"]
mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use loop_common::{FnHook, finish, next_event, started, until};
use serde_json::{Value, json};
use support::{Reply, Server};
use teff_core::hooks::{HookDecision, HookKind, HookReply};
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{ApprovalDecision, Event, FrontEnd, JobOrigin, JobState, Op, Role, ToolStatus};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with, text_reply, tool_reply};
use teff_core::trouble::{self, Trouble};
use teff_provider::catalogue::embedded;
use teff_provider::fallback::ModelKey;
use teff_provider::http::RetryPolicy;
use teff_provider::{
    Capabilities, ChatCompletions, ModelEntry, Part, Provider, ProviderError, ProviderSettings, Registry, Secret, StopReason, StreamEvent, Usage,
    WireFormat,
};

const FAST: RetryPolicy = RetryPolicy { retries: 2, backoff: Duration::from_millis(1) };
const OPEN: &str = "[plan]\nenforce=false\n[permissions]\nmode='manual'\nask=[]\nallow=['shell(*)','write(*)','edit(*)']\n";
const SECRET: &str = "sk-live-7f3a9c2e51b84d6a";

fn pick(windows: &str, unix: &str) -> String {
    (if cfg!(windows) { windows } else { unix }).to_string()
}

fn configure(env: &loop_common::Env, text: &str) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), text).unwrap();
}

// ---------------------------------------------------------------------------------------
// A provider that speaks over a local server, under the catalogue name of a real one.

struct Wire {
    provider: Arc<dyn Provider>,
}

impl Models for Wire {
    fn pick(&self, _role: Role) -> Result<Picked, PickError> {
        Ok(Picked {
            provider: self.provider.clone(),
            key: ModelKey { provider: "deepseek".into(), model: "deepseek-flash".into() },
            entry: ModelEntry {
                id: "deepseek-flash".into(),
                format: WireFormat::ChatCompletions,
                base_url: None,
                context: 100_000,
                max_output: 4096,
                price: None,
                caps: Capabilities { image_input: false, tools: true, parallel_tools: true, reasoning: false, cache_breakpoints: false },
            },
            effort: None,
        })
    }

    fn report(&self, _key: &ModelKey, _err: &ProviderError) {}

    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        None
    }
}

fn adapter(server: &Server, key: &str) -> Arc<dyn Provider> {
    let settings = BTreeMap::from([(
        "deepseek".to_string(),
        ProviderSettings { base_url: Some(server.base.clone()), format: Some(WireFormat::ChatCompletions), ..Default::default() },
    )]);
    let entry = Registry::from_catalogue(embedded(), &settings).unwrap().provider("deepseek").unwrap().clone();
    Arc::new(ChatCompletions::new(entry, Some(Secret::new(key))).unwrap().with_retry(FAST))
}

/// One turn against a server that answers every request with `reply`.
async fn wire_events(reply: Reply, key: &str) -> Vec<Event> {
    let server = Server::start(vec![reply]).await;
    let provider = adapter(&server, key);
    let env = loop_common::Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(Arc::new(Wire { provider }));
    });
    started(&mut front).await;
    let events = loop_common::run_turn(&mut front, "go").await;
    finish(front, handle).await;
    events
}

fn errors(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Error { message } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

fn only_error(events: &[Event]) -> String {
    let all = errors(events);
    assert_eq!(all.len(), 1, "one error, got {all:?} in {events:?}");
    all[0].clone()
}

/// The three parts of an error text, each present.
fn three(message: &str) -> (String, String, String) {
    assert!(!message.to_ascii_lowercase().starts_with("error"), "{message}");
    assert!(!message.contains('\n'), "{message}");
    let Trouble { what, why, next } = trouble::split(message);
    let (why, next) = (why.unwrap_or_default(), next.unwrap_or_default());
    assert!(!what.is_empty() && !why.is_empty() && !next.is_empty(), "what, why and next are all there: {message}");
    (what, why, next)
}

fn json_error(status: u16, message: &str) -> Reply {
    Reply::status(status, &json!({"error": {"message": message}}).to_string())
}

fn chunk(text: &str) -> String {
    let body = json!({"id": "x", "object": "chat.completion.chunk", "created": 1, "model": "m", "choices": [{"index": 0, "delta": {"content": text}, "finish_reason": null}]});
    format!("data: {body}\n\n")
}

fn stream_reply(body: String, drop_after: Option<usize>) -> Reply {
    Reply { status: 200, headers: vec![("content-type".into(), "text/event-stream".into())], body: body.into_bytes(), drop_after }
}

#[tokio::test]
async fn each_provider_error_has_three_parts() {
    let events = wire_events(json_error(401, "Incorrect API key provided"), SECRET).await;
    let (what, why, next) = three(&only_error(&events));
    assert_eq!(what, "DeepSeek refused the key");
    assert!(why.contains("401") && why.contains("not valid"), "{why}");
    assert_eq!(next, "/providers to enter a new one");

    let events = wire_events(Reply::status(500, "{}"), SECRET).await;
    let (what, why, next) = three(&only_error(&events));
    assert_eq!(what, "DeepSeek has a problem");
    assert!(why.contains("500") && why.contains("tried"), "{why}");
    assert_eq!(next, "try again in a minute, or /model to use another model");

    let events = wire_events(json_error(400, "The model does not exist"), SECRET).await;
    let (what, why, next) = three(&only_error(&events));
    assert_eq!(what, "DeepSeek refused the request");
    assert_eq!(why, "It said: \"The model does not exist\"");
    assert_eq!(next, "/model to use another model");

    let events = wire_events(Reply::status(413, "{}"), SECRET).await;
    let (what, _, next) = three(&only_error(&events));
    assert_eq!(what, "The conversation is too long for this model");
    assert!(next.contains("/compact") && next.contains("/new"), "{next}");

    let events = wire_events(stream_reply("data: this is not json\n\n".into(), None), SECRET).await;
    three(&only_error(&events));
}

fn said(events: &[Event]) -> String {
    three(&only_error(events)).1
}

#[tokio::test]
async fn the_servers_sentence_is_kept_short_and_clean() {
    let json = said(&wire_events(json_error(400, "Model nope does not exist"), SECRET).await);
    assert_eq!(json, "It said: \"Model nope does not exist\"");

    let html = "<html><head><title>Gateway closed</title></head><body><h1>Gateway closed</h1>private-body-text</body></html>";
    let html = said(&wire_events(Reply::status(400, html), SECRET).await);
    assert!(html.contains("Gateway closed") && !html.contains('<') && !html.contains("private-body-text"), "{html}");

    let long = said(&wire_events(json_error(400, &"Q".repeat(3000)), SECRET).await);
    assert_eq!(long.matches('Q').count(), 200, "the first 200 characters, no more");

    let dirty = said(&wire_events(json_error(400, "\u{1b}[31mred\u{1b}[0m\nsecond line"), SECRET).await);
    assert!(dirty.contains("red") && !dirty.chars().any(char::is_control), "{dirty:?}");
}

#[tokio::test]
async fn a_key_is_never_shown() {
    let body = format!("{{\"error\":{{\"message\":\"Incorrect API key provided: {SECRET}\"}}}}");
    for status in [401, 400, 500] {
        let events = wire_events(Reply::status(status, &body), SECRET).await;
        let text = format!("{events:?}");
        assert!(!text.contains(SECRET) && !text.contains("7f3a9c2e51b8"), "status {status}: {text}");
        three(&only_error(&events));
    }
}

#[tokio::test]
async fn broken_stream_keeps_the_text() {
    let first = chunk("The text that arrived");
    let cut = first.len() + 20;
    let events = wire_events(stream_reply(format!("{first}{}", chunk(" and the rest")), Some(cut)), SECRET).await;
    let shown: String = events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(shown.contains("The text that arrived"), "{events:?}");
    let (what, why, next) = three(&only_error(&events));
    assert_eq!(what, "The connection broke while the answer came in");
    assert!(why.contains("arrived") && why.contains("tried"), "{why}");
    assert_eq!(next, "check the network, then send \"go on\"");
}

// ---------------------------------------------------------------------------------------
// Tool calls through a session.

/// What the model was sent back for each call of the last request.
fn results_sent(script: &ScriptedProvider) -> Vec<(String, bool)> {
    script
        .requests()
        .last()
        .expect("a second request")
        .messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            Part::ToolResult { content, is_error, .. } => Some((content.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

fn denied(events: &[Event]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Denied { action, reason } => Some((action.clone(), reason.clone())),
            _ => None,
        })
        .collect()
}

fn tails(events: &[Event]) -> Vec<(String, String)> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::ToolTail { call, text } => Some((call.0.clone(), text.clone())),
            _ => None,
        })
        .collect()
}

/// One turn; every question for approval is answered with `allow`. `kill` stops the first running agent job.
async fn turn(front: &mut FrontEnd, text: &str, allow: bool, kill: bool) -> Vec<Event> {
    loop_common::prompt(front, text).await;
    let mut out = Vec::new();
    let mut killed = false;
    loop {
        let event = next_event(front).await;
        match &event {
            Event::ApprovalRequested { request, .. } => {
                let decision = if allow { ApprovalDecision::AllowOnce } else { ApprovalDecision::Deny };
                loop_common::approve(front, request, decision).await;
            }
            Event::Job { job } if kill && !killed && job.state == JobState::Running && matches!(job.origin, JobOrigin::Agent(_)) => {
                killed = true;
                front.ops.send(Op::JobKill { job: job.id }).await.unwrap();
            }
            _ => {}
        }
        let ended = matches!(event, Event::TurnEnded { .. });
        out.push(event);
        if ended {
            return out;
        }
    }
}

struct Called {
    events: Vec<Event>,
    script: ScriptedProvider,
}

/// A session whose model makes `calls` and then answers.
async fn call(env: &loop_common::Env, approvals: Approvals, allow: bool, prompt: &str, calls: &[(&str, &str, Value)], hook: Option<Arc<FnHook>>) -> Called {
    let script = ScriptedProvider::new(vec![tool_reply("", calls), text_reply("done")]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), approvals, move |b| {
        if let Some(hook) = hook {
            b.hook(hook);
        }
    });
    started(&mut front).await;
    let events = turn(&mut front, prompt, allow, false).await;
    finish(front, handle).await;
    Called { events, script }
}

async fn shell_run(command: &str, timeout_ms: Option<u64>, kill: bool) -> Called {
    let env = loop_common::Env::new();
    configure(&env, OPEN);
    let mut input = json!({ "command": command });
    if let Some(ms) = timeout_ms {
        input["timeout_ms"] = json!(ms);
    }
    let script = ScriptedProvider::new(vec![tool_reply("", &[("c1", "shell", input)]), text_reply("done")]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
    started(&mut front).await;
    let events = turn(&mut front, "run it", true, kill).await;
    finish(front, handle).await;
    Called { events, script }
}

/// Eight rows of 200 characters, each starting with its number, then exit 1.
fn failing() -> String {
    pick(
        "1..8 | ForEach-Object { \"$_\" + (\"0\" * 199) }; exit 1",
        "i=1; while [ $i -le 8 ]; do printf \"%s%0199d\\n\" $i 0; i=$((i+1)); done; exit 1",
    )
}

#[tokio::test]
async fn time_limit_names_both_ways() {
    let command = pick("Start-Sleep -Seconds 30", "sleep 30");
    let run = shell_run(&command, Some(1000), false).await;
    let message = only_error(&run.events);
    let (what, why, next) = three(&message);
    assert!(what.starts_with("Stopped after") && what.contains(&command), "{what}");
    assert!(why.starts_with("A command may run for"), "{why}");
    assert!(next.contains('&'), "{next}");
    let lower = message.to_ascii_lowercase();
    assert!(lower.contains("timeout_ms") || lower.contains("longer"), "a longer limit is named: {message}");
    let sent = results_sent(&run.script);
    assert!(sent.len() == 1 && sent[0].0.starts_with("timed out after 1 s"), "{sent:?}");
}

#[tokio::test]
async fn unknown_tool_is_seen() {
    let env = loop_common::Env::new();
    let run = call(&env, Approvals::Interactive, true, "go", &[("c1", "nope", json!({}))], None).await;
    let seen = denied(&run.events);
    assert_eq!(seen.len(), 1, "{:?}", run.events);
    assert!(seen[0].0.contains("nope") && !seen[0].1.is_empty(), "{seen:?}");
    assert_eq!(results_sent(&run.script), [("unknown tool `nope`; next: call one of the tools you were given".to_string(), true)]);
}

#[tokio::test]
async fn plan_first_is_seen() {
    let env = loop_common::Env::new();
    let run = call(&env, Approvals::Interactive, true, "change a.txt", &[("w", "write", json!({"path": "a.txt", "content": "blocked"}))], None).await;
    let seen = denied(&run.events);
    assert_eq!(seen.len(), 1, "{:?}", run.events);
    assert!(seen[0].0.contains("a.txt"), "{seen:?}");
    assert!(seen[0].1.to_ascii_lowercase().contains("plan"), "{seen:?}");
    assert!(!env.root.join("a.txt").exists());
}

#[tokio::test]
async fn who_said_no() {
    let write = [("w", "write", json!({"path": "a.txt", "content": "x"}))];
    let reason = |run: &Called| {
        let seen = denied(&run.events);
        assert_eq!(seen.len(), 1, "{:?}", run.events);
        seen[0].1.clone()
    };

    let env = loop_common::Env::new();
    configure(&env, "[permissions]\ndeny = [\"shell(rm *)\"]\n[plan]\nenforce=false\n");
    let by_rule = call(&env, Approvals::DenyAll, false, "go", &[("r", "shell", json!({"command": "rm gone.txt"}))], None).await;
    assert!(reason(&by_rule).contains("shell(rm *)"), "the rule is named: {:?}", by_rule.events);

    let env = loop_common::Env::new();
    configure(&env, "[plan]\nenforce=false\n");
    let by_user = call(&env, Approvals::Interactive, false, "go", &write, None).await;
    assert!(reason(&by_user).contains("You said no"), "{:?}", by_user.events);

    let env = loop_common::Env::new();
    let hook = FnHook::new("audit-hook", &[HookKind::PreTool], |_| HookReply { decision: Some(HookDecision::Deny), reason: None, ..HookReply::default() });
    let by_hook = call(&env, Approvals::Interactive, true, "go", &[("h", "read", json!({"path": "a.txt"}))], Some(hook)).await;
    assert!(reason(&by_hook).contains("audit-hook"), "the hook is named: {:?}", by_hook.events);

    let env = loop_common::Env::new();
    configure(&env, "[plan]\nenforce=false\n");
    let nobody = call(&env, Approvals::DenyAll, false, "go", &write, None).await;
    assert!(reason(&nobody).to_ascii_lowercase().contains("no one"), "{:?}", nobody.events);
}

#[tokio::test]
async fn failed_command_sends_its_last_rows() {
    let run = shell_run(&failing(), None, false).await;
    let sent = tails(&run.events);
    assert_eq!(sent.len(), 1, "{:?}", run.events);
    assert_eq!(sent[0].0, "c1");
    let rows: Vec<&str> = sent[0].1.lines().map(|l| l.trim_end_matches('\r')).filter(|l| !l.is_empty()).collect();
    assert_eq!(rows.len(), 5, "the last 5 rows: {rows:?}");
    for (row, number) in rows.iter().zip('4'..='8') {
        assert!(row.starts_with(number) && row.chars().count() == 200, "{row}");
    }
    let at = run.events.iter().position(|e| matches!(e, Event::ToolTail { .. })).unwrap();
    assert!(matches!(&run.events[at + 1], Event::ToolFinished { call, status: ToolStatus::Failed, .. } if call.0 == "c1"), "{:?}", run.events);
}

#[tokio::test]
async fn no_rows_for_success_hidden_or_stopped() {
    let failed = shell_run(&failing(), None, false).await;
    assert_eq!(tails(&failed.events).len(), 1, "a failed command does send its rows");

    let worked = shell_run("echo fine", None, false).await;
    assert!(tails(&worked.events).is_empty(), "{:?}", worked.events);

    let stopped = shell_run(&pick("Start-Sleep -Seconds 30", "sleep 30"), None, true).await;
    assert!(stopped.events.iter().any(|e| matches!(e, Event::ToolFinished { status: ToolStatus::Failed, .. })), "{:?}", stopped.events);
    assert!(tails(&stopped.events).is_empty(), "{:?}", stopped.events);

    let env = loop_common::Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    started(&mut front).await;
    front.ops.send(Op::SlashCommand { name: "shell".into(), args: "!exit 3".into() }).await.unwrap();
    let hidden = until(&mut front, |e| matches!(e, Event::Text { done: true, .. } | Event::Error { .. })).await;
    finish(front, handle).await;
    assert!(tails(&hidden).is_empty(), "{hidden:?}");
}

fn reply_without_text() -> Vec<StreamEvent> {
    vec![
        StreamEvent::Usage(teff_core::testing::usage()),
        StreamEvent::Done { stop: StopReason::EndTurn, model_served: Some("scripted-1".into()) },
    ]
}

#[tokio::test]
async fn empty_answer_is_one_error() {
    let env = loop_common::Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![reply_without_text()]), Approvals::Interactive, |_| {});
    started(&mut front).await;
    let events = loop_common::run_turn(&mut front, "hello").await;
    finish(front, handle).await;
    let (what, why, next) = three(&only_error(&events));
    assert_eq!(what, "The model sent an empty answer");
    assert_eq!(why, "It ended without text and without a tool.");
    assert_eq!(next, "send the message again, or /model to use another one");
}

#[tokio::test]
async fn unknown_window_is_minus_one() {
    let env = loop_common::Env::new();
    let script = ScriptedProvider::new(vec![text_reply("first"), text_reply("second")]);
    let models = script.clone();
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.models(Arc::new(StaticModels::new(Arc::new(models)).with_window(0)));
    });
    started(&mut front).await;
    let mut events = loop_common::run_turn(&mut front, "one").await;
    events.extend(loop_common::run_turn(&mut front, "two").await);
    finish(front, handle).await;
    let used: Vec<f32> = events
        .iter()
        .filter_map(|e| match e {
            Event::Usage { context_used, .. } => Some(*context_used),
            _ => None,
        })
        .collect();
    assert_eq!(used, [-1.0, -1.0], "{events:?}");
    let compacted = events.iter().any(|e| matches!(e, Event::Status { verb, .. } if verb == "compacted"));
    assert!(!compacted, "compaction never starts by itself: {events:?}");
}

/// The lines in `new` that `old` lacks, and the other way round.
fn counted(old: &str, new: &str) -> (usize, usize) {
    let (o, n): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    (n.iter().filter(|l| !o.contains(l)).count(), o.iter().filter(|l| !n.contains(l)).count())
}

#[tokio::test]
async fn one_count_per_edit() {
    let env = loop_common::Env::new();
    configure(&env, OPEN);
    std::fs::write(env.root.join("a.txt"), "one\ntwo\nthree\n").unwrap();
    std::fs::write(env.root.join("c.txt"), "one\ntwo\n").unwrap();
    let calls = [
        ("e1", "edit", json!({"path": "a.txt", "old": "two", "new": "2a\n2b"})),
        ("w1", "write", json!({"path": "b.txt", "content": "x\ny\n"})),
        ("e2", "edit", json!({"path": "c.txt", "old": "two", "new": "two\none"})),
    ];
    let run = call(&env, Approvals::Interactive, true, "go", &calls, None).await;
    let summary = |id: &str| {
        run.events
            .iter()
            .find_map(|e| match e {
                Event::ToolFinished { call, summary, .. } if call.0 == id => Some(summary.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no ToolFinished for {id}: {:?}", run.events))
    };
    assert_eq!(summary("e1").as_deref(), Some("a.txt"));
    assert_eq!(summary("w1").as_deref(), Some("b.txt"));
    let (old, new) = run
        .events
        .iter()
        .find_map(|e| match e {
            Event::Diff { path, old, new } if path.ends_with("a.txt") => Some((old.clone(), new.clone())),
            _ => None,
        })
        .expect("the diff of a.txt");
    let (added, removed) = counted(&old, &new);
    let sent = results_sent(&run.script);
    assert!(sent[0].0.contains(&format!("(+{added} -{removed} lines)")), "{sent:?}");
    assert!(sent.iter().any(|s| s.0.contains("c.txt (+1 -0 lines)")), "a line that was there before counts too: {sent:?}");
}

#[tokio::test]
async fn git_without_a_commit() {
    let env = loop_common::Env::new();
    match std::process::Command::new("git").arg("-C").arg(&env.root).args(["init", "-b", "main"]).output() {
        Ok(out) if out.status.success() => {}
        _ => return,
    }
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    started(&mut front).await;
    front.ops.send(Op::SlashCommand { name: "git".into(), args: String::new() }).await.unwrap();
    let events = until(&mut front, |e| matches!(e, Event::Error { .. } | Event::Text { done: true, .. })).await;
    finish(front, handle).await;
    let message = only_error(&events);
    assert!(!message.contains("fatal:"), "{message}");
    let split = trouble::split(&message);
    assert_eq!(split.what, "This repository has no commit yet");
    assert!(split.next.is_some_and(|n| !n.is_empty()), "{message}");
}

#[tokio::test]
async fn what_the_model_reads_is_unchanged() {
    let env = loop_common::Env::new();
    let one = |name: &'static str, input: Value| (name, input);
    let (unknown, bad_input) = (one("x", json!({})), one("read", json!("not an object")));

    let got = call(&env, Approvals::Interactive, true, "go", &[("c1", unknown.0, unknown.1)], None).await;
    assert_eq!(results_sent(&got.script), [("unknown tool `x`; next: call one of the tools you were given".to_string(), true)]);

    let got = call(&env, Approvals::Interactive, true, "go", &[("c1", bad_input.0, bad_input.1)], None).await;
    assert_eq!(results_sent(&got.script), [("tool input must be a JSON object; next: pass the arguments as one JSON object".to_string(), true)]);

    let hook = |reason: Option<&str>| {
        let reason = reason.map(str::to_string);
        FnHook::new("deny", &[HookKind::PreTool], move |_| HookReply { decision: Some(HookDecision::Deny), reason: reason.clone(), ..HookReply::default() })
    };
    let read = [("c1", "read", json!({"path": "a.txt"}))];
    let got = call(&env, Approvals::Interactive, true, "go", &read, Some(hook(None))).await;
    assert_eq!(results_sent(&got.script), [("denied: denied by a hook; next: change the action the hook named, or ask the user".to_string(), true)]);
    let got = call(&env, Approvals::Interactive, true, "go", &read, Some(hook(Some("no reads today")))).await;
    assert_eq!(results_sent(&got.script), [("denied: no reads today; next: change the action the hook named, or ask the user".to_string(), true)]);

    let write = [("c1", "write", json!({"path": "a.txt", "content": "x"}))];
    let got = call(&env, Approvals::Interactive, true, "change a.txt", &write, None).await;
    let sent = results_sent(&got.script);
    assert!(sent.len() == 1 && sent[0].1, "{sent:?}");
    assert!(sent[0].0.starts_with("gate: plan first: this turn needs a plan before write a.txt. Call plan with ") && sent[0].0.ends_with(", then retry."), "{}", sent[0].0);

    let env = loop_common::Env::new();
    configure(&env, "[plan]\nenforce=false\n");
    let got = call(&env, Approvals::DenyAll, false, "go", &write, None).await;
    assert_eq!(results_sent(&got.script), [("denied: no one to approve (headless)".to_string(), true)]);
}
