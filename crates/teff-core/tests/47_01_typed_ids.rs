//! Typed evidence ids: parse, display, resolve, and the history rows (47-01).

#[path = "suite/memory_support.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use chrono::TimeZone;
use support::*;
use teff_core::config::RecallWeights;
use teff_core::memory::c2::generate_c2;
use teff_core::memory::ids::{TypedId, mem_display, parse, resolve};
use teff_core::memory::recall::sources::history::{self, HistoryRoots};
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Trust, VerifyState};
use teff_store::Db;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/memory_history");
const FULL_ID: &str = "0191abcdef0123456789abcdefa1b2c3";

fn fixture_roots() -> HistoryRoots {
    HistoryRoots {
        adr_dirs: vec!["decisions".into()],
        learnings: "learnings.md".into(),
        runs: "runs".into(),
    }
}

fn index_of(db: &Arc<Db>) -> RecallIndex {
    RecallIndex::new(db.clone(), RecallWeights::default())
}

fn utc_ms(y: i32, m: u32, d: u32, h: u32, min: u32, s: u32) -> i64 {
    chrono::Utc.with_ymd_and_hms(y, m, d, h, min, s).unwrap().timestamp_millis()
}

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

type RowParts = (String, String, String, String, String, String, i64, Option<i64>, Option<i64>);

/// id, line, body, keys_path, keys_meta, trust:verify, at, valid_from, valid_to of one recall row.
fn row(db: &Db, id: &str) -> Option<RowParts> {
    db.flush().unwrap();
    let id = id.to_string();
    db.read(move |c| {
        let mut stmt = c.prepare(
            "SELECT id, line, body, keys_path, keys_meta, trust || ':' || verify, at, valid_from, valid_to
             FROM recall_rows WHERE id = ?1",
        )?;
        let mut rows = stmt.query_map([&id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?))
        })?;
        Ok(rows.next().transpose()?)
    })
    .unwrap()
}

fn put_row(index: &RecallIndex, id: &str, kind: RecallKind) {
    index
        .upsert(&RecallRow {
            id: id.into(),
            kind,
            at: 1,
            line: format!("row {id}"),
            body: String::new(),
            keys: Keys::default(),
            trust: Trust::Harness,
            verify: VerifyState::Unchecked,
            source_ref: id.into(),
            valid_from: Some(1),
            valid_to: None,
        })
        .unwrap();
}

#[test]
fn parse_accepts_every_gold_form_and_rejects_others() {
    assert_eq!(parse("mem:20261209-a1b2c3"), Some(TypedId::Mem("20261209-a1b2c3".into())));
    assert_eq!(parse("dec:abc123"), Some(TypedId::Dec("abc123".into())));
    assert_eq!(parse("turn:s1:4"), Some(TypedId::Turn { session: "s1".into(), n: 4 }));
    assert_eq!(parse("commit:abcdef0"), Some(TypedId::Commit("abcdef0".into())));
    assert_eq!(parse("adr:0033"), Some(TypedId::Adr("0033".into())));
    assert_eq!(parse("learn:57"), Some(TypedId::Learn(57)));
    assert_eq!(parse("run:40-cut/40-W1/11-unit.a1.md"), Some(TypedId::Run("40-cut/40-W1/11-unit.a1.md".into())));
    assert_eq!(parse("msg:12"), Some(TypedId::Msg(12)));
    assert_eq!(
        parse("md:docs/a.md#intro"),
        Some(TypedId::Md { path: "docs/a.md".into(), anchor: Some("intro".into()) })
    );
    assert_eq!(parse("md:docs/a.md"), Some(TypedId::Md { path: "docs/a.md".into(), anchor: None }));
    assert_eq!(parse("sym:abc"), Some(TypedId::Sym("abc".into())));
    assert_eq!(parse("  adr:0001 "), Some(TypedId::Adr("0001".into())), "the text is trimmed");
    for bad in ["", "mem:", "MEM:x", "foo:1", "commit:abc", "commit:xyz1234", "turn:s1:x", "learn:x", "adr:", "msg:x"] {
        assert_eq!(parse(bad), None, "{bad:?}");
    }
}

#[test]
fn mem_display_is_utc_date_and_last_six() {
    assert_eq!(mem_display(FULL_ID, utc_ms(2026, 12, 9, 12, 0, 0)), "mem:20261209-a1b2c3");
    let before_midnight = utc_ms(2026, 12, 10, 0, 0, 0) - 1;
    assert_eq!(mem_display(FULL_ID, before_midnight), "mem:20261209-a1b2c3");
    assert_eq!(mem_display(FULL_ID, before_midnight + 1), "mem:20261210-a1b2c3");
}

