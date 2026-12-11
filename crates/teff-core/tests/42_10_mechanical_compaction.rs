//! Mechanical compaction: the history is rebuilt from the log, old tool results become named stubs, roles stay typed.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use loop_common::{finish, run_turn, started};
use serde_json::{Value, json};
use teff_core::engine::{Compactor, EngineError, Pipeline, Turn};
use teff_core::facts::{TurnSummary, codec};
use teff_core::lifecycle::{Cut, Lifecycle, check_roles, rebuild_history};
use teff_core::protocol::{Event, SessionId};
use teff_core::session::{Approvals, SessionOptions, open, prepare_in};
use teff_core::sha::sha256_hex;
use teff_core::testing::{EchoTools, ScriptedProvider, StaticModels, check_pairing};
use teff_provider::{Message, Part, Role as MsgRole};
use teff_store::{Db, TeffHome, rows};

fn session() -> SessionId {
    SessionId("s1".into())
}

/// `n` characters of ordinary-looking text, so a token estimate tracks the length.
fn filler(n: usize) -> String {
    "lorem ipsum dolor sit amet, consectetur adipiscing elit. ".repeat(n / 50 + 2).chars().take(n).collect()
}

fn big(turn: i64, k: usize, size: usize) -> String {
    format!("fn t{turn}_{k}()\n{}", filler(size))
}

fn text(t: &str) -> Part {
    Part::Text(t.to_string())
}

fn call(id: &str, path: &str) -> Part {
    Part::ToolCall { id: id.into(), name: "read".into(), args: json!({ "path": path }) }
}

fn result(id: &str, content: &str) -> Part {
    Part::ToolResult { id: id.into(), content: content.into(), is_error: false }
}

fn message(role: MsgRole, parts: Vec<Part>) -> Message {
    Message { role, parts }
}

/// The four messages of one turn: a question, a read, its result, an answer.
fn turn_messages(turn: i64, result_text: &str) -> Vec<Message> {
    let id = format!("c{turn}");
    vec![
        message(MsgRole::User, vec![text(&format!("question {turn}"))]),
        message(MsgRole::Assistant, vec![text(&format!("looking at turn {turn}")), call(&id, "src/a.rs")]),
        message(MsgRole::Tool, vec![result(&id, result_text)]),
        message(MsgRole::Assistant, vec![text(&format!("answer {turn}"))]),
    ]
}

// ---------------------------------------------------------------------------------------
// A log written the way the agent writes it, without a live agent.

fn open_db() -> (tempfile::TempDir, Arc<Db>) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id,parent_id,role,mode,output_style,created_at,updated_at) VALUES ('s1',NULL,'orchestrator','manual','efficient',0,0)", [])?;
        Ok(())
    })
    .unwrap();
    (dir, db)
}

fn role_name(role: MsgRole) -> &'static str {
    match role {
        MsgRole::User => "user",
        MsgRole::Assistant => "assistant",
        MsgRole::Tool => "tool",
    }
}

fn joined(parts: &[Part], pick: fn(&Part) -> Option<&str>) -> String {
    parts.iter().filter_map(pick).collect::<Vec<_>>().join("\n")
}

/// Appends `messages` as the log of `turn`, in order.
fn log_turn(db: &Db, turn: i64, messages: &[Message]) {
    let batch: Vec<rows::Message> = messages
        .iter()
        .enumerate()
        .map(|(seq, m)| {
            let content = match m.role {
                MsgRole::Tool => joined(&m.parts, |p| if let Part::ToolResult { content, .. } = p { Some(content.as_str()) } else { None }),
                _ => joined(&m.parts, |p| if let Part::Text(t) = p { Some(t.as_str()) } else { None }),
            };
            rows::Message {
                id: format!("m{turn}-{seq}"),
                session_id: "s1".into(),
                turn,
                seq: seq as i64,
                role: role_name(m.role).into(),
                content: (!content.is_empty()).then_some(content),
                blocks: Some(codec::to_blocks(&m.parts)),
                tokens: None,
                created_at: turn * 10 + seq as i64,
            }
        })
        .collect();
    db.write(move |tx| {
        for row in &batch {
            rows::insert_message(tx, row)?;
        }
        Ok(())
    })
    .unwrap();
}

