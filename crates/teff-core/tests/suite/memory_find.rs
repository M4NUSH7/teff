//! Seeded recall query surface, read-only tools and provenance chains.

use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::tools::{MemoryTools, find_query};
use teff_core::memory::{LinkKind, MemoryStore, MemoryType, NewMemory, Trust, VerifyState};
use teff_core::protocol::{CallId, Role, SessionId, ToolStatus};
use teff_core::tool::{AgentInfo, ToolCx, ToolProvider};
use teff_store::{Db, TeffHome};

fn setup() -> (tempfile::TempDir, MemoryTools, ToolCx) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    std::fs::create_dir_all(root.join(".teff")).unwrap();
    let prepared = teff_core::session::prepare_in(TeffHome::at(tmp.path().join("home")), &root).unwrap();
    let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).unwrap());
    let settings = Arc::new(prepared.settings);
    let memory = MemoryTools::new(db.clone(), root.clone(), settings.clone());
    let (_, cancel) = tokio::sync::watch::channel(false);
    let cx = ToolCx {
        session: SessionId("find-test".into()),
        turn: 1,
        call: CallId("find-call".into()),
        role: Role::Worker,
        agent: None,
        root,
        folder: prepared.folder,
        db,
        harness: teff_core::config::HarnessCell::new(settings.config.harness),
        settings,
        index: None,
        write_set: None,
        cancel,
        access: None,
    };
    (tmp, memory, cx)
}

fn seed(memory: &MemoryTools, id: &str, at: i64) -> RecallRow {
    let row = RecallRow {
        id: id.into(),
        kind: RecallKind::Memory,
        at,
        line: "needle evidence".into(),
        body: "Private body".into(),
        keys: Keys {
            path: "src/memory.rs".into(),
            symbol: "Memory::find".into(),
            tag: "mem:tools".into(),
            meta: "status:FAILURE role:worker run:run-1".into(),
        },
        trust: Trust::Harness,
        verify: VerifyState::Verified,
        source_ref: id.into(),
        valid_from: Some(at),
        valid_to: None,
    };
    index(memory).upsert(&row).unwrap();
    row
}

fn index(memory: &MemoryTools) -> RecallIndex {
    RecallIndex::new(memory.db.clone(), memory.settings.config.memory.recall.weights)
}

#[test]
fn find_prints_ten_lines_with_metadata_and_two_hundred_unicode_characters() {
    let (_tmp, memory, _cx) = setup();
    for n in 0..12 {
        let mut row = seed(&memory, &format!("mem:{n}"), 1_793_491_200_000 + n);
        row.line = format!("needle\n{}", "é".repeat(250));
        index(&memory).upsert(&row).unwrap();
    }
    let output = memory
        .find(&find_query(&json!({"words": ["needle"]})).unwrap())
        .unwrap();
    assert_eq!(output.lines().count(), 10);
    assert!(
        output.starts_with("mem:11 memory 2026-11-01 [mem:tools] verified needle "),
        "{output}"
    );
    assert!(!output.contains("Private body"));
    for line in output.lines() {
        assert_eq!(line.splitn(6, ' ').nth(5).unwrap().chars().count(), 200);
    }
    assert_eq!(
        memory
            .find(&find_query(&json!({"words": ["needle"], "limit": 2})).unwrap())
            .unwrap()
            .lines()
            .count(),
        2
    );
}

#[test]
fn every_filter_is_passed_to_the_recall_index() {
    let (_tmp, memory, _cx) = setup();
    seed(&memory, "mem:matching", 1_793_491_200_000);
    let all = json!({"words": ["needle"], "path": "src/", "symbol": "Memory::find", "sot": "mem:tools",
        "kind": "memory", "status": "FAILURE", "role": "worker", "run": "run-1", "since": "2026-11-01",
        "until": "2026-11-02", "deep": true, "limit": 1});
    let query = find_query(&all).unwrap();
    assert!(query.deep);
    assert!(memory.find(&query).unwrap().contains("mem:matching"));
    for (key, value) in [
        ("path", "other/"),
        ("symbol", "other"),
        ("sot", "other"),
        ("kind", "decision"),
        ("status", "SUCCESS"),
        ("role", "reviewer"),
        ("run", "other"),
        ("since", "2026-11-02"),
        ("until", "2026-10-31"),
    ] {
        let mut wrong = all.clone();
        wrong[key] = value.into();
        assert!(
            memory.find(&find_query(&wrong).unwrap()).unwrap().is_empty(),
            "filter {key}"
        );
    }
    assert!(
        find_query(&json!({"since": "yesterday"}))
            .unwrap_err()
            .contains("invalid date")
    );
    assert!(find_query(&json!({"limit": -1})).is_err());
}

#[test]
fn as_of_hides_future_rows_and_labels_closed_rows_superseded() {
    let (_tmp, memory, _cx) = setup();
    let mut old = seed(&memory, "mem:old", 1_793_404_800_000);
    old.valid_to = Some(1_793_491_200_000);
    index(&memory).upsert(&old).unwrap();
    seed(&memory, "mem:future", 1_793_577_600_000);
    let output = memory
        .find(&find_query(&json!({"words": ["needle"], "as_of": "2026-11-01"})).unwrap())
        .unwrap();
    assert!(
        output.contains("mem:old memory 2026-10-31 [mem:tools,superseded]"),
        "{output}"
    );
    assert!(!output.contains("mem:future"));
    let before = memory
        .find(&find_query(&json!({"words": ["needle"], "as_of": "2026-10-31"})).unwrap())
        .unwrap();
    assert!(!before.contains("superseded"));
}

