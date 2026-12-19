//! Recall keeps relevance over the branch, compaction counts the user's turns, harness prompts place no memory.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;
#[path = "suite/workflow_kit.rs"]
mod workflow_kit;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use commands_common::*;
use teff_core::engine::EngineBuilder;
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::gate::DecisionSink;
use teff_core::memory::inject::HEADING;
use teff_core::memory::ledger::Writer;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Trust};
use teff_core::protocol::SessionId;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with, text_reply};
use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::{Answer, Decoded};
use teff_provider::{ChatRequest, Part, Role};
use teff_store::Db;

/// 2026-01-01 in milliseconds.
const BASE: i64 = 1_767_225_600_000;
const SUMMARIES: &str = "earlier in this session (summaries):";

/// Puts a decision source that says yes to "does memory bear on this" and counts those asks.
fn counting_asker(b: &mut EngineBuilder, asks: Arc<AtomicUsize>) {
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
}

fn memory_auto(env: &Env) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[judge]\nmode = \"off\"\n[plan]\nenforce = false\n[memory]\nmode = \"auto\"\n").unwrap();
}

fn put(env: &Env, id: &str, content: &str, at: i64) {
    let store = MemoryStore::new(Arc::new(env.db())).with_root(env.root.clone());
    let mut n = NewMemory::new(content, MemoryType::Fact).by(Writer::User);
    n.trust = Trust::User;
    n.sources = vec!["user".to_string()];
    n.id = Some(id.to_string());
    n.created_at = Some(at);
    store.insert(&n).unwrap();
}

fn texts(req: &ChatRequest) -> Vec<(Role, String)> {
    req.messages
        .iter()
        .flat_map(|m| m.parts.iter().filter_map(|p| match p {
            Part::Text(t) => Some((m.role, t.clone())),
            _ => None,
        }))
        .collect()
}

fn request_with(script: &ScriptedProvider, needle: &str) -> ChatRequest {
    script
        .requests()
        .into_iter()
        .rev()
        .find(|r| texts(r).iter().any(|(_, t)| t.contains(needle)))
        .unwrap_or_else(|| panic!("no request carries {needle:?}"))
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
async fn the_better_match_stays_ahead_of_the_session_branch() {
    let env = Env::new();
    git(&env, &["init", "-q", "-b", "main"]);
    git(&env, &["commit", "-q", "--allow-empty", "-m", "start"]);
    git(&env, &["checkout", "-q", "-b", "feature"]);
    memory_auto(&env);
    put(&env, "mem-001", "Rupees rounding rule strong.", BASE);
    put(
        &env,
        "mem-002",
        "Weak note about the office kettle, the parking rota, the window blinds, the visitor book and the stationery order, which mentions the rupees rounding rule once.",
        BASE + 1,
    );
    env.db()
        .write(|tx| {
            tx.execute_batch(
                "UPDATE memories SET branch = 'main' WHERE id = 'mem-001';
                 UPDATE memories SET branch = 'feature' WHERE id = 'mem-002';",
            )?;
            Ok(())
        })
        .unwrap();
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |b| counting_asker(b, Arc::default()));
    start(&mut front).await;
    turn(&mut front, "What is the rupees rounding rule?").await;
    finish(front, handle).await;

    let all: Vec<String> = texts(&request_with(&script, HEADING)).into_iter().map(|(_, t)| t).collect();
    let all = all.join("\n");
    let placed = all.split_once(HEADING).unwrap().1;
    let at = |word: &str| placed.find(word).unwrap_or_else(|| panic!("{word} is not placed: {placed}"));
    assert!(at("strong") < at("Weak note"), "relevance ranks before the branch: {placed}");
}