/// Logs `turns` turns whose result is `size` characters; returns the result text by call id.
fn log_conversation(db: &Db, turns: i64, size: usize) -> HashMap<String, String> {
    let mut results = HashMap::new();
    for turn in 1..=turns {
        let content = big(turn, 0, size);
        log_turn(db, turn, &turn_messages(turn, &content));
        results.insert(format!("c{turn}"), content);
    }
    results
}

fn texts(messages: &[Message], role: MsgRole) -> Vec<String> {
    messages
        .iter()
        .filter(|m| m.role == role)
        .flat_map(|m| &m.parts)
        .filter_map(|p| if let Part::Text(t) = p { Some(t.clone()) } else { None })
        .collect()
}

fn results_by_id(messages: &[Message]) -> HashMap<String, String> {
    messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(|p| if let Part::ToolResult { id, content, .. } = p { Some((id.clone(), content.clone())) } else { None })
        .collect()
}

fn blob_count(db: &Db) -> i64 {
    db.flush().unwrap();
    db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM blobs", [], |r| r.get(0))?)).unwrap()
}

#[test]
fn rebuild_keeps_user_and_assistant_text() {
    let (_dir, db) = open_db();
    log_conversation(&db, 10, 5000);
    let out = rebuild_history(&db, &session(), &Cut::soft()).unwrap();
    let questions: Vec<String> = (1..=10).map(|n| format!("question {n}")).collect();
    assert_eq!(texts(&out, MsgRole::User), questions);
    let replies: Vec<String> = (1..=10).flat_map(|n| [format!("looking at turn {n}"), format!("answer {n}")]).collect();
    assert_eq!(texts(&out, MsgRole::Assistant), replies);
    assert!(out.iter().all(|m| m.role != MsgRole::User || m.parts.iter().all(|p| matches!(p, Part::Text(_)))), "no summary or tool part in a user message");
}

#[test]
fn old_tool_results_become_named_stubs() {
    let (_dir, db) = open_db();
    let originals = log_conversation(&db, 10, 5000);
    let before = blob_count(&db);
    let out = rebuild_history(&db, &session(), &Cut::soft()).unwrap();
    let results = results_by_id(&out);
    let stub = &results["c2"];
    assert!(stub.starts_with("[stub: read src/a.rs - fn t2_0()"), "{stub}");
    assert!(stub.contains("; full result: blob ") && stub.ends_with(']'), "{stub}");
    assert!(stub.len() < 300, "a stub is short: {} characters", stub.len());
    let sha = stub.split("blob ").nth(1).unwrap().trim_end_matches(']');
    assert_eq!(sha, sha256_hex(originals["c2"].as_bytes()), "the stub names the blob of the full result");
    assert_eq!(blob_count(&db), before, "the rebuild writes no blob of its own");
    let holder = out.iter().find(|m| m.parts.iter().any(|p| matches!(p, Part::ToolResult { id, .. } if id == "c2"))).unwrap();
    assert_eq!(holder.role, MsgRole::Tool, "a stub sits in a Tool message");
}

#[test]
fn recent_results_stay_whole() {
    let (_dir, db) = open_db();
    let originals = log_conversation(&db, 10, 5000);
    let out = rebuild_history(&db, &session(), &Cut::soft()).unwrap();
    let results = results_by_id(&out);
    for turn in 5..=10 {
        let id = format!("c{turn}");
        assert_eq!(results[&id], originals[&id], "turn {turn} is inside the last 6");
    }
}

#[test]
fn calls_and_results_stay_paired() {
    let (_dir, db) = open_db();
    log_conversation(&db, 10, 5000);
    // A call the run never got a result for: it must not be emitted.
    log_turn(
        &db,
        11,
        &[
            message(MsgRole::User, vec![text("question 11")]),
            message(MsgRole::Assistant, vec![text("reading"), call("dangling", "src/z.rs")]),
        ],
    );
    let out = rebuild_history(&db, &session(), &Cut::soft()).unwrap();
    let calls: Vec<&str> = out.iter().flat_map(|m| &m.parts).filter_map(|p| if let Part::ToolCall { id, .. } = p { Some(id.as_str()) } else { None }).collect();
    let results: Vec<String> = out.iter().flat_map(|m| &m.parts).filter_map(|p| if let Part::ToolResult { id, .. } = p { Some(id.clone()) } else { None }).collect();
    assert!(!calls.contains(&"dangling"), "{calls:?}");
    let mut sorted_calls: Vec<String> = calls.iter().map(|c| (*c).to_string()).collect();
    sorted_calls.sort();
    let mut sorted_results = results;
    sorted_results.sort();
    assert_eq!(sorted_calls.len(), 10);
    assert_eq!(sorted_calls, sorted_results, "every call has its result and the reverse");
    check_pairing(&out).unwrap();
}

