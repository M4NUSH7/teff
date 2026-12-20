//! The find tool fills its limit with records when prompt rows outscore them.

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::Arc;

use support::{open_db, session};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::memory::ledger::Writer;
use teff_core::memory::recall::Query;
use teff_core::memory::tools::MemoryTools;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Trust};

/// 2026-01-01 in milliseconds.
const BASE: i64 = 1_767_225_600_000;

#[test]
fn a_record_behind_more_prompt_rows_than_the_limit_is_listed_first() {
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

    let settings = Arc::new(Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    });
    let tools = MemoryTools::new(db.clone(), tmp.path().to_path_buf(), settings);
    let out = tools.find(&Query { words: vec!["invoice".to_string()], limit: 2, ..Query::default() }).unwrap();
    assert!(out.starts_with("mem:mem-001 "), "{out}");
}
