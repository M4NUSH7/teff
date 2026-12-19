//! Compact, handoff, resume and the session list: nothing is done on an empty session, a resumed one keeps working.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;
#[allow(dead_code)]
#[path = "suite/workflow_kit.rs"]
mod workflow_kit;

use std::sync::Arc;

use commands_common::*;
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::protocol::{Event, FrontEnd, SessionId, TextKind};
use teff_core::session::{Approvals, SessionHandle, SessionOptions, open, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with, text_reply};
use teff_store::{Db, rows};

const WINDOW: u64 = 60_000;

fn replies(n: usize, chars: usize) -> Vec<Vec<teff_provider::StreamEvent>> {
    (0..n).map(|i| text_reply(&format!("answer {i} {}", "word ".repeat(chars / 5)))).collect()
}

fn started_with(env: &Env, script: ScriptedProvider) -> (FrontEnd, SessionHandle) {
    engine_with(&env.root, script, Approvals::Interactive, |_| {})
}

fn windowed(env: &Env, script: ScriptedProvider) -> (FrontEnd, SessionHandle) {
    let models = Arc::new(StaticModels::new(Arc::new(script.clone())).with_window(WINDOW));
    engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.models(models);
    })
}

fn resumed(env: &Env, session: SessionId, script: ScriptedProvider) -> (FrontEnd, SessionHandle) {
    let prepared = prepare_in(env.teff_home(), &env.root).unwrap();
    let options = SessionOptions {
        resume: Some(session),
        builder: Some(Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(Arc::new(script)).with_window(WINDOW)));
        })),
        ..Default::default()
    };
    open(prepared, options).unwrap()
}

/// Every text an event list shows, errors and notes included.
fn shown(events: &[Event]) -> String {
    format!("{events:?}")
}

/// The events of a command and, when it answers later, those up to its first finding.
async fn answered(front: &mut FrontEnd, name: &str) -> Vec<Event> {
    let mut events = command(front, name, "").await;
    if findings(&events).is_empty() && errors(&events).is_empty() {
        events.extend(until(front, |e| matches!(e, Event::Text { kind: TextKind::Finding, done: true, .. } | Event::Error { .. })).await);
    }
    events
}

fn count(db: &Db, sql: &'static str) -> i64 {
    db.read(move |c| Ok(c.query_row(sql, [], |r| r.get(0))?)).unwrap()
}

fn compactions(env: &Env) -> i64 {
    count(&env.db(), "SELECT COUNT(*) FROM turn_facts WHERE detail LIKE '%compaction%'")
}

fn handoff_files(env: &Env) -> usize {
    std::fs::read_dir(env.paths().handoffs()).map_or(0, Iterator::count)
}

