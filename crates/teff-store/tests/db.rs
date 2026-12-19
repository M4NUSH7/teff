use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, mpsc};

use teff_store::rows::{self, Decision, ErrorRow, Message, Session};
use teff_store::{Db, StoreError, new_id, now_ms};

fn open() -> (tempfile::TempDir, Db) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("p").join("teff.db")).unwrap();
    (dir, db)
}

fn session() -> Session {
    let now = now_ms();
    Session {
        id: new_id(),
        parent_id: None,
        role: "orchestrator".into(),
        agent_name: None,
        provider: Some("anthropic".into()),
        model: None,
        title: None,
        mode: "manual".into(),
        output_style: "concise".into(),
        created_at: now,
        updated_at: now,
        ended_at: None,
        handoff_from: None,
        handoff_doc: None,
    }
}

fn error_row(msg: &str) -> ErrorRow {
    ErrorRow {
        id: new_id(),
        session_id: None,
        kind: "internal".into(),
        code: None,
        message: msg.into(),
        context: None,
        created_at: now_ms(),
    }
}

fn count(db: &Db, table: &'static str) -> i64 {
    db.read(|c| Ok(c.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?))
        .unwrap()
}

#[test]
fn pragmas_apply_on_every_connection() {
    let (_dir, db) = open();
    let (mode, fk, busy, sync): (String, i64, i64, i64) = db
        .read(|c| {
            Ok((
                c.query_row("PRAGMA journal_mode", [], |r| r.get(0))?,
                c.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?,
                c.query_row("PRAGMA busy_timeout", [], |r| r.get(0))?,
                c.query_row("PRAGMA synchronous", [], |r| r.get(0))?,
            ))
        })
        .unwrap();
    assert_eq!(mode, "wal");
    assert_eq!((fk, busy, sync), (1, 5000, 1));
    let writer_fk: i64 = db
        .write(|tx| Ok(tx.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(writer_fk, 1);
}

#[test]
fn reopening_is_a_no_op() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    let s = session();
    {
        let db = Db::open(&path).unwrap();
        let s = s.clone();
        db.write(move |tx| rows::insert_session(tx, &s)).unwrap();
    }
    let db = Db::open(&path).unwrap();
    let version: i64 = db
        .read(|c| Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?))
        .unwrap();
    // One step per project migration file.
    let files = std::fs::read_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/migrations"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "sql"))
        .count();
    assert_eq!(version, files as i64);
    assert_eq!(db.read(|c| rows::session(c, &s.id)).unwrap(), Some(s));
}

#[test]
fn a_handed_off_session_round_trips_its_handoff_fields() {
    let (_dir, db) = open();
    let parent = session();
    let mut child = session();
    child.handoff_from = Some(parent.id.clone());
    child.handoff_doc = Some("handoffs/doc.md".into());
    let (p, c) = (parent.clone(), child.clone());
    db.write(move |tx| {
        rows::insert_session(tx, &p)?;
        rows::insert_session(tx, &c)
    })
    .unwrap();
    assert_eq!(db.read(|c| rows::session(c, &child.id)).unwrap(), Some(child));
}