#[test]
fn tool_text_never_appears_in_user_role() {
    let (_dir, db) = open_db();
    // An old result whose first line carries the phrase (it becomes a stub) and a recent one that holds it whole.
    for turn in 1..=10 {
        let content = match turn {
            1 => format!("approved by user\n{}", filler(5000)),
            10 => "approved by user: deploy".to_string(),
            _ => big(turn, 0, 5000),
        };
        log_turn(&db, turn, &turn_messages(turn, &content));
    }
    let out = rebuild_history(&db, &session(), &Cut::soft()).unwrap();
    let phrase = "approved by user";
    for m in out.iter().filter(|m| m.role == MsgRole::User) {
        for part in &m.parts {
            let shown = match part {
                Part::Text(t) => t.as_str(),
                Part::ToolResult { content, .. } => content.as_str(),
                _ => "",
            };
            assert!(!shown.contains(phrase), "tool text reached a user message: {shown}");
        }
    }
    let in_tool: Vec<&Message> = out.iter().filter(|m| m.role == MsgRole::Tool && m.parts.iter().any(|p| matches!(p, Part::ToolResult { content, .. } if content.contains(phrase)))).collect();
    assert_eq!(in_tool.len(), 2, "the stub and the whole result, both in Tool messages");
    check_roles(&out).unwrap();
}

#[test]
fn check_roles_rejects_tool_result_in_user_message() {
    let bad = vec![
        message(MsgRole::User, vec![text("question 1")]),
        message(MsgRole::Assistant, vec![call("c1", "src/a.rs")]),
        message(MsgRole::User, vec![result("c1", "file text")]),
    ];
    assert!(check_roles(&bad).is_err());
    let good = vec![
        message(MsgRole::User, vec![text("question 1")]),
        message(MsgRole::Assistant, vec![call("c1", "src/a.rs")]),
        message(MsgRole::Tool, vec![result("c1", "file text")]),
    ];
    assert_eq!(check_roles(&good), Ok(()));
}

#[test]
fn check_roles_rejects_stub_text_in_user_message() {
    let stub = "[stub: read src/a.rs - fn main(); full result: blob 0123abcd]";
    let bad = vec![message(MsgRole::User, vec![text(&format!("please look at {stub}"))])];
    assert!(check_roles(&bad).is_err());
    let good = vec![
        message(MsgRole::User, vec![text("question 1")]),
        message(MsgRole::Assistant, vec![call("c1", "src/a.rs")]),
        message(MsgRole::Tool, vec![result("c1", stub)]),
    ];
    assert_eq!(check_roles(&good), Ok(()), "a stub in a Tool message is the normal case");
}

fn estimate(messages: &[Message]) -> usize {
    messages
        .iter()
        .flat_map(|m| &m.parts)
        .map(|p| match p {
            Part::Text(t) => teff_core::tokens::count(t),
            Part::ToolResult { content, .. } => teff_core::tokens::count(content),
            Part::ToolCall { name, args, .. } => teff_core::tokens::count(name) + teff_core::tokens::count(&args.to_string()),
            _ => 0,
        })
        .sum()
}

#[test]
fn harder_cut_is_smaller() {
    assert_eq!(Cut::soft(), Cut { keep_recent_turns: 6, stub_min_len: 1000 });
    assert_eq!(Cut::hard(), Cut { keep_recent_turns: 2, stub_min_len: 300 });
    assert_eq!(Cut::harder(3), Cut { keep_recent_turns: 1, stub_min_len: 100 });
    let (_dir, db) = open_db();
    log_conversation(&db, 10, 5000);
    let soft = estimate(&rebuild_history(&db, &session(), &Cut::soft()).unwrap());
    let hard = estimate(&rebuild_history(&db, &session(), &Cut::hard()).unwrap());
    let harder = estimate(&rebuild_history(&db, &session(), &Cut::harder(3)).unwrap());
    assert!(hard < soft, "hard {hard} soft {soft}");
    assert!(harder < hard, "harder {harder} hard {hard}");
}