#[tokio::test]
async fn tools_are_read_only_for_every_role_and_return_the_same_lines_including_stale() {
    let (_tmp, memory, cx) = setup();
    let mut row = seed(&memory, "mem:stale", 1_793_491_200_000);
    row.verify = VerifyState::Stale;
    index(&memory).upsert(&row).unwrap();
    let input = json!({"words": ["needle"]});
    let expected = memory.find(&find_query(&input).unwrap()).unwrap();
    assert!(expected.contains(" stale "));
    for role in [
        Role::Orchestrator,
        Role::Implementor,
        Role::Worker,
        Role::Reviewer,
        Role::Utility,
    ] {
        let tools = memory.tools(&AgentInfo {
            role,
            depth: 1,
            writes: false,
            mcp: Vec::new(),
            skills: None,
        });
        assert_eq!(tools.len(), 2);
        assert!(tools.iter().all(|t| t.def().read_only));
        let find = tools.iter().find(|t| t.def().name == "memory_find").unwrap();
        assert!(find.actions(&input, &cx).unwrap().iter().all(|a| a.ask.is_none()));
        let output = tokio::time::timeout(Duration::from_secs(5), find.call(input.clone(), &cx))
            .await
            .unwrap();
        assert_eq!(output.status, ToolStatus::Ok);
        assert_eq!(output.content, expected);
    }
}

#[tokio::test]
async fn show_prints_body_sources_links_verify_and_follows_a_cyclic_chain_once() {
    let (_tmp, memory, cx) = setup();
    let store = MemoryStore::new(memory.db.clone());
    let old = store.insert(&NewMemory::new("Old evidence", MemoryType::Fact)).unwrap();
    let source = store
        .insert(&NewMemory::new("Source evidence", MemoryType::Fact))
        .unwrap();
    let mut new = NewMemory::new("Current evidence", MemoryType::Fact);
    new.supersedes = Some(old.id.clone());
    new.sources = vec![format!("mem:{}", source.id)];
    let new = store.insert(&new).unwrap();
    store.link(&source.id, &new.id, LinkKind::Supersedes).unwrap();
    let id = format!("mem:{}", new.id);
    let single = memory.show(&id, false).unwrap();
    assert!(single.contains("Current evidence\nsources:"), "{single}");
    assert!(single.contains(&format!("mem:{}", source.id)));
    assert!(single.contains("links: supersedes"));
    assert!(single.contains("verify: "));
    assert!(!single.contains("Old evidence"));
    let chain = memory.show(&id, true).unwrap();
    for body in ["Old evidence", "Source evidence", "Current evidence"] {
        assert_eq!(chain.matches(body).count(), 1, "{chain}");
    }
    let tools = memory.tools(&AgentInfo {
        role: Role::Worker,
        depth: 0,
        writes: false,
        mcp: Vec::new(),
        skills: None,
    });
    let show = tools.iter().find(|t| t.def().name == "memory_show").unwrap();
    let output = tokio::time::timeout(Duration::from_secs(5), show.call(json!({"id": id, "chain": true}), &cx))
        .await
        .unwrap();
    assert_eq!(output.status, ToolStatus::Ok);
    assert_eq!(output.content, chain);
    assert!(memory.show("mem:missing", false).is_err());
}

#[test]
fn deep_reads_message_history_after_the_index_hits_and_marks_each_message() {
    let (_tmp, memory, _cx) = setup();
    seed(&memory, "mem:a", 100);
    memory
        .db
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'main', 'build', 'text', 1, 1);
                 INSERT INTO messages (id, session_id, turn, seq, role, content, created_at)
                   VALUES ('m1', 's1', 3, 0, 'user', 'the zephyr outage began at noon', 5),
                          ('m2', 's1', 3, 1, 'assistant', 'zephyr was restarted', 6)",
            )?;
            Ok(())
        })
        .unwrap();
    let find = |input: serde_json::Value| memory.find(&find_query(&input).unwrap()).unwrap();
    assert_eq!(find(json!({"words": ["zephyr"]})), "", "without --deep no message is read");
    let deep = find(json!({"words": ["zephyr"], "deep": true}));
    assert_eq!(deep.lines().count(), 1, "two messages of one turn are one hit: {deep}");
    assert!(deep.starts_with("msg:s1:3 message "), "{deep}");
    assert!(deep.contains("zephyr"), "{deep}");
    let both = find(json!({"words": ["needle", "zephyr"], "deep": true, "limit": 2}));
    let ids: Vec<&str> = both.lines().filter_map(|l| l.split(' ').next()).collect();
    assert_eq!(ids, ["mem:a", "msg:s1:3"], "index hits first: {both}");
    let capped = find(json!({"words": ["needle", "zephyr"], "deep": true, "limit": 1}));
    assert_eq!(capped.lines().count(), 1, "messages stay within the limit: {capped}");
    assert!(find(json!({"words": ["zephyr"], "deep": true, "kind": "decision"})).is_empty(), "a kind filter names index rows only");
}
