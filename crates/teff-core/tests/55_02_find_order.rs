//! Frozen tests of the find order: records rank above prompt rows; the find tool leaves prompt rows out when a record matched.

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;

use support::{open_db, session};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::memory::ledger::Writer;
use teff_core::memory::recall::{Filters, Query, RecallIndex};
use teff_core::memory::tools::MemoryTools;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Trust};
use teff_store::Db;

/// 2026-01-01 in milliseconds; a record made later has a larger time.
const BASE: i64 = 1_767_225_600_000;

struct Rig {
    tmp: tempfile::TempDir,
    db: Arc<Db>,
}

/// `mem-001` and three newer prompt rows `dec:p0` to `dec:p2`; all four say `invoice`.
fn rig() -> Rig {
    let (tmp, db) = open_db();
    let store = MemoryStore::new(db.clone()).with_root(tmp.path().to_path_buf());
    let mut n = NewMemory::new("Every invoice total is printed in Nepalese rupees.", MemoryType::Fact).by(Writer::User);
    n.trust = Trust::User;
    n.sources = vec!["user".to_string()];
    n.id = Some("mem-001".to_string());
    n.created_at = Some(BASE);
    store.insert(&n).unwrap();
    session(&db, "s1", None, "orchestrator");
    db.write(|tx| {
        for (i, word) in ["alpha", "bravo", "charlie"].iter().enumerate() {
            tx.execute_batch(&format!(
                "INSERT INTO prompts (id, session_id, turn, input, understanding, created_at, updated_at)
                 VALUES ('p{i}', 's1', {i}, 'invoice invoice invoice {word}', 'invoice {word}', {at}, {at})",
                at = BASE + 100 + i as i64
            ))?;
        }
        Ok(())
    })
    .unwrap();
    Rig { tmp, db }
}

fn query(words: &[&str]) -> Query {
    Query { words: words.iter().map(|w| (*w).to_string()).collect(), limit: 10, ..Query::default() }
}

fn ids(r: &Rig, q: &Query) -> Vec<String> {
    let index = RecallIndex::new(r.db.clone(), Default::default());
    index.query(q).unwrap().into_iter().map(|h| h.id).collect()
}

fn tools(r: &Rig) -> MemoryTools {
    let settings = Arc::new(Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    });
    MemoryTools::new(r.db.clone(), r.tmp.path().to_path_buf(), settings)
}

/// The ids the find tool lists, one per line, in order.
fn found(r: &Rig, words: &[&str]) -> Vec<String> {
    let out = tools(r).find(&query(words)).unwrap();
    out.lines().filter_map(|l| l.split(' ').next()).map(str::to_string).collect()
}

#[test]
fn a_record_that_matched_leaves_the_prompt_rows_out() {
    let r = rig();
    assert_eq!(found(&r, &["invoice"]), ["mem:mem-001"]);
}

#[test]
fn the_index_keeps_prompt_rows_after_the_records() {
    let r = rig();
    let got = ids(&r, &query(&["invoice"]));
    assert_eq!(got.first().map(String::as_str), Some("mem:mem-001"), "{got:?}");
    let mut rest = got[1..].to_vec();
    rest.sort();
    assert_eq!(rest, ["dec:p0", "dec:p1", "dec:p2"], "{got:?}");
}

#[test]
fn a_prompt_row_stays_when_it_is_all_that_matched_or_is_named() {
    let r = rig();
    assert_eq!(found(&r, &["bravo"]), ["dec:p1"], "only a prompt row's words");
    assert_eq!(found(&r, &["invoice", "dec:p1"]), ["mem:mem-001", "dec:p1"], "named with `dec:`");
    assert_eq!(found(&r, &["invoice", "p1"]), ["mem:mem-001", "dec:p1"], "named without `dec:`");
}

#[test]
fn with_no_word_prompt_rows_are_last() {
    let r = rig();
    let q = Query { filters: Filters { since: Some(0), ..Filters::default() }, ..query(&[]) };
    assert_eq!(ids(&r, &q), ["mem:mem-001", "dec:p2", "dec:p1", "dec:p0"]);
}

#[test]
fn the_find_tool_lists_the_memory_and_no_prompt_row() {
    let r = rig();
    let out = tools(&r).find(&query(&["invoice"])).unwrap();
    assert!(out.starts_with("mem:mem-001 "), "{out}");
    assert!(!out.contains("dec:"), "{out}");
}