/// `a% -> b%` of the compaction line.
fn percentages(events: &[Event]) -> (u32, u32) {
    let target = events
        .iter()
        .find_map(|e| match e {
            Event::Status { verb, target, .. } if verb == "compacted" => Some(target.clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no compaction: {events:?}"));
    let mut numbers = target.split("->").map(|part| {
        let digits: String = part.trim().chars().take_while(char::is_ascii_digit).collect();
        digits.parse::<u32>().unwrap_or_else(|_| panic!("no percentage in {target}"))
    });
    (numbers.next().unwrap(), numbers.next().unwrap_or_else(|| panic!("one number in {target}")))
}

#[tokio::test]
async fn compact_on_an_empty_session_does_nothing() {
    let env = Env::new();
    let (mut front, handle) = started_with(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let events = command(&mut front, "compact", "").await;
    finish(front, handle).await;
    assert!(shown(&events).contains("Nothing to compact yet."), "{events:?}");
    assert!(!events.iter().any(|e| matches!(e, Event::Status { verb, .. } if verb == "compacted")), "{events:?}");
    assert_eq!(compactions(&env), 0, "no fact is recorded");
    assert_eq!(count(&env.db(), "SELECT COUNT(*) FROM messages"), 0, "the context is unchanged");
}

#[tokio::test]
async fn handoff_on_an_empty_session_writes_no_file() {
    let env = Env::new();
    let (mut front, handle) = started_with(&env, ScriptedProvider::new(vec![text_reply("Continue the work.")]));
    start(&mut front).await;
    let events = answered(&mut front, "handoff").await;
    finish(front, handle).await;
    assert!(shown(&events).contains("Nothing to hand over yet."), "{events:?}");
    assert_eq!(handoff_files(&env), 0, "{events:?}");
}

#[tokio::test]
async fn facts_continue_after_a_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&tmp.path().join("memory.teffdb")).unwrap());
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', 'manual', 'concise', 1, 1)", [])?;
        Ok(())
    })
    .unwrap();
    let session = SessionId("s1".into());
    let first = Facts::new(db.clone());
    first.record(&session, 1, Fact::new(FactKind::Turn));
    first.record(&session, 1, Fact::new(FactKind::Turn));
    let after = Facts::new(db.clone());
    after.record(&session, 1, Fact::new(FactKind::Tool));
    db.flush().unwrap();
    let seqs: Vec<i64> = db
        .read(|c| {
            let mut stmt = c.prepare("SELECT seq FROM turn_facts WHERE session_id = 's1' AND turn = 1 ORDER BY seq")?;
            Ok(stmt.query_map([], |r| r.get(0))?.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    assert_eq!(seqs, [1, 2, 3], "the resumed counter starts after the stored one");
}

#[tokio::test]
async fn compact_after_resume_has_no_store_error() {
    let env = Env::new();
    let (mut front, handle) = windowed(&env, ScriptedProvider::new(replies(6, 12_000)));
    let (session, _) = start(&mut front).await;
    for i in 0..6 {
        turn(&mut front, &format!("question {i}")).await;
    }
    finish(front, handle).await;
    let before = compactions(&env);

    let (mut front, handle) = resumed(&env, session, ScriptedProvider::new(replies(4, 100)));
    start(&mut front).await;
    let events = command(&mut front, "compact", "").await;
    finish(front, handle).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(!shown(&events).contains("sqlite"), "{events:?}");
    let (was, now) = percentages(&events);
    assert!(now < was, "the context shrinks: {was}% -> {now}%");
    assert_eq!(compactions(&env), before + 1, "the compaction is recorded");
}

#[tokio::test]
async fn a_store_error_is_a_note() {
    let env = Env::new();
    let (mut front, handle) = started_with(&env, ScriptedProvider::new(vec![text_reply("done"), text_reply("Continue the work.")]));
    start(&mut front).await;
    turn(&mut front, "go").await;
    env.db()
        .write(|tx| {
            tx.execute_batch("DROP TABLE routing_outcomes")?;
            Ok(())
        })
        .unwrap();
    let events = answered(&mut front, "handoff").await;
    finish(front, handle).await;
    let text = shown(&events);
    assert!(text.contains("The session could not be saved"), "{events:?}");
    assert!(text.contains("no such table: routing_outcomes"), "why: {events:?}");
    assert!(text.contains("/handoff keeps your work; then start again"), "next: {events:?}");
    assert!(!text.contains("sqlite:") && !text.contains("teff-store"), "{events:?}");
}

#[tokio::test]
async fn harness_messages_are_not_user_blocks() {
    let env = Env::new();
    workflow_kit::configure(&env.home(), false, "", Some(serde_json::json!({"gate": {"on_missing_plan": "fail"}})));
    let script = ScriptedProvider::new(vec![text_reply("let me think"), text_reply("still thinking")]);
    let opened = workflow_kit::open(
        &env.home(),
        &env.root,
        script,
        workflow_kit::standard(2, 0.9),
        vec![],
        Approvals::DenyAll,
        |_| {},
    );
    let (mut front, handle) = (opened.front, opened.handle);
    let (session, _) = start(&mut front).await;
    turn(&mut front, "add the feature").await;
    finish(front, handle).await;

    let db = env.db();
    let messages = db.read(|c| rows::messages(c, &session.0)).unwrap();
    let harness = db.read(|c| rows::harness_messages(c, &session.0)).unwrap();
    let marked = |needle: &str| {
        let found = messages.iter().find(|m| m.content.as_deref().is_some_and(|c| c.contains(needle)));
        harness.contains(&found.unwrap_or_else(|| panic!("no message with {needle}: {messages:?}")).id)
    };
    assert!(marked("call the plan tool now"), "the nudge is the harness's");
    assert!(!marked("add the feature"), "the prompt is the user's");
    // The long run's nudge is marked where it is sent.
    let driver = include_str!("../src/kernel/driver.rs");
    assert!(!driver.contains("ask(t, PLAN_NUDGE)"), "the kernel's nudge is stored as a harness message");
}

#[tokio::test]
async fn resume_list_has_rows() {
    let env = Env::new();
    let names = ["alpha task", "bravo task", "charlie task"];
    let mut ids = Vec::new();
    for name in names {
        let (mut front, handle) = started_with(&env, ScriptedProvider::new(vec![text_reply("done")]));
        let (session, _) = start(&mut front).await;
        turn(&mut front, name).await;
        finish(front, handle).await;
        ids.push(session.0);
    }
    let now = teff_store::now_ms();
    for (id, days) in ids.iter().zip([10, 1, 0]) {
        let (id, at) = (id.clone(), now - days * 86_400_000);
        env.db()
            .write(move |tx| {
                tx.execute("UPDATE sessions SET created_at = ?1 WHERE id = ?2", (at, id))?;
                Ok(())
            })
            .unwrap();
    }

    let (mut front, handle) = started_with(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let events = command(&mut front, "resume", "list").await;
    finish(front, handle).await;

    let found = findings(&events);
    let list: Vec<&String> = found.iter().filter(|f| names.iter().any(|n| f.contains(n))).collect();
    assert_eq!(list.len(), 1, "the list is one finding, so no row hides another: {found:?}");
    let list = list[0];
    for name in names {
        let row = list.lines().find(|l| l.contains(name)).unwrap_or_else(|| panic!("no {name}: {list}"));
        assert!(row.contains("2 messages"), "{row}");
    }
    let all = format!("{}\n{list}", sections(&events).join("\n")).to_lowercase();
    for group in ["today", "yesterday", "earlier"] {
        assert!(all.contains(group), "{group}: {all}");
    }
    assert!(list.contains("/resume <id>"), "the last line travels with the list: {list}");
    let (newest, oldest) = (list.find("charlie task").unwrap(), list.find("alpha task").unwrap());
    assert!(newest < oldest, "newest first: {list}");
}

#[tokio::test]
async fn no_earlier_session_says_so() {
    let env = Env::new();
    let (mut front, handle) = started_with(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let events = command(&mut front, "resume", "list").await;
    finish(front, handle).await;
    assert!(shown(&events).contains("No earlier session in this project."), "{events:?}");
}