#[test]
fn resolve_mem_by_full_display_and_legacy_tail() {
    let (_tmp, db) = open_db();
    let store = MemoryStore::new(db.clone());
    let created = utc_ms(2026, 12, 9, 12, 0, 0);
    let mut n = NewMemory::new("use sqlite for the store", MemoryType::Decision);
    n.id = Some(FULL_ID.into());
    n.created_at = Some(created);
    let m = store.insert(&n).unwrap();
    assert_eq!(m.id, FULL_ID);
    db.flush().unwrap();
    let want = Some(format!("mem:{FULL_ID}"));
    assert_eq!(resolve(&db, &format!("mem:{FULL_ID}")).unwrap(), want);
    assert_eq!(resolve(&db, "mem:20261209-a1b2c3").unwrap(), want);
    assert_eq!(resolve(&db, &format!("mem:{}", &FULL_ID[FULL_ID.len() - 8..])).unwrap(), want);
    assert_eq!(resolve(&db, "mem:20261208-a1b2c3").unwrap(), None, "a wrong date does not resolve");
    assert_eq!(resolve(&db, "mem:20261209-ffffff").unwrap(), None);
}

#[test]
fn resolve_commit_by_prefix_of_at_least_seven() {
    let (_tmp, db) = open_db();
    let index = index_of(&db);
    for id in ["commit:1234567a", "commit:abcdef01", "commit:abcdef09"] {
        put_row(&index, id, RecallKind::Commit);
    }
    db.flush().unwrap();
    let full = "1234567a9b0c1d2e3f405162738495a6b7c8d9e0";
    assert_eq!(resolve(&db, &format!("commit:{full}")).unwrap(), Some("commit:1234567a".into()));
    assert_eq!(resolve(&db, "commit:1234567").unwrap(), Some("commit:1234567a".into()));
    assert_eq!(resolve(&db, "commit:123456").unwrap(), None, "six digits are too few");
    assert_eq!(resolve(&db, "commit:abcdef0").unwrap(), None, "a prefix of two commits is ambiguous");
    assert_eq!(resolve(&db, "commit:abcdef01").unwrap(), Some("commit:abcdef01".into()));
}

#[test]
fn resolve_msg_and_sym_without_recall_rows() {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    turn(&db, "s1", 1, "a question", "an answer");
    db.write(|tx| {
        tx.execute_batch(
            "INSERT INTO index_files (path) VALUES ('src/a.rs');
             INSERT INTO symbols (id, file, name, qualified, kind, signature, start_line, end_line, exported)
               VALUES ('sym-two', 'src/a.rs', 'two', 'two', 'function', 'fn two()', 2, 2, 1);",
        )?;
        Ok(())
    })
    .unwrap();
    db.flush().unwrap();
    let rowid: i64 = db.read(|c| Ok(c.query_row("SELECT min(rowid) FROM messages", [], |r| r.get(0))?)).unwrap();
    assert_eq!(resolve(&db, &format!("msg:{rowid}")).unwrap(), Some(format!("msg:{rowid}")));
    assert_eq!(resolve(&db, "msg:99999").unwrap(), None);
    assert_eq!(resolve(&db, "sym:sym-two").unwrap(), Some("sym:sym-two".into()));
    assert_eq!(resolve(&db, "sym:ghost").unwrap(), None);
    assert_eq!(count(&db, "SELECT count(*) FROM recall_rows WHERE id LIKE 'msg:%' OR id LIKE 'sym:%'"), 0);
}

#[test]
fn history_index_writes_adr_learn_run_rows_from_fixture() {
    let (_tmp, db) = open_db();
    let index = index_of(&db);
    let root = Path::new(FIXTURE);
    let report = history::index(&index, root, &fixture_roots(), true).unwrap();
    assert_eq!(report.rows, 6, "two decisions, three lessons, one run record");
    assert!(report.skipped.is_empty());

    let first = row(&db, "adr:0001").expect("adr:0001");
    let text = std::fs::read_to_string(root.join("decisions/0001-first.md")).unwrap();
    let modified = std::fs::metadata(root.join("decisions/0001-first.md"))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    assert_eq!(first.1, "First decision");
    assert_eq!(first.2, text);
    assert_eq!(first.3, "decisions/0001-first.md");
    assert_eq!(first.5, "harness:unchecked");
    assert_eq!((first.6, first.7), (modified, Some(modified)));
    let date = chrono::DateTime::from_timestamp_millis(modified).unwrap().format("%Y-%m-%d").to_string();
    let tokens: Vec<&str> = first.4.split_whitespace().collect();
    assert!(tokens.contains(&date.as_str()), "{:?}", first.4);
    assert!(tokens.contains(&"md") && tokens.contains(&"adr"), "{:?}", first.4);

    let second = row(&db, "adr:0002").expect("adr:0002");
    assert_eq!(second.1, "Second decision");

    let lesson = row(&db, "learn:57").expect("learn:57");
    assert_eq!(lesson.1, "a numbered lesson");
    assert_eq!(lesson.2, "57. a numbered lesson");
    assert_eq!(lesson.3, "learnings.md");
    assert_eq!(row(&db, "learn:58").expect("learn:58").1, "a bulleted lesson");
    assert_eq!(row(&db, "learn:59").expect("learn:59").2, "* 59. a starred lesson");
    assert_eq!(count(&db, "SELECT count(*) FROM recall_rows WHERE id LIKE 'learn:%'"), 3, "the first line of a number wins");

    let runs: Vec<String> = {
        db.flush().unwrap();
        db.read(|c| {
            let mut stmt = c.prepare("SELECT id FROM recall_rows WHERE id LIKE 'run:%'")?;
            Ok(stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?)
        })
        .unwrap()
    };
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert!(runs[0].ends_with("PHASE/UNIT.a1.md"), "{runs:?}");
    let run = row(&db, &runs[0]).unwrap();
    assert_eq!(run.1, "Run record for the unit");
    assert_eq!(run.5, "harness:unchecked");
}