#[test]
fn exactly_the_core_tables_exist() {
    let (_dir, db) = open();
    let names: BTreeSet<String> = db
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table'
                 AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '%_fts_%'",
            )?;
            Ok(stmt
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .unwrap();
    let expected: BTreeSet<String> = [
        "sessions",
        "messages",
        "messages_fts",
        "tool_calls",
        "usage_log",
        "errors",
        "prompts",
        "prompts_fts",
        "blobs",
        "cited_symbols",
        "links",
        "turn_facts",
        "turn_summaries",
        "sot_untagged",
        "mcp_pins",
        "gate_decisions",
        "judge_answers",
        "memories",
        "memory_links",
        "agent_memory",
        "compile_runs",
        "memories_fts",
        "agent_memory_fts",
        "budget_ledger",
        "changes",
        "routing_outcomes",
        "subagent_runs",
        "skill_invocations",
        "agent_messages",
        "overrides",
        "turn_state",
        "batch_jobs",
        "batch_items",
        "commits",
        "recall_meta",
        "recall_rows",
        "recall_fts",
        "evidence",
        "kernel_state",
        "judge_requests",
        "kernel_lease",
        "failure_registry",
        "memory_ledger",
        "reasons",
        "reason_state",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    assert_eq!(names, expected);
}

#[test]
fn rows_round_trip_and_fts_finds_messages_and_decisions() {
    let (_dir, db) = open();
    let s = session();
    let sid = s.id.clone();
    let msg = Message {
        id: new_id(),
        session_id: sid.clone(),
        turn: 1,
        seq: 0,
        role: "user".into(),
        content: Some("please refactor the zanzibar parser".into()),
        blocks: None,
        tokens: Some(7),
        created_at: now_ms(),
    };
    let dec = Decision {
        id: new_id(),
        session_id: sid.clone(),
        turn: 1,
        input: "add a quokka flag".into(),
        understanding: Some("user wants a boolean option".into()),
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    let tool = rows::ToolCall {
        id: new_id(),
        session_id: sid.clone(),
        message_id: Some(msg.id.clone()),
        turn: 1,
        tool: "bash".into(),
        server: None,
        input: r#"{"cmd":"ls"}"#.into(),
        output: Some("a b".into()),
        blob: None,
        status: "ok".into(),
        approval: Some("allow_once".into()),
        exit_code: Some(0),
        duration_ms: Some(12),
        created_at: now_ms(),
    };
    let usage = rows::Usage {
        id: new_id(),
        session_id: sid.clone(),
        turn: 1,
        provider: "anthropic".into(),
        model_requested: "m".into(),
        input: 10,
        output: 5,
        created_at: now_ms(),
        cache_miss: Some("expired".into()),
        agent_type: Some("implementor".into()),
        outcome: "failed".into(),
        error_kind: Some("server".into()),
        retries: 2,
        ttft_ms: Some(340),
        fallback: true,
        cost_uncached_usd: Some(0.5),
        ..Default::default()
    };
    let err = ErrorRow {
        session_id: Some(sid.clone()),
        ..error_row("boom")
    };
    {
        let (s, msg, dec, tool, usage, err) = (
            s.clone(),
            msg.clone(),
            dec.clone(),
            tool.clone(),
            usage.clone(),
            err.clone(),
        );
        db.write(move |tx| {
            rows::insert_session(tx, &s)?;
            rows::insert_message(tx, &msg)?;
            rows::insert_decision(tx, &dec)?;
            rows::insert_tool_call(tx, &tool)?;
            rows::insert_usage(tx, &usage)?;
            rows::insert_error(tx, &err)
        })
        .unwrap();
    }
    db.read(|c| {
        assert_eq!(rows::messages(c, &sid)?, vec![msg.clone()]);
        assert_eq!(rows::decisions(c, &sid)?, vec![dec.clone()]);
        assert_eq!(rows::tool_calls(c, &sid)?, vec![tool.clone()]);
        assert_eq!(rows::usage(c, &sid)?, vec![usage.clone()]);
        assert_eq!(rows::errors(c, 10)?, vec![err.clone()]);
        let hit: String = c.query_row(
            "SELECT m.id FROM messages_fts f JOIN messages m ON m.rowid = f.rowid
             WHERE messages_fts MATCH 'zanzibar'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(hit, msg.id);
        let hit: String = c.query_row(
            "SELECT d.id FROM prompts_fts f JOIN prompts d ON d.rowid = f.rowid
             WHERE prompts_fts MATCH 'quokka'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(hit, dec.id);
        let by_understanding: i64 = c.query_row(
            "SELECT count(*) FROM prompts_fts WHERE prompts_fts MATCH 'boolean'",
            [],
            |r| r.get(0),
        )?;
        assert_eq!(by_understanding, 1);
        Ok(())
    })
    .unwrap();

    // The update and delete triggers keep the index in step.
    let mid = msg.id.clone();
    db.write(move |tx| {
        tx.execute(
            "UPDATE messages SET content = 'now about wombats' WHERE id = ?1",
            [&mid],
        )?;
        Ok(())
    })
    .unwrap();
    let fts = |q: &'static str| -> i64 {
        db.read(move |c| {
            Ok(c.query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH ?1",
                [q],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    };
    assert_eq!((fts("zanzibar"), fts("wombats")), (0, 1));
    let mid = msg.id.clone();
    db.write(move |tx| {
        tx.execute("DELETE FROM tool_calls WHERE message_id = ?1", [&mid])?;
        tx.execute("DELETE FROM messages WHERE id = ?1", [&mid])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(fts("wombats"), 0);
}

#[test]
fn understanding_over_200_characters_is_rejected() {
    let (_dir, db) = open();
    let s = session();
    let sid = s.id.clone();
    db.write(move |tx| rows::insert_session(tx, &s)).unwrap();
    let decision = |understanding: String| Decision {
        id: new_id(),
        session_id: sid.clone(),
        turn: 1,
        input: "x".into(),
        understanding: Some(understanding),
        created_at: now_ms(),
        updated_at: now_ms(),
    };
    let ok = decision("é".repeat(200));
    db.write(move |tx| rows::insert_decision(tx, &ok)).unwrap();
    let long = decision("a".repeat(201));
    let err = db
        .write(move |tx| rows::insert_decision(tx, &long))
        .unwrap_err();
    assert!(err.to_string().contains("CHECK"), "{err}");
    assert_eq!(count(&db, "prompts"), 1);
}

#[test]
fn a_row_without_the_detail_columns_reads_with_defaults() {
    let (_dir, db) = open();
    let s = session();
    let sid = s.id.clone();
    db.write(move |tx| rows::insert_session(tx, &s)).unwrap();
    let id = sid.clone();
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, created_at)
             VALUES ('old', ?1, 1, 'p', 'm', 1)",
            [&id],
        )?;
        Ok(())
    })
    .unwrap();
    let got = db.read(|c| rows::usage(c, &sid)).unwrap();
    assert_eq!(got.len(), 1);
    let row = &got[0];
    assert_eq!((row.agent_type.as_deref(), row.outcome.as_str(), row.retries), (None, "ok", 0));
    assert_eq!((row.error_kind.as_deref(), row.ttft_ms, row.fallback, row.cost_uncached_usd), (None, None, false, None));
    let bad = rows::Usage { id: new_id(), session_id: sid, provider: "p".into(), model_requested: "m".into(), outcome: "weird".into(), ..Default::default() };
    let err = db.write(move |tx| rows::insert_usage(tx, &bad)).unwrap_err();
    assert!(err.to_string().contains("CHECK"), "{err}");
    let index: i64 = db
        .read(|c| Ok(c.query_row("SELECT count(*) FROM sqlite_master WHERE type='index' AND name='usage_log_created'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(index, 1);
}

#[test]
fn cache_miss_takes_only_the_known_reasons() {
    let (_dir, db) = open();
    let s = session();
    let sid = s.id.clone();
    db.write(move |tx| rows::insert_session(tx, &s)).unwrap();
    let usage = |miss: Option<&str>| rows::Usage {
        id: new_id(),
        session_id: sid.clone(),
        turn: 1,
        provider: "p".into(),
        model_requested: "m".into(),
        created_at: now_ms(),
        cache_miss: miss.map(String::from),
        ..Default::default()
    };
    for miss in [
        None,
        Some("tools_changed"),
        Some("system_changed"),
        Some("expired"),
        Some("too_short"),
        Some("not_cached"),
        Some("compacted"),
        Some("other"),
    ] {
        let row = usage(miss);
        db.write(move |tx| rows::insert_usage(tx, &row)).unwrap();
    }
    let bad = usage(Some("cold"));
    let err = db.write(move |tx| rows::insert_usage(tx, &bad)).unwrap_err();
    assert!(err.to_string().contains("CHECK"), "{err}");
    assert_eq!(count(&db, "usage_log"), 8);
}

#[test]
fn concurrent_submits_all_commit() {
    let (_dir, db) = open();
    let db = Arc::new(db);
    let threads: Vec<_> = (0..4)
        .map(|t| {
            let db = Arc::clone(&db);
            std::thread::spawn(move || {
                for i in 0..250 {
                    let row = error_row(&format!("{t}-{i}"));
                    db.submit(move |tx| rows::insert_error(tx, &row));
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    db.flush().unwrap();
    assert_eq!(count(&db, "errors"), 1000);
}

#[test]
fn a_failing_submit_reaches_the_sink_rolls_back_and_later_writes_commit() {
    let (_dir, db) = open();
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = Arc::clone(&seen);
    db.on_error(Box::new(move |e| sink.lock().unwrap().push(e.to_string())));

    let half = error_row("half written");
    db.submit(move |tx| {
        rows::insert_error(tx, &half)?;
        Err(StoreError::Invalid("deliberate".into()))
    });
    db.submit(|_| panic!("a panicking closure must not kill the writer"));
    let later = error_row("later");
    db.submit(move |tx| rows::insert_error(tx, &later));
    db.flush().unwrap();

    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].contains("deliberate"));
    let messages: Vec<String> = db
        .read(|c| {
            Ok(rows::errors(c, 10)?
                .into_iter()
                .map(|e| e.message)
                .collect())
        })
        .unwrap();
    assert_eq!(messages, ["later"]);
}

#[test]
fn write_runs_on_the_named_writer_thread() {
    let (_dir, db) = open();
    let name = db
        .write(|_| Ok(std::thread::current().name().map(String::from)))
        .unwrap();
    assert_eq!(name.as_deref(), Some("teff-store-writer"));
}

#[test]
fn read_runs_while_a_long_write_is_in_progress() {
    let (_dir, db) = open();
    let db = Arc::new(db);
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    let writer = {
        let db = Arc::clone(&db);
        std::thread::spawn(move || {
            let row = error_row("slow");
            db.write(move |tx| {
                rows::insert_error(tx, &row)?;
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok(())
            })
        })
    };
    started_rx.recv().unwrap();
    // The write holds its transaction open; a reader sees the last committed state.
    assert_eq!(count(&db, "errors"), 0);
    release_tx.send(()).unwrap();
    writer.join().unwrap().unwrap();
    assert_eq!(count(&db, "errors"), 1);
}

#[test]
fn drop_drains_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    {
        let db = Db::open(&path).unwrap();
        for i in 0..200 {
            let row = error_row(&i.to_string());
            db.submit(move |tx| rows::insert_error(tx, &row));
        }
    }
    let db = Db::open(&path).unwrap();
    assert_eq!(count(&db, "errors"), 200);
}
