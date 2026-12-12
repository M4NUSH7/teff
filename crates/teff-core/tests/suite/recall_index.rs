//! The recall index (24/02): migration, triggers, ranking, filters, keyword rule, reindex, step 0, upgrade from 0021.

use crate::memory_support as support;

use std::sync::Arc;

use rusqlite::params;
use support::*;
use teff_core::config::RecallWeights;
use teff_core::memory::eval::{EvalSet, queries, queries_with, score_on_index};
use teff_core::memory::recall::{Filters, Keys, Query, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Retrieval, Trust, VerifyState};
use teff_core::context::{TurnInfo, TurnPart};
use teff_core::protocol::{Role, SessionId};
use teff_store::Db;

const T0: i64 = 1_762_500_000_000;
const DAY: i64 = 86_400_000;

struct Rig {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    store: Arc<MemoryStore>,
    index: RecallIndex,
    mem: String,
}

fn txt(s: &str) -> rusqlite::types::Value {
    rusqlite::types::Value::Text(s.to_string())
}

fn exec(db: &Db, sql: &'static str, args: Vec<rusqlite::types::Value>) {
    db.write(move |tx| {
        tx.execute(sql, rusqlite::params_from_iter(args.iter()))?;
        Ok(())
    })
    .unwrap();
}

fn fact(db: &Db, id: &str, session: &str, turn: u32, seq: u32, paths: &str) {
    exec(
        db,
        "INSERT INTO turn_facts (id, session_id, turn, seq, kind, paths, created_at) VALUES (?1, ?2, ?3, ?4, 'tool', ?5, 0)",
        vec![txt(id), txt(session), i64::from(turn).into(), i64::from(seq).into(), txt(paths)],
    );
}

fn commit(db: &Db, sha: &str, session: &str, run: &str, paths: &str, subject: &str, at: i64) {
    exec(
        db,
        "INSERT INTO commits (sha, parent_sha, branch, session_id, turn, run_id, decision_id, paths, subject, made_by_teff, at)
         VALUES (?1, NULL, 'main', ?2, 2, ?3, NULL, ?4, ?5, 1, ?6)",
        vec![txt(sha), txt(session), txt(run), txt(paths), txt(subject), at.into()],
    );
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    session(&db, "s2", None, "builder");
    exec(&db, "INSERT INTO index_files (path) VALUES ('src/gate.rs')", vec![]);
    exec(
        &db,
        "INSERT INTO symbols (id, file, name, qualified, kind, signature, start_line, end_line, exported)
         VALUES ('sym1', 'src/gate.rs', 'run_gate', 'gate::run_gate', 'fn', 'fn run_gate()', 1, 2, 1)",
        vec![],
    );
    decision(&db, "d1", "s1", 1, "plan gate refused request type", &["gate"], T0);
    for i in 0..6 {
        decision(&db, &format!("f{i}"), "s1", 10 + i, &format!("filler number {i}"), &[], T0 - DAY);
    }
    fact(&db, "f1", "s1", 2, 0, "[\"src/gate.rs\"]");
    summary(&db, "s1", 2, "FAILURE", "gate check failed on retries", &["gate"], T0 + DAY);
    summary(&db, "s2", 1, "SUCCESS", "docs updated for retries", &["docs"], T0 + 2 * DAY);
    let store = Arc::new(MemoryStore::new(db.clone()));
    let mut m = NewMemory::new("Retries use backoff in the gate", MemoryType::Convention);
    m.sot_tags = vec!["gate".into()];
    m.symbols = vec!["sym1".into()];
    m.created_at = Some(T0 + 3 * DAY);
    let mem = store.insert(&m).unwrap().id;
    commit(&db, "abcdef0123456789", "s2", "run7", "[\"src/gate.rs\"]", "gate: retry backoff", T0 + 4 * DAY);
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    Rig { _tmp: tmp, db, store, index, mem }
}

fn query(words: &[&str], filters: Filters) -> Query {
    Query { words: words.iter().map(|w| w.to_string()).collect(), filters, limit: 10, deep: false, content_only: false }
}

fn ids(index: &RecallIndex, q: &Query) -> Vec<String> {
    let mut ids: Vec<String> = index.query(q).unwrap().into_iter().map(|h| h.id).collect();
    ids.sort();
    ids
}