#[test]
fn history_first_adr_dir_wins_and_removed_file_drops_row() {
    let (tmp, db) = open_db();
    let index = index_of(&db);
    let root = tmp.path().join("project");
    write(&root, "decisions/0005-a.md", "# From the first folder\n");
    write(&root, "docs/adr/0005-b.md", "# From the second folder\n");
    write(&root, "decisions/0006-gone.md", "# Soon removed\n");
    let roots = HistoryRoots {
        adr_dirs: vec!["decisions".into(), "docs/adr".into()],
        learnings: "learnings.md".into(),
        runs: "runs".into(),
    };
    history::index(&index, &root, &roots, true).unwrap();
    assert_eq!(row(&db, "adr:0005").unwrap().1, "From the first folder");
    assert_eq!(row(&db, "adr:0005").unwrap().3, "decisions/0005-a.md");
    assert!(row(&db, "adr:0006").is_some());
    std::fs::remove_file(root.join("decisions/0006-gone.md")).unwrap();
    history::index(&index, &root, &roots, false).unwrap();
    assert!(row(&db, "adr:0006").is_none(), "a removed file drops its row");
    assert!(row(&db, "adr:0005").is_some());
}

#[test]
fn superseded_adr_gets_valid_to_and_status_token() {
    let (_tmp, db) = open_db();
    let index = index_of(&db);
    history::index(&index, Path::new(FIXTURE), &fixture_roots(), true).unwrap();
    let old = row(&db, "adr:0001").unwrap();
    assert_eq!(old.8, Some(old.6), "valid_to is the row's own time");
    assert!(old.4.split_whitespace().any(|t| t == "status:superseded"), "{:?}", old.4);
    let current = row(&db, "adr:0002").unwrap();
    assert_eq!(current.8, None);
    assert!(!current.4.contains("status:superseded"), "{:?}", current.4);
}

#[test]
fn missing_history_folders_are_not_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let (_db_tmp, db) = open_db();
    let index = index_of(&db);
    let roots = HistoryRoots::for_project("architecture/decisions");
    assert_eq!(
        roots.adr_dirs,
        ["architecture/decisions", ".memory/decisions", "docs/decisions", "docs/adr"]
    );
    assert_eq!(roots.learnings, ".memory/learnings.md");
    assert_eq!(roots.runs, ".memory/runs");
    assert_eq!(
        HistoryRoots::for_project("docs/adr").adr_dirs,
        ["docs/adr", ".memory/decisions", "docs/decisions"],
        "duplicates are removed"
    );
    let report = history::index(&index, tmp.path(), &roots, true).unwrap();
    assert_eq!(report.rows, 0);
    assert!(report.skipped.is_empty());
    assert_eq!(count(&db, "SELECT count(*) FROM recall_rows WHERE id LIKE 'adr:%' OR id LIKE 'learn:%' OR id LIKE 'run:%'"), 0);
}

#[test]
fn every_gold_id_of_c2_resolves() {
    let tmp = tempfile::tempdir().unwrap();
    let store = generate_c2(&tmp.path().join("store"), 47, 1000).unwrap_or_else(|e| panic!("generate_c2 failed: {e}"));
    store.db.flush().unwrap();
    let gold: Vec<&String> = store.plan.events.iter().flat_map(|e| e.gold.iter()).collect();
    assert!(!gold.is_empty(), "the C2 plan has gold ids");
    for id in gold {
        assert!(resolve(&store.db, id).unwrap().is_some(), "gold id {id} does not resolve");
    }
}
