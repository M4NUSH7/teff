//! 49-01d: the memory and handoff code reads and writes the prompts table and its full-text index under the new names.

use std::path::Path;
use std::sync::Arc;

use chrono::TimeZone;
use regex::Regex;
use rusqlite::Connection;
use teff_core::config::{Config, Instructions, RecallWeights, Settings, TrustState, Workflow};
use teff_core::lifecycle::render;
use teff_core::memory::archive::Archiver;
use teff_core::memory::recall::RecallIndex;
use teff_core::memory::verify::Verifier;
use teff_core::memory::{HitKind, MemoryStore, VerifyState};
use teff_core::protocol::SessionId;
use teff_store::rows::{self, Session};
use teff_store::Db;

const NEW_MIGRATION: &str = "0030_rename_batch.sql";

/// The files this unit owns, as the unit's pointers list them with their real paths, plus `memory/scribe.rs` which reads the table too.
const OWNED: [&str; 20] = [
    "src/gate/evidence.rs",
    "src/lifecycle/handoff.rs",
    "src/lifecycle/tests.rs",
    "src/memory/archive/mod.rs",
    "src/memory/check.rs",
    "src/memory/compile.rs",
    "src/memory/compiler.rs",
    "src/memory/decisions.rs",
    "src/memory/recall/rows.rs",
    "src/memory/store.rs",
    "src/memory/verify.rs",
    "src/memory/scribe.rs",
    "tests/suite/memory_archive.rs",
    "tests/suite/memory_check.rs",
    "tests/suite/memory_decisions.rs",
    "tests/suite/memory_sources.rs",
    "tests/suite/memory_store.rs",
    "tests/suite/memory_support.rs",
    "tests/suite/memory_verify.rs",
    "tests/suite/recall_index.rs",
];

/// Statements that build a database at an old version, before the migration: the one place the old table name belongs.
const OLD_SCHEMA_FIXTURES: [(&str, &str); 1] = [("tests/suite/recall_index.rs", "INSERT INTO decisions")];

/// The stored sample: the handoff text of the fixture below, without the `Written:` line.
const HANDOFF_SAMPLE: &str = "# Handoff 1970-01-03
Source session: s1; last turn: 4

## Goal
- Fix the logout bug: fixes the logout bug
- Rename the config key: renames the key
- Write the docs: writes the release docs

## State
Project: /project
- No plan tasks recorded.
Last gate: none.

## Changed files
- None recorded.

## Open items
- None recorded.

## Next
set the utility role to generate this

## Memory
- None retrieved.
";

/// Two days after the epoch, in milliseconds: the session date of the handoff sample.
const TWO_DAYS_MS: i64 = 172_800_000;
/// 2024-03-10 12:00 UTC: older than any archive cutoff.
const OLD_MS: i64 = 1_710_072_000_000;

fn session() -> Session {
    Session {
        id: "s1".into(),
        parent_id: None,
        role: "orchestrator".into(),
        agent_name: None,
        provider: None,
        model: None,
        title: None,
        mode: "manual".into(),
        output_style: "efficient".into(),
        created_at: 1,
        updated_at: 1,
        ended_at: None,
        handoff_from: None,
        handoff_doc: None,
    }
}

/// The SQL file names of the `PROJECT` list, in order.
fn project_files() -> Vec<String> {
    let src = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-store/src/migrations/mod.rs")).unwrap();
    let list = src.split("const PROJECT").nth(1).unwrap().split("];").next().unwrap();
    list.split("include_str!(\"").skip(1).map(|rest| rest.split('"').next().unwrap().to_string()).collect()
}

/// A database as the release before this one left it: every earlier migration applied and one prompt row under the old name.
fn build_old(path: &Path) {
    let files = project_files();
    let at = files.iter().position(|f| f == NEW_MIGRATION).expect("the rename migration is registered");
    let before = &files[..at];
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    for file in before {
        let sql = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-store/src/migrations").join(file)).unwrap();
        conn.execute_batch(&sql).unwrap();
    }
    conn.pragma_update(None, "user_version", before.len() as i64).unwrap();
    rows::insert_session(&conn, &session()).unwrap();
    conn.execute_batch("INSERT INTO decisions (id, session_id, turn, input, understanding, created_at, updated_at) VALUES ('d-old', 's1', 1, 'the wombat prompt from before', 'about wombats', 1, 1);").unwrap();
}

fn count(db: &Db, sql: &str) -> i64 {
    db.read(|c| Ok(c.query_row(sql, [], |r| r.get(0))?)).unwrap()
}