fn sorted(list: &[&str]) -> Vec<String> {
    let mut v: Vec<String> = list.iter().map(|s| s.to_string()).collect();
    v.sort();
    v
}

/// Every recall row, in id order, as one text per row.
fn snapshot(db: &Db) -> Vec<String> {
    db.flush().unwrap();
    db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT id || '|' || kind || '|' || at || '|' || coalesce(valid_from, 'n') || '|' || coalesce(valid_to, 'n') || '|' || trust
                    || '|' || verify || '|' || source_ref || '|' || line || '|' || body || '|' || keys_path || '|' || keys_symbol
                    || '|' || keys_tag || '|' || keys_meta
             FROM recall_rows ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .unwrap()
}

#[test]
fn migration_creates_the_rows_table_the_fts_table_and_the_watermark_table() {
    let (_tmp, db) = open_db();
    let sql = |name: &str| {
        db.read(|c| {
            Ok(c.query_row("SELECT coalesce(sql, '') FROM sqlite_master WHERE name = ?1", [name], |r| r.get::<_, String>(0))
                .unwrap_or_default())
        })
        .unwrap()
    };
    let rows = sql("recall_rows");
    for col in ["id TEXT PRIMARY KEY", "kind", "at ", "valid_from", "valid_to", "trust", "verify", "source_ref", "line", "body"] {
        assert!(rows.contains(col), "recall_rows has {col}: {rows}");
    }
    let fts = sql("recall_fts");
    for col in ["line", "body", "keys_path", "keys_symbol", "keys_tag", "keys_meta", "unicode61", "content='recall_rows'"] {
        assert!(fts.contains(col), "recall_fts has {col}: {fts}");
    }
    assert!(!sql("recall_meta").is_empty());
    for t in ["decisions", "turn_summaries", "memories", "commits"] {
        assert!(!sql(&format!("recall_{t}_ai")).is_empty(), "insert trigger on {t}");
        assert!(!sql(&format!("recall_{t}_au")).is_empty(), "update trigger on {t}");
    }
}

#[test]
fn every_new_row_of_the_four_stores_is_indexed_with_its_keys() {
    let r = rig();
    let everything = Query { limit: 50, ..query(&[], Filters { since: Some(0), ..Filters::default() }) };
    let all = ids(&r.index, &everything);
    let want = sorted(&[
        "dec:d1",
        "turn:s1:2",
        "turn:s2:1",
        &format!("mem:{}", r.mem),
        "commit:abcdef01",
        "dec:f0",
        "dec:f1",
        "dec:f2",
        "dec:f3",
        "dec:f4",
        "dec:f5",
    ]);
    assert_eq!(all, want);
    let rows = snapshot(&r.db);
    let turn = rows.iter().find(|l| l.starts_with("turn:s1:2|")).unwrap();
    assert!(turn.contains("|src/gate.rs|"), "the turn's paths come from turn_facts: {turn}");
    assert!(turn.contains("turn status:FAILURE role:orchestrator"), "{turn}");
    let mem = rows.iter().find(|l| l.starts_with("mem:")).unwrap();
    assert!(mem.contains("|src/gate.rs|run_gate gate::run_gate|gate|"), "paths and symbols come from the code index: {mem}");
    assert!(mem.contains("|model|unchecked|"), "trust and verify are copied: {mem}");
    let dec = rows.iter().find(|l| l.starts_with("dec:d1|")).unwrap();
    assert!(dec.contains("|plan gate refused request type|plan gate refused request type|"), "line and body: {dec}");
    assert!(rows.iter().any(|l| l.starts_with("commit:abcdef01|") && l.contains("run:run7") && l.contains("role:builder")));
}

#[test]
fn updates_and_deletes_follow_the_source_rows() {
    let r = rig();
    let mem = format!("mem:{}", r.mem);
    r.store.rename(&r.mem, "Retries use jitter in the gate").unwrap();
    assert_eq!(ids(&r.index, &query(&["jitter"], Filters::default())), sorted(&[&mem]));
    assert!(ids(&r.index, &query(&["backoff"], Filters { kind: Some("memory".into()), ..Filters::default() })).is_empty());
    // a late fact refreshes the paths of a turn that already has its summary
    fact(&r.db, "f2", "s1", 2, 1, "[\"src/tardy.rs\"]");
    let hits = ids(&r.index, &query(&["tardy"], Filters::default()));
    assert_eq!(hits, sorted(&["turn:s1:2"]), "the path words of the late fact are searchable");
    // a soft delete takes the memory out, a purge too
    r.store.delete(&r.mem, false).unwrap();
    assert!(ids(&r.index, &query(&["jitter"], Filters::default())).is_empty());
    exec(&r.db, "UPDATE memories SET deleted_at = NULL", vec![]);
    assert_eq!(ids(&r.index, &query(&["jitter"], Filters::default())), sorted(&[&mem]), "undeleted comes back");
    r.store.delete(&r.mem, true).unwrap();
    assert!(ids(&r.index, &query(&["jitter"], Filters::default())).is_empty());
    exec(&r.db, "DELETE FROM commits", vec![]);
    assert!(ids(&r.index, &query(&["backoff"], Filters::default())).is_empty());
}