#[tokio::test(flavor = "multi_thread")]
async fn compaction_keeps_the_last_two_turns_of_the_user() {
    let env = Env::new();
    memory_auto(&env);
    let topics = ["zebra crates", "walrus invoices", "otter ledgers", "falcon badges", "lemur pallets"];
    for (i, topic) in topics.iter().enumerate() {
        put(&env, &format!("mem-{i:03}"), &format!("Note on {topic}: bay {i}."), BASE + i as i64);
    }
    let script = ScriptedProvider::new((0..20).map(|i| text_reply(&format!("answer {i} {}", "word ".repeat(600)))).collect());
    let models = Arc::new(StaticModels::new(Arc::new(script.clone())).with_window(60_000));
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
        counting_asker(b, Arc::default());
        b.models(models);
    });
    start(&mut front).await;
    for topic in topics {
        turn(&mut front, topic).await;
        let sent = texts(&request_with(&script, topic));
        assert!(sent.iter().any(|(_, t)| t.starts_with(HEADING) && t.contains(topic)), "a memory line follows {topic}: {sent:?}");
    }
    command(&mut front, "compact", "").await;
    turn(&mut front, "and after that").await;
    finish(front, handle).await;

    let sent = texts(&request_with(&script, "and after that"));
    let users: Vec<&str> = sent.iter().filter(|(role, _)| *role == Role::User).map(|(_, t)| t.as_str()).collect();
    let summary = users.iter().find(|t| t.starts_with(SUMMARIES)).unwrap_or_else(|| panic!("no summary: {users:?}"));
    for n in 1..=3 {
        assert!(summary.contains(&format!("- turn {n}")), "turn {n} is summarised: {summary}");
    }
    assert!(!summary.contains("- turn 4") && !summary.contains("- turn 5"), "{summary}");
    assert!(users.contains(&"falcon badges") && users.contains(&"lemur pallets"), "the last two turns are whole: {users:?}");
    assert!(!users.contains(&"otter ledgers"), "{users:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_nudge_asks_nothing_about_memory() {
    let env = Env::new();
    workflow_kit::configure(
        &env.home(),
        false,
        "[memory]\nmode = \"auto\"\n",
        Some(serde_json::json!({"gate": {"on_missing_plan": "fail"}})),
    );
    put(&env, "mem-001", "Call the plan tool with its tasks.", BASE);
    let script = ScriptedProvider::new((0..4).map(|_| text_reply("thinking")).collect());
    let asks = Arc::new(AtomicUsize::new(0));
    let counted = asks.clone();
    let opened = workflow_kit::open(
        &env.home(),
        &env.root,
        script.clone(),
        workflow_kit::standard(2, 0.9),
        vec![],
        Approvals::DenyAll,
        move |b| counting_asker(b, counted),
    );
    let (mut front, handle) = (opened.front, opened.handle);
    start(&mut front).await;
    turn(&mut front, "add the feature").await;
    request_with(&script, "call the plan tool now");
    assert_eq!(asks.load(Ordering::SeqCst), 0, "the nudge is not the user's prompt");
    turn(&mut front, "which tasks does the plan tool take").await;
    finish(front, handle).await;
    assert_eq!(asks.load(Ordering::SeqCst), 1, "the user's own prompt still asks");
}

#[test]
fn a_counter_is_read_when_its_turn_is_first_used() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&tmp.path().join("memory.teffdb")).unwrap());
    db.write(|tx| {
        for id in ["s1", "s2"] {
            tx.execute("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES (?1, 'orchestrator', 'manual', 'concise', 1, 1)", [id])?;
        }
        Ok(())
    })
    .unwrap();
    let (first, second) = (SessionId("s1".into()), SessionId("s2".into()));
    let early = Facts::new(db.clone());
    let writer = Facts::new(db.clone());
    for _ in 0..2 {
        writer.record(&first, 1, Fact::new(FactKind::Turn));
    }
    writer.record(&second, 3, Fact::new(FactKind::Turn));
    db.flush().unwrap();
    // `early` was made before these rows: a counter loaded at start would begin again at 1.
    early.record(&first, 1, Fact::new(FactKind::Tool));
    early.record(&second, 3, Fact::new(FactKind::Tool));
    early.record(&second, 4, Fact::new(FactKind::Tool));
    db.flush().unwrap();
    let seqs: Vec<(String, u32, u32)> = db
        .read(|c| {
            let mut stmt = c.prepare("SELECT session_id, turn, seq FROM turn_facts ORDER BY session_id, turn, seq")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    let row = |s: &str, turn, seq| (s.to_string(), turn, seq);
    assert_eq!(seqs, [row("s1", 1, 1), row("s1", 1, 2), row("s1", 1, 3), row("s2", 3, 1), row("s2", 3, 2), row("s2", 4, 1)]);
}