fn text(db: &Db, sql: &str) -> Vec<String> {
    db.read(|c| {
        let mut stmt = c.prepare(sql)?;
        Ok(stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

fn open_with_session() -> (tempfile::TempDir, Arc<Db>) {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', 'manual', 'efficient', 1, ?1)", [TWO_DAYS_MS])?;
        Ok(())
    })
    .unwrap();
    (dir, db)
}

#[test]
fn prompt_search_finds_old_and_new_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    build_old(&path);
    let db = Arc::new(Db::open(&path).unwrap());
    db.write(|tx| {
        tx.execute("INSERT INTO prompts (id, session_id, turn, input, understanding, created_at, updated_at) VALUES ('d-new', 's1', 2, 'a fresh zanzibar prompt', 'about zanzibar', 2, 2)", [])?;
        Ok(())
    })
    .unwrap();
    let store = MemoryStore::new(db.clone());
    let found = |word: &str| -> Vec<String> {
        store.search(word, 10).unwrap().into_iter().filter(|h| h.kind == HitKind::Decision).map(|h| h.id).collect()
    };
    assert_eq!(found("wombat"), ["d-old"], "the prompt from before the migration is not found");
    assert_eq!(found("zanzibar"), ["d-new"], "the prompt written after the migration is not found");
    assert_eq!(store.decision("d-old").unwrap(), Some(("the wombat prompt from before".into(), Some("about wombats".into()))));
    assert_eq!(store.decision("d-new").unwrap(), Some(("a fresh zanzibar prompt".into(), Some("about zanzibar".into()))));
}

#[test]
fn handoff_reads_prompts() {
    let (_dir, db) = open_with_session();
    db.write(|tx| {
        for (id, turn, input, understanding) in [
            ("d1", 1, "Add the login page\nwith tests", Some("adds the login page")),
            ("d2", 2, "Fix the logout bug", Some("fixes the logout bug")),
            ("d3", 3, "Rename the config key", Some("renames the key")),
            ("d4", 4, "Write the docs\nfor the release", Some("writes the release docs")),
        ] {
            tx.execute(
                "INSERT INTO prompts (id, session_id, turn, input, understanding, created_at, updated_at) VALUES (?1, 's1', ?2, ?3, ?4, ?2, ?2)",
                rusqlite::params![id, turn, input, understanding],
            )?;
        }
        Ok(())
    })
    .unwrap();
    let handoff = render(&db, &SessionId("s1".into()), Path::new("/project")).unwrap();
    let got: String = handoff.lines().filter(|l| !l.starts_with("Written: ")).map(|l| format!("{l}\n")).collect();
    assert_eq!(got, HANDOFF_SAMPLE);
}

fn day(ms: i64) -> String {
    chrono::Local.timestamp_millis_opt(ms).single().unwrap().format("%Y-%m-%d").to_string()
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path).unwrap().lines().filter(|l| l.starts_with("- ")).map(str::to_string).collect()
}