#[test]
fn the_rows_the_triggers_wrote_equal_the_rows_a_full_reindex_builds() {
    let r = rig();
    let by_triggers = snapshot(&r.db);
    assert!(by_triggers.len() >= 11);
    let report = r.index.reindex(true).unwrap();
    assert!(report.full && report.rows == by_triggers.len(), "{report:?}");
    assert_eq!(snapshot(&r.db), by_triggers);
    // the FTS table agrees with the rows after the rebuild
    assert_eq!(ids(&r.index, &query(&["retries"], Filters::default())).len(), 3);
    exec(&r.db, "INSERT INTO recall_fts(recall_fts) VALUES ('integrity-check')", vec![]);
}

#[test]
fn query_applies_every_filter() {
    let r = rig();
    let mem = format!("mem:{}", r.mem);
    let f = |f: Filters| ids(&r.index, &query(&["retries", "backoff", "docs"], f));
    assert_eq!(f(Filters::default()), sorted(&["turn:s1:2", "turn:s2:1", &mem, "commit:abcdef01"]));
    assert_eq!(f(Filters { path: Some("src/gate.rs".into()), ..Filters::default() }), sorted(&["turn:s1:2", &mem, "commit:abcdef01"]));
    assert_eq!(f(Filters { path: Some("src/".into()), ..Filters::default() }), sorted(&["turn:s1:2", &mem, "commit:abcdef01"]));
    assert_eq!(f(Filters { symbol: Some("run_gate".into()), ..Filters::default() }), sorted(&[&mem]));
    assert_eq!(f(Filters { sot: Some("docs".into()), ..Filters::default() }), sorted(&["turn:s2:1"]));
    assert_eq!(f(Filters { kind: Some("commit".into()), ..Filters::default() }), sorted(&["commit:abcdef01"]));
    assert_eq!(f(Filters { kind: Some("summary".into()), ..Filters::default() }), sorted(&["turn:s1:2", "turn:s2:1"]));
    assert_eq!(f(Filters { status: Some("failure".into()), ..Filters::default() }), sorted(&["turn:s1:2"]));
    assert_eq!(f(Filters { role: Some("builder".into()), ..Filters::default() }), sorted(&["turn:s2:1", "commit:abcdef01"]));
    assert_eq!(f(Filters { run: Some("run7".into()), ..Filters::default() }), sorted(&["commit:abcdef01"]));
    assert_eq!(f(Filters { since: Some(T0 + 3 * DAY), ..Filters::default() }), sorted(&[&mem, "commit:abcdef01"]));
    assert_eq!(f(Filters { until: Some(T0 + DAY), ..Filters::default() }), sorted(&["turn:s1:2"]));
    // as of day 2 the memory and the commit did not exist yet
    assert_eq!(f(Filters { as_of: Some(T0 + 2 * DAY), ..Filters::default() }), sorted(&["turn:s1:2", "turn:s2:1"]));
    // a memory whose validity ended shows as superseded as of a later day
    exec(&r.db, "UPDATE memories SET valid_to = ?1", vec![(T0 + 4 * DAY).into()]);
    let hits = r.index.query(&query(&["backoff"], Filters { as_of: Some(T0 + 5 * DAY), kind: Some("memory".into()), ..Filters::default() })).unwrap();
    assert_eq!(hits.len(), 1);
    assert!(hits[0].tags.contains(&"superseded".to_string()) && hits[0].tags.contains(&"gate".to_string()), "{:?}", hits[0].tags);
    // trust: imported rows can be left out
    exec(&r.db, "UPDATE memories SET trust = 'imported'", vec![]);
    assert_eq!(f(Filters { exclude_trust: Some(Trust::Imported), ..Filters::default() }), sorted(&["turn:s1:2", "turn:s2:1", "commit:abcdef01"]));
}

