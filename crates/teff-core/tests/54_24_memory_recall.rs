//! Memory that may apply is placed by the harness; recall order, list, search and branch.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use commands_common::*;
use serde_json::Value;
use teff_core::gate::DecisionSink;
use teff_core::memory::inject::HEADING;
use teff_core::memory::ledger::Writer;
use teff_core::memory::recall::{MatchOpts, Query, RecallIndex};
use teff_core::memory::{MEMORY_MENU, MemoryStore, MemoryType, NewMemory, Staleness, Trust};
use teff_core::protocol::{Event, FrontEnd, SessionId};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Answer, Decoded};
use teff_provider::{ChatRequest, Part};

const DATA: &str = include_str!("fixtures/memory_recall.json");
/// 2026-01-01 in milliseconds; a record made later has a larger time.
const BASE: i64 = 1_767_225_600_000;

fn data() -> Value {
    serde_json::from_str(DATA).unwrap()
}

struct Opened {
    front: FrontEnd,
    handle: SessionHandle,
    session: SessionId,
    script: ScriptedProvider,
}

/// A session whose decision source says yes to "does memory bear on this" and counts those asks.
async fn open(env: &Env, mode: &str, replies: usize, asks: Arc<AtomicUsize>) -> Opened {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        format!("[judge]\nmode = \"off\"\n[plan]\nenforce = false\n[memory]\nmode = \"{mode}\"\n"),
    )
    .unwrap();
    let script = ScriptedProvider::new((0..replies).map(|_| text_reply("ok")).collect());
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        let sink = Arc::new(DecisionSink::new(b.db().unwrap().clone()));
        let asker = Asker::scripted(Arc::new(move |use_, _, questions| {
            if use_ == Use::MemoryRelevant {
                asks.fetch_add(1, Ordering::SeqCst);
            }
            questions
                .iter()
                .map(|_| match use_ {
                    Use::MemoryRelevant => Answer {
                        probabilities: vec![0.9],
                        decoded: Decoded::Noul(true),
                        checkpoint: "fixture".into(),
                        cached: false,
                    },
                    _ => teff_gate::ask::unknown(0),
                })
                .collect()
        }))
        .with_sink(sink);
        b.put(Arc::new(asker));
    });
    let (session, _) = start(&mut front).await;
    Opened { front, handle, session, script }
}

fn store(env: &Env) -> MemoryStore {
    MemoryStore::new(Arc::new(env.db())).with_root(env.root.clone())
}

fn put(store: &MemoryStore, id: &str, content: &str, at: i64) {
    let mut n = NewMemory::new(content, MemoryType::Fact).by(Writer::User);
    n.trust = Trust::User;
    n.sources = vec!["user".to_string()];
    n.id = Some(id.to_string());
    n.created_at = Some(at);
    store.insert(&n).unwrap();
}

/// The 45 records of the fixture, in order.
fn load(env: &Env) -> Vec<String> {
    let store = store(env);
    data()["records"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let content = r[2].as_str().unwrap().to_string();
            put(&store, &format!("mem-{:03}", i + 1), &content, BASE + i as i64);
            content
        })
        .collect()
}

/// Everything the request says, in order.
fn flat(req: &ChatRequest) -> String {
    req.messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn request_for(script: &ScriptedProvider, prompt: &str) -> ChatRequest {
    script
        .requests()
        .into_iter()
        .rev()
        .find(|r| flat(r).contains(prompt))
        .unwrap_or_else(|| panic!("no request carries {prompt:?}"))
}

/// The record lines under each heading of the request.
fn placed(req: &ChatRequest) -> Vec<Vec<String>> {
    req.messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            Part::Text(t) => t.split_once(HEADING).map(|(_, rest)| {
                rest.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect()
            }),
            _ => None,
        })
        .collect()
}

fn head(text: &str) -> String {
    text.chars().take(40).collect()
}

async fn ask_once(env: &Env, mode: &str, prompt: &str, asks: Arc<AtomicUsize>) -> ChatRequest {
    let mut o = open(env, mode, 1, asks).await;
    turn(&mut o.front, prompt).await;
    let request = request_for(&o.script, prompt);
    finish(o.front, o.handle).await;
    request
}