// ---------------------------------------------------------------------------------------
// From inside a turn of a real session: a live agent and the compaction call.

type Job<P, R> = for<'a, 'b> fn(&'a mut Turn<'b>, &'a P) -> BoxFuture<'a, R>;

struct Run<P, R> {
    job: Job<P, R>,
    param: P,
    out: Arc<Mutex<Option<R>>>,
}

impl<P: Send + Sync + 'static, R: Send + 'static> Pipeline for Run<P, R> {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let result = (self.job)(t, &self.param).await;
            *self.out.lock().unwrap() = Some(result);
            Ok(())
        })
    }
}

/// Runs `job` in one turn of a session over a model with `window` tokens; `kernel` is the kernel flag.
async fn in_turn<P: Send + Sync + 'static, R: Send + 'static>(kernel: bool, window: u64, job: Job<P, R>, param: P) -> (R, Vec<Event>) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let mut prepared = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    prepared.settings.workflow.kernel.enabled = kernel;
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Run { job, param, out: out.clone() });
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))).with_window(window)));
            b.tools(Arc::new(EchoTools));
            b.pipeline(pipeline);
        })),
        ..Default::default()
    };
    let (mut front, handle) = open(prepared, options).unwrap();
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let result = out.lock().unwrap().take().expect("the job ran");
    (result, events)
}

/// Pushes `turns` turns through the live agent, so the log and the live history agree.
fn push_conversation(t: &mut Turn<'_>, turns: i64, size: usize) {
    for turn in 1..=turns {
        for m in turn_messages(turn, &big(turn, 0, size)) {
            t.agent().push_message(turn as u32, m).unwrap();
        }
    }
}

struct Rebuilt {
    first: Result<Vec<Message>, String>,
    second: Result<Vec<Message>, String>,
}