#[test]
fn content_only_leaves_the_meta_column_out_of_the_match() {
    let r = rig();
    let mem = format!("mem:{}", r.mem);
    // `memory` and `convention` appear only in keys_meta of the memory row
    let meta = query(&["memory", "convention"], Filters::default());
    assert_eq!(ids(&r.index, &meta), sorted(&[&mem]));
    let content = Query { content_only: true, ..meta };
    assert!(ids(&r.index, &content).is_empty());
    // words in the content columns still match
    let backoff = Query { content_only: true, ..query(&["backoff"], Filters::default()) };
    assert_eq!(ids(&r.index, &backoff), sorted(&["commit:abcdef01", &mem]));
}

#[test]
fn a_hit_carries_id_kind_date_tags_verify_state_and_line_and_limit_caps_them() {
    let r = rig();
    let hits = r.index.query(&query(&["retries"], Filters { kind: Some("turn".into()), status: Some("FAILURE".into()), ..Filters::default() })).unwrap();
    assert_eq!(hits.len(), 1);
    let h = &hits[0];
    assert_eq!((h.id.as_str(), h.kind, h.at), ("turn:s1:2", RecallKind::Summary, T0 + DAY));
    assert_eq!((h.tags.clone(), h.verify, h.line.as_str()), (vec!["gate".to_string()], VerifyState::Unchecked, "gate check failed on retries"));
    let two = Query { limit: 2, ..query(&["retries"], Filters::default()) };
    assert_eq!(r.index.query(&two).unwrap().len(), 2);
    assert!(r.index.query(&query(&[], Filters::default())).unwrap().is_empty(), "no word and no filter finds nothing");
    assert!(r.index.query(&query(&["no_such_word_anywhere"], Filters::default())).unwrap().is_empty());
}

fn row(id: &str, line: &str, keys: Keys) -> RecallRow {
    RecallRow {
        id: id.into(),
        kind: RecallKind::Memory,
        at: T0,
        line: line.into(),
        body: String::new(),
        keys,
        trust: Trust::Harness,
        verify: VerifyState::Verified,
        source_ref: id.into(),
        valid_from: Some(T0),
        valid_to: None,
    }
}

#[test]
fn weights_decide_whether_a_key_match_beats_a_line_match() {
    let (_tmp, db) = open_db();
    let weights = |keys_path: f64| RecallWeights { keys_path, ..RecallWeights::default() };
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    let other = || Keys { path: "other".into(), ..Keys::default() };
    index.upsert(&row("x:line", "gateway retries again", other())).unwrap();
    index.upsert(&row("x:path", "unrelated words here", Keys { path: "gateway".into(), ..Keys::default() })).unwrap();
    for i in 0..6 {
        index.upsert(&row(&format!("x:fill{i}"), &format!("filler text number {i}"), other())).unwrap();
    }
    let first = |index: &RecallIndex| index.query(&query(&["gateway"], Filters::default())).unwrap().remove(0).id;
    assert_eq!(first(&index), "x:path", "the default path weight is 2.0, the line weight 1.0");
    assert_eq!(first(&index.reweighted(weights(0.05))), "x:line", "weights come from the configuration");
    // upsert replaces in place and remove drops the row from the FTS table
    index.upsert(&row("x:line", "gateway moved on", other())).unwrap();
    assert_eq!(index.query(&query(&["retries"], Filters::default())).unwrap().len(), 0);
    index.remove("x:path").unwrap();
    assert_eq!(index.query(&query(&["gateway"], Filters::default())).unwrap().len(), 1);
}

#[test]
fn a_two_letter_word_that_names_a_tag_or_symbol_is_kept() {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    decision(&db, "d1", "s1", 1, "CI fails on the Go build", &["CI"], T0);
    decision(&db, "d2", "s1", 2, "docs are fine in the repo", &[], T0);
    exec(&db, "INSERT INTO index_files (path) VALUES ('a.go')", vec![]);
    exec(
        &db,
        "INSERT INTO symbols (id, file, name, qualified, kind, signature, start_line, end_line, exported) VALUES ('s1', 'a.go', 'Go', 'Go', 'type', 'type Go', 1, 2, 1)",
        vec![],
    );
    let index = RecallIndex::new(db, RecallWeights::default());
    let short = index.short_keys().unwrap();
    assert!(short.contains("ci") && short.contains("go"), "{short:?}");
    let known = |w: &str| short.contains(w);
    assert_eq!(queries("why is CI red"), ["red"]);
    assert_eq!(queries_with("why is CI red", &known), ["ci red"]);
    let hits = index.query(&query(&["ci"], Filters::default())).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].id, "dec:d1");
}