#[tokio::test(flavor = "multi_thread")]
async fn auto_places_the_memory_that_answers() {
    let env = Env::new();
    let records = load(&env);
    let mut found = 0;
    let mut missed = Vec::new();
    for q in data()["questions"].as_array().unwrap() {
        let Some(needs) = q["needs"].as_u64() else { continue };
        let prompt = q["q"].as_str().unwrap();
        let request = ask_once(&env, "auto", prompt, Arc::default()).await;
        let want = head(&records[needs as usize - 1]);
        if placed(&request).iter().flatten().any(|l| l.contains(&want)) {
            found += 1;
        } else {
            missed.push(prompt.to_string());
        }
    }
    assert!(found >= 10, "the answering record was placed for {found} of 11 questions; missed: {missed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_relevant_places_nothing_and_asks_no_model() {
    let env = Env::new();
    load(&env);
    let asks = Arc::new(AtomicUsize::new(0));
    let request = ask_once(&env, "auto", "Will it snow in Oslo tomorrow?", asks.clone()).await;
    assert_eq!(placed(&request), Vec::<Vec<String>>::new());
    assert_eq!(asks.load(Ordering::SeqCst), 0, "no candidate, so no request to the decision source");
}

#[tokio::test(flavor = "multi_thread")]
async fn placed_after_the_message_and_capped() {
    let env = Env::new();
    let store = store(&env);
    for i in 0..6 {
        let content = format!(
            "Rupees rounding rule {i}: every rupees total is rounded half up to two decimals before it is printed in any report the clerks read."
        );
        put(&store, &format!("mem-{i:03}"), &content, BASE + i);
    }
    let with = ask_once(&env, "auto", "What is the rupees rounding rule?", Arc::default()).await;
    let without = ask_once(&env, "auto", "Will it snow in Oslo tomorrow?", Arc::default()).await;
    assert_eq!(format!("{:?}", with.system), format!("{:?}", without.system), "the system prefix is the same");
    assert_eq!(format!("{:?}", with.tools), format!("{:?}", without.tools), "the tool prefix is the same");

    let blocks = placed(&with);
    assert_eq!(blocks.len(), 1, "one block: {blocks:?}");
    assert!((1..=3).contains(&blocks[0].len()), "at most 3 lines: {:?}", blocks[0]);
    assert!(blocks[0].iter().map(|l| l.chars().count()).sum::<usize>() <= 400, "{:?}", blocks[0]);
    let text = flat(&with);
    let prompt = text.find("What is the rupees rounding rule?").unwrap();
    assert!(prompt < text.find(HEADING).unwrap(), "the block follows the user's message");
}

#[tokio::test(flavor = "multi_thread")]
async fn not_placed_twice() {
    let env = Env::new();
    put(&store(&env), "mem-001", "Every rupees total is rounded half up to two decimals.", BASE);
    let mut o = open(&env, "auto", 2, Arc::default()).await;
    turn(&mut o.front, "How are rupees totals rounded?").await;
    turn(&mut o.front, "Again: how are rupees totals rounded?").await;
    let request = request_for(&o.script, "Again: how are rupees totals rounded?");
    finish(o.front, o.handle).await;
    assert_eq!(placed(&request).len(), 1, "the second turn repeats nothing: {:?}", placed(&request));
}

#[tokio::test(flavor = "multi_thread")]
async fn on_request_and_off_place_nothing() {
    let env = Env::new();
    put(&store(&env), "mem-001", "Every rupees total is rounded half up to two decimals.", BASE);
    for (mode, offered) in [("on_request", true), ("off", false)] {
        let asks = Arc::new(AtomicUsize::new(0));
        let request = ask_once(&env, mode, "How are rupees totals rounded?", asks.clone()).await;
        assert_eq!(placed(&request), Vec::<Vec<String>>::new(), "{mode}");
        assert_eq!(asks.load(Ordering::SeqCst), 0, "{mode}");
        assert_eq!(request.tools.iter().any(|t| t.name == "memory"), offered, "{mode}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn prompts_rank_last() {
    let env = Env::new();
    put(&store(&env), "mem-001", "Every report amount is in Nepalese rupees.", BASE);
    let o = open(&env, "auto", 0, Arc::default()).await;
    let session = o.session.0.to_string();
    finish(o.front, o.handle).await;
    let db = Arc::new(env.db());
    db.write(move |tx| {
        for i in 0..5 {
            tx.execute_batch(&format!(
                "INSERT INTO prompts (id, session_id, turn, input, understanding, created_at, updated_at)
                 VALUES ('p{i}', '{session}', {i}, 'rupees rupees rupees', 'rupees', {at}, {at})",
                at = BASE + 100 + i
            ))?;
        }
        Ok(())
    })
    .unwrap();
    let index = RecallIndex::new(db, Default::default());
    let query = Query { words: vec!["rupees".into()], limit: 10, ..Query::default() };
    let ids: Vec<String> = index.query_with(&query, &MatchOpts::recall()).unwrap().into_iter().map(|h| h.id).collect();
    assert_eq!(ids.first().map(String::as_str), Some("mem:mem-001"), "{ids:?}");
    assert!(!ids.iter().any(|id| id.starts_with("dec:")), "a prompt row is not returned when a record matched: {ids:?}");
}

/// Everything a command printed or listed, as one text.
fn shown(events: &[Event]) -> String {
    let mut out = findings(events);
    for e in events {
        if let Event::Menu { rows, footer, title, .. } = e {
            out.push(title.clone());
            out.extend(rows.iter().map(|r| r.cells.join(" ")));
            out.extend(footer.clone());
        }
    }
    out.join("\n")
}

fn numbers(text: &str) -> Vec<usize> {
    (0..36).filter(|i| text.contains(&format!("note number {i:02} "))).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn list_shows_every_memory() {
    let env = Env::new();
    let db = Arc::new(env.db());
    let store = MemoryStore::new(db.clone()).with_root(env.root.clone());
    for i in 0..36 {
        put(&store, &format!("mem-{i:03}"), &format!("note number {i:02} of the ledger notebook"), BASE + i);
    }
    let stale = Staleness::Stale.as_str();
    db.write(move |tx| {
        tx.execute_batch(&format!("UPDATE memories SET staleness = '{stale}' WHERE id <> 'mem-035'"))?;
        Ok(())
    })
    .unwrap();
    let mut o = open(&env, "auto", 0, Arc::default()).await;
    let first = shown(&command(&mut o.front, "memory", "list").await);
    assert_eq!(numbers(&first), (16..36).collect::<Vec<_>>(), "the newest 20:\n{first}");
    assert!(first.contains("20 of 36"), "{first}");
    assert!(first.contains("/memory list 2"), "the next page is named:\n{first}");
    let second = shown(&command(&mut o.front, "memory", "list 2").await);
    assert_eq!(numbers(&second), (0..16).collect::<Vec<_>>(), "the rest:\n{second}");
    assert!(second.contains("36 of 36"), "{second}");
    finish(o.front, o.handle).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn search_and_menu_agree() {
    let env = Env::new();
    let store = store(&env);
    put(&store, "mem-001", "Every report amount is in rupees.", BASE);
    put(&store, "mem-002", "The test runner is the built-in one.", BASE + 1);
    put(&store, "mem-003", "Releases are signed off by the maintainer.", BASE + 2);
    let mut o = open(&env, "auto", 0, Arc::default()).await;
    let lines: Vec<String> = said_lines(&command(&mut o.front, "memory", "search rupees").await);
    assert_eq!(lines.iter().filter(|l| l.contains("rupees")).count(), 1, "{lines:?}");
    command(&mut o.front, "memory", "").await;
    let events = menu_action(&mut o.front, MEMORY_MENU, None, "search", Some("rupees")).await;
    let menu = menu_event(&events, MEMORY_MENU).unwrap_or_else(|| panic!("the search redraws the menu: {events:?}"));
    let rows = menu_rows(menu);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].1.iter().any(|c| c.contains("rupees")), "{rows:?}");
    finish(o.front, o.handle).await;
}

fn git(env: &Env, args: &[&str]) {
    let ok = std::process::Command::new("git")
        .current_dir(&env.root)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap()
        .success();
    assert!(ok, "git {args:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_sessions_branch_is_preferred() {
    let env = Env::new();
    git(&env, &["init", "-q", "-b", "main"]);
    git(&env, &["commit", "-q", "--allow-empty", "-m", "start"]);
    git(&env, &["checkout", "-q", "-b", "feature"]);
    let db = Arc::new(env.db());
    let store = MemoryStore::new(db.clone()).with_root(env.root.clone());
    put(&store, "mem-001", "Rupees rounding rule alpha.", BASE);
    put(&store, "mem-002", "Rupees rounding rule bravo.", BASE + 1);
    db.write(move |tx| {
        tx.execute_batch(
            "UPDATE memories SET branch = 'feature' WHERE id = 'mem-001';
             UPDATE memories SET branch = 'main' WHERE id = 'mem-002';",
        )?;
        Ok(())
    })
    .unwrap();
    let request = ask_once(&env, "auto", "What is the rupees rounding rule?", Arc::default()).await;
    let lines: Vec<String> = placed(&request).into_iter().flatten().collect();
    let at = |word: &str| lines.iter().position(|l| l.contains(word));
    let (Some(feature), Some(main)) = (at("alpha"), at("bravo")) else { panic!("both are placed: {lines:?}") };
    assert!(feature < main, "the session's branch comes first: {lines:?}");
}