fn rebuild_twice<'a, 'b>(t: &'a mut Turn<'b>, _param: &'a ()) -> BoxFuture<'a, Rebuilt> {
    Box::pin(async move {
        push_conversation(t, 10, 5000);
        let first = rebuild_history(t.db(), t.session(), &Cut::soft());
        t.agent().context_mut().replace_history(vec![Message::user("tampered live history")]);
        let second = rebuild_history(t.db(), t.session(), &Cut::soft());
        Rebuilt { first, second }
    })
}

#[tokio::test]
async fn rebuild_ignores_live_history() {
    let (rebuilt, _) = in_turn(true, 100_000, rebuild_twice, ()).await;
    let first = rebuilt.first.expect("the first rebuild");
    let second = rebuilt.second.expect("the second rebuild");
    assert_eq!(first, second, "the live history is not an input");
    let questions: Vec<String> = (1..=10).map(|n| format!("question {n}")).collect();
    assert_eq!(texts(&first, MsgRole::User), questions, "the log is the source");
}

struct CompactCase {
    turns: i64,
    size: usize,
    summaries: bool,
    last_user_chars: usize,
}

struct Compacted {
    result: Result<(), String>,
    history: Vec<Message>,
    epoch_before: u32,
    epoch_after: u32,
    details: Vec<Value>,
    elapsed: Duration,
}

fn compact_job<'a, 'b>(t: &'a mut Turn<'b>, case: &'a CompactCase) -> BoxFuture<'a, Compacted> {
    Box::pin(async move {
        push_conversation(t, case.turns, case.size);
        if case.last_user_chars > 0 {
            let turn = case.turns as u32 + 1;
            t.agent().push_message(turn, Message::user(filler(case.last_user_chars))).unwrap();
        }
        if case.summaries {
            for turn in 1..=case.turns {
                let summary = TurnSummary { session: t.session().clone(), turn: turn as u32, status: "SUCCESS".into(), summary: format!("finished turn {turn}"), sot_tags: Vec::new(), model: None };
                t.facts().put_summary(&summary).unwrap();
            }
        }
        let epoch_before = t.agent().context().epoch();
        let began = Instant::now();
        let result = Lifecycle::new(0.6).compact(t).await.map_err(|e| e.to_string());
        let elapsed = began.elapsed();
        let (session, number) = (t.session().clone(), t.number());
        let details = t.facts().for_turn(&session, number).unwrap().into_iter().filter_map(|f| f.fact.detail).collect();
        Compacted { result, history: t.agent().context().history().to_vec(), epoch_before, epoch_after: t.agent().context().epoch(), details, elapsed }
    })
}

fn has_status(events: &[Event], verb: &str) -> bool {
    events.iter().any(|e| matches!(e, Event::Status { verb: v, .. } if v == verb))
}

#[tokio::test]
async fn compact_in_kernel_mode_uses_the_log() {
    let case = CompactCase { turns: 10, size: 5000, summaries: false, last_user_chars: 0 };
    let (done, events) = in_turn(true, 100_000, compact_job, case).await;
    assert_eq!(done.result, Ok(()));
    assert_eq!(done.epoch_after, done.epoch_before + 1);
    assert!(done.elapsed < Duration::from_secs(20), "kernel mode does not wait for turn summaries: {:?}", done.elapsed);
    assert!(has_status(&events, "compacted"), "{events:?}");
    assert!(
        done.details.iter().any(|d| !d["compaction"]["cut"].is_null()),
        "the compaction fact names the cut: {:?}",
        done.details
    );
    let first = texts(&done.history, MsgRole::User);
    let questions: Vec<String> = (1..=10).map(|n| format!("question {n}")).collect();
    assert_eq!(first, questions, "no summary message, only the user's own turns");
    assert!(done.history.iter().flat_map(|m| &m.parts).all(|p| !matches!(p, Part::Text(t) if t.starts_with("earlier in this session") || t.starts_with("# Handoff"))));
    let stubs = results_by_id(&done.history).values().filter(|c| c.starts_with("[stub: read src/a.rs - ")).count();
    assert_eq!(stubs, 4, "the results older than the last 6 turns are stubs");
    check_roles(&done.history).unwrap();
}

/// One line per message, results cut to their length and first line.
fn render(history: &[Message]) -> Vec<String> {
    history
        .iter()
        .map(|m| {
            let parts: Vec<String> = m
                .parts
                .iter()
                .map(|p| match p {
                    Part::Text(t) => format!("text {t}"),
                    Part::ToolCall { id, name, args } => format!("call {id} {name} {args}"),
                    Part::ToolResult { id, content, is_error } => {
                        let first: String = content.lines().next().unwrap_or("").chars().take(150).collect();
                        format!("result {id} err={is_error} len={} {first}", content.len())
                    }
                    _ => "other".into(),
                })
                .collect();
            format!("{}: {}", role_name(m.role), parts.join(" | "))
        })
        .collect()
}

/// The summary path as it was before kernel mode existed, on a fixed conversation.
const GOLDEN: &[&str] = &[
    "user: text earlier in this session (summaries):\n- turn 1 SUCCESS: finished turn 1\n- turn 2 SUCCESS: finished turn 2\n- turn 3 SUCCESS: finished turn 3\n- turn 4 SUCCESS: finished turn 4\n- turn 5 SUCCESS: finished turn 5\n- turn 6 SUCCESS: finished turn 6\n- turn 7 SUCCESS: finished turn 7\n- turn 8 SUCCESS: finished turn 8",
    "user: text question 9",
    "assistant: text looking at turn 9 | call c9 read {\"path\":\"src/a.rs\"}",
    "tool: result c9 err=false len=1510 fn t9_0()",
    "assistant: text answer 9",
    "user: text question 10",
    "assistant: text looking at turn 10 | call c10 read {\"path\":\"src/a.rs\"}",
    "tool: result c10 err=false len=1511 fn t10_0()",
    "assistant: text answer 10",
];

#[tokio::test]
async fn compact_without_flag_is_unchanged() {
    let case = CompactCase { turns: 10, size: 1500, summaries: true, last_user_chars: 0 };
    let (done, events) = in_turn(false, 100_000, compact_job, case).await;
    assert_eq!(done.result, Ok(()));
    assert!(has_status(&events, "compacted"));
    assert!(done.details.iter().any(|d| d["compaction"]["summarised_turns"] == 8 && d["compaction"].get("cut").is_none()), "{:?}", done.details);
    assert_eq!(render(&done.history), GOLDEN);
}

#[tokio::test]
async fn cannot_fit_is_an_error() {
    let case = CompactCase { turns: 3, size: 500, summaries: false, last_user_chars: 200_000 };
    let (done, _) = in_turn(true, 20_000, compact_job, case).await;
    let Err(message) = &done.result else {
        panic!("a recent turn larger than the window cannot fit");
    };
    assert!(message.contains("cannot fit"), "{message}");
}