#[test]
fn reindex_fills_a_database_that_has_rows_but_no_index_and_keeps_watermarks() {
    let r = rig();
    let before = snapshot(&r.db);
    exec(&r.db, "DELETE FROM recall_rows", vec![]);
    exec(&r.db, "DELETE FROM recall_meta", vec![]);
    assert!(snapshot(&r.db).is_empty());
    let first = r.index.reindex(false).unwrap();
    assert!(!first.full && first.rows == before.len(), "{first:?}");
    assert_eq!(snapshot(&r.db), before);
    let marks = r
        .db
        .read(|c| Ok(c.query_row("SELECT count(*) FROM recall_meta WHERE watermark > 0", [], |x| x.get::<_, i64>(0))?))
        .unwrap();
    assert_eq!(marks, 4, "one watermark per source");
    // nothing new: a second incremental pass touches no row after the watermarks
    assert_eq!(r.index.reindex(false).unwrap().rows, 0);
    // a row written after the pass is indexed by its trigger and the next pass re-reads only it
    decision(&r.db, "late", "s1", 99, "tardy decision about retries", &[], T0 + 9 * DAY);
    assert_eq!(r.index.reindex(false).unwrap().rows, 1);
    assert_eq!(ids(&r.index, &query(&["tardy"], Filters::default())), sorted(&["dec:late"]));
}

fn info(prompt: &str) -> TurnInfo {
    TurnInfo {
        write_set: true,
        session: SessionId("s1".into()),
        turn: 1,
        role: Role::Orchestrator,
        prompt: prompt.into(),
        context_used: 0.1,
    }
}

#[tokio::test]
async fn step_zero_injects_memory_lines_from_the_index_never_bodies_or_imported_rows() {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    let store = Arc::new(MemoryStore::new(db.clone()));
    let put = |text: &str| store.insert(&NewMemory::new(text, MemoryType::Convention)).unwrap().id;
    let kept = put("Go files use tabs and gofmt");
    let imported = put("tabs are banned in Go files");
    let stale = put("old tabs rule for Go files");
    exec(&db, "UPDATE memories SET trust = 'imported' WHERE id = ?1", vec![imported.clone().into()]);
    exec(&db, "UPDATE memories SET staleness = 'stale' WHERE id = ?1", vec![stale.clone().into()]);
    // a decision whose long body matches the prompt must not be injected
    decision(&db, "d1", "s1", 1, "format Go files with tabs because of a very long reason nobody should inject", &[], T0);
    // a memory that existed before the index did: no row, no watermark
    let old = put("tabs in Go files were set by hand before the index");
    exec(&db, "DELETE FROM recall_rows WHERE id = ?1", vec![format!("mem:{old}").into()]);
    exec(&db, "DELETE FROM recall_meta", vec![]);
    let got = Retrieval::new(store.clone(), None, 1500)
        .build("how should I format Go files with tabs?")
        .await
        .unwrap();
    assert!(got.starts_with("memories (unfiltered):"), "{got}");
    assert!(got.contains(&format!("[{kept}] Go files use tabs and gofmt")), "{got}");
    assert!(got.contains(&format!("[{old}]")), "the first call indexes rows written before the index: {got}");
    assert!(!got.contains(&imported) && !got.contains(&stale), "imported and stale rows are left out: {got}");
    assert!(!got.contains("nobody should inject"), "bodies and decisions are never injected: {got}");
    // the part reads the same index
    let part = Retrieval::new(store, None, 1500).render(&info("tabs in Go files")).await.unwrap();
    assert!(part.contains(&kept));
}