#[test]
fn archive_and_verify_unchanged() {
    let tmp = tempfile::tempdir().unwrap();
    let base = teff_store::project::canonical(tmp.path()).unwrap();
    let (root, library) = (base.join("project"), base.join("library"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(library.join("handoffs")).unwrap();
    let db = Arc::new(Db::open(&library.join("teff.db")).unwrap());
    let new = chrono::Utc::now().timestamp_millis() - 86_400_000;
    db.write(move |tx| {
        tx.execute("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', 'default', 'default', ?1, ?1)", [OLD_MS])?;
        tx.execute("INSERT INTO prompts (id, session_id, turn, input, understanding, created_at, updated_at) VALUES ('d1', 's1', 1, 'use sqlite', 'Use sqlite for the index', ?1, ?1)", [OLD_MS])?;
        tx.execute("INSERT INTO turn_summaries (session_id, turn, status, summary, created_at) VALUES ('s1', 1, 'FAILURE', 'The build failed on lint', ?1)", [OLD_MS])?;
        for (id, at) in [("t_old", OLD_MS), ("t_new", new)] {
            tx.execute("INSERT INTO tool_calls (id, session_id, turn, tool, input, status, created_at) VALUES (?1, 's1', 1, 'read', '{}', 'ok', ?2)", rusqlite::params![id, at])?;
        }
        Ok(())
    })
    .unwrap();
    db.flush().unwrap();
    let mut settings = Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    };
    settings.config.memory.archive.db_rows = true;
    let report = Archiver::new(db.clone(), root.clone(), library.clone(), Arc::new(settings)).run(false, true).unwrap();
    assert!(report.zip.is_some(), "the old rows were not exported");
    // the compiled lines cite the prompt and the failed turn by their database ids
    let compiled = library.join("archive/compiled");
    let decisions = lines(&compiled.join("decisions.md"));
    assert!(decisions.contains(&format!("- {} Use sqlite for the index [dec:d1]", day(OLD_MS))), "{decisions:?}");
    let failures = lines(&compiled.join("failures.md"));
    assert!(failures.contains(&format!("- {} The build failed on lint [turn:s1:1]", day(OLD_MS))), "{failures:?}");
    // the exported tool call left, the prompt and its recall row stay
    assert_eq!(count(&db, "SELECT count(*) FROM tool_calls WHERE id = 't_old'"), 0);
    assert_eq!(count(&db, "SELECT count(*) FROM prompts"), 1);
    assert_eq!(count(&db, "SELECT count(*) FROM recall_rows WHERE id = 'dec:d1'"), 1);
    // verify resolves a prompt citation by its row
    let verifier = Verifier::new(db.clone(), root.clone());
    assert_eq!(verifier.check_id("dec:d1").unwrap(), VerifyState::Verified);
    assert_eq!(verifier.check_id("dec:ghost").unwrap(), VerifyState::Stale);
}

#[test]
fn recall_rows_follow_prompt_changes() {
    let (_dir, db) = open_with_session();
    let line = |db: &Db| text(db, "SELECT line FROM recall_rows WHERE id = 'dec:p1'");
    db.write(|tx| {
        tx.execute("INSERT INTO prompts (id, session_id, turn, input, understanding, created_at, updated_at) VALUES ('p1', 's1', 1, 'wombat habitat notes', 'about wombats', 5, 5)", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(line(&db), ["about wombats"], "the insert trigger wrote no recall row");
    db.write(|tx| {
        tx.execute("UPDATE prompts SET understanding = 'about quokkas' WHERE id = 'p1'", [])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(line(&db), ["about quokkas"], "the update trigger left the recall row as it was");
    // a full reindex rebuilds the row from the prompts table itself
    let index = RecallIndex::new(db.clone(), RecallWeights::default());
    let report = index.reindex(true).unwrap();
    assert_eq!(report.rows, 1, "{report:?}");
    assert_eq!(line(&db), ["about quokkas"], "the reindex rebuilt a different row");
    db.write(|tx| {
        tx.execute("DELETE FROM prompts WHERE id = 'p1'", [])?;
        Ok(())
    })
    .unwrap();
    assert!(line(&db).is_empty(), "the delete trigger left the recall row");
    assert_eq!(index.reindex(true).unwrap().rows, 0);
    assert!(line(&db).is_empty(), "the reindex brought back a deleted prompt");
}

/// The string literals of Rust source as `(line, text)`; comments and char literals are skipped.
fn literals(src: &str) -> Vec<(usize, String)> {
    let c: Vec<char> = src.chars().collect();
    let ident = |ch: char| ch.is_alphanumeric() || ch == '_';
    let (mut i, mut line, mut out) = (0, 1, Vec::new());
    while i < c.len() {
        match c[i] {
            '\n' => {
                line += 1;
                i += 1;
            }
            '/' if c.get(i + 1) == Some(&'/') => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '/' if c.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < c.len() && (c[i], c[i + 1]) != ('*', '/') {
                    line += usize::from(c[i] == '\n');
                    i += 1;
                }
                i += 2;
            }
            'r' if (i == 0 || !ident(c[i - 1])) && matches!(c.get(i + 1), Some('"' | '#')) => {
                let mut j = i + 1;
                while c.get(j) == Some(&'#') {
                    j += 1;
                }
                if c.get(j) != Some(&'"') {
                    i += 1;
                    continue;
                }
                let close: Vec<char> = format!("\"{}", "#".repeat(j - i - 1)).chars().collect();
                let (start, mut body) = (line, String::new());
                j += 1;
                while j < c.len() && !c[j..].starts_with(&close) {
                    line += usize::from(c[j] == '\n');
                    body.push(c[j]);
                    j += 1;
                }
                out.push((start, body));
                i = j + close.len();
            }
            '"' => {
                let (start, mut body) = (line, String::new());
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' && i + 1 < c.len() {
                        i += 1;
                    }
                    line += usize::from(c[i] == '\n');
                    body.push(c[i]);
                    i += 1;
                }
                out.push((start, body));
                i += 1;
            }
            '\'' if c.get(i + 1) == Some(&'\\') => {
                i += 3;
                while i < c.len() && c[i] != '\'' {
                    i += 1;
                }
                i += 1;
            }
            '\'' if c.get(i + 2) == Some(&'\'') => i += 3,
            _ => i += 1,
        }
    }
    out
}

#[test]
fn owned_files_have_no_old_sql_names() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let old = Regex::new(r"\b(?:FROM|INTO|UPDATE|JOIN|TABLE|EXISTS|ON|REFERENCES)\s+decisions\b|decisions_fts|recall_decisions").unwrap();
    let mut hits = Vec::new();
    for rel in OWNED {
        let source = std::fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
        for (line, lit) in literals(&source) {
            let exempt = OLD_SCHEMA_FIXTURES.iter().any(|(file, start)| *file == rel && lit.trim_start().starts_with(start));
            if old.is_match(&lit) && !exempt {
                hits.push(format!("{rel}:{line}: {}", lit.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(90).collect::<String>()));
            }
        }
    }
    assert!(hits.is_empty(), "{} old names in string literals, first:\n{}", hits.len(), hits[..hits.len().min(12)].join("\n"));
}