/// The migrations of a v0.1.0 database, in the order `migrations/mod.rs` lists them.
const UP_TO_0021: [&str; 21] = [
    include_str!("../../../teff-store/src/migrations/0001_core.sql"),
    include_str!("../../../teff-store/src/migrations/0002_code_index.sql"),
    include_str!("../../../teff-store/src/migrations/0003_turns.sql"),
    include_str!("../../../teff-store/src/migrations/0004_sot.sql"),
    include_str!("../../../teff-store/src/migrations/0010_mcp.sql"),
    include_str!("../../../teff-store/src/migrations/0012_cache_miss.sql"),
    include_str!("../../../teff-store/src/migrations/0005_gate.sql"),
    include_str!("../../../teff-store/src/migrations/0008_memory.sql"),
    include_str!("../../../teff-store/src/migrations/0011_context.sql"),
    include_str!("../../../teff-store/src/migrations/0006_routing.sql"),
    include_str!("../../../teff-store/src/migrations/0013_usage_detail.sql"),
    include_str!("../../../teff-store/src/migrations/0007_subagents.sql"),
    include_str!("../../../teff-store/src/migrations/0014_orchestrators.sql"),
    include_str!("../../../teff-store/src/migrations/0009_skills.sql"),
    include_str!("../../../teff-store/src/migrations/0015_judge.sql"),
    include_str!("../../../teff-store/src/migrations/0016_overrides.sql"),
    include_str!("../../../teff-store/src/migrations/0017_agent_messages.sql"),
    include_str!("../../../teff-store/src/migrations/0018_turn_state.sql"),
    include_str!("../../../teff-store/src/migrations/0019_batches.sql"),
    include_str!("../../../teff-store/src/migrations/0020_lineage.sql"),
    include_str!("../../../teff-store/src/migrations/0021_turn_state_harness.sql"),
];

#[test]
fn migrations_apply_on_a_database_at_0021_and_reindex_fills_it() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("teff.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        for sql in UP_TO_0021 {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 21).unwrap();
        conn.execute(
            "INSERT INTO sessions (id, role, agent_name, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', NULL, 'auto', 'efficient', 0, 0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO decisions (id, session_id, turn, input, understanding, created_at, updated_at, sot_tags) VALUES ('d1', 's1', 1, 'use tabs in Go', NULL, ?1, ?1, '[]')",
            params![T0],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO memories (id, content, type, created_at, updated_at) VALUES ('m1', 'Go files use tabs', 'convention', ?1, ?1)",
            params![T0],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO commits (sha, branch, session_id, turn, paths, subject, at) VALUES ('0123456789abcdef', 'main', 's1', 1, '[]', 'old commit', ?1)",
            params![T0],
        )
        .unwrap();
    }
    let db = Arc::new(Db::open(&path).unwrap());
    assert_eq!(count(&db, "SELECT count(*) FROM recall_rows"), 1, "only the memory the 0023 backfill rewrote is indexed (by the 0022 update trigger)");
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    let report = index.reindex(true).unwrap();
    assert_eq!(report.rows, 3, "{report:?}");
    assert_eq!(ids(&index, &query(&["tabs"], Filters::default())), sorted(&["dec:d1", "mem:m1"]));
    let rows = snapshot(&db);
    assert!(rows.iter().any(|l| l.starts_with("mem:m1|memory|") && l.contains("|user|unchecked|")), "{rows:?}");
    // the memories trigger reads trust and verify, which 0023 added after the trigger was created
    let store = MemoryStore::new(db.clone());
    let m = store.insert(&NewMemory::new("tabs again", MemoryType::Fact)).unwrap();
    assert!(ids(&index, &query(&["again"], Filters::default())).contains(&format!("mem:{}", m.id)));
}

#[test]
fn the_eval_scores_on_the_index_and_keeps_two_letter_tags() {
    let r = rig();
    let set = EvalSet::parse(&format!(
        "[[question]]\nid = \"q1\"\ncategory = \"who\"\ntext = \"Which memory covers backoff in the gate\"\npinned_commit = \"abc\"\npinned_date = \"2026-11-07\"\ngold = [\"mem:{}\"]\nphrased_by = \"author\"\n\n\
         [[question]]\nid = \"q2\"\ncategory = \"abstention\"\ntext = \"Who deployed teff to Mars\"\npinned_commit = \"abc\"\npinned_date = \"2026-11-07\"\ngold = []\nphrased_by = \"second\"\n",
        r.mem
    ))
    .unwrap();
    let report = score_on_index(&set, &r.index).unwrap();
    assert_eq!((report.overall.hits, report.overall.n), (2, 2), "{report:?}");
    assert!(report.misses.is_empty());
}
