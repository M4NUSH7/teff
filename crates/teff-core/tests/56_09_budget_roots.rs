//! `budget::roots_since` returns the roots that spent today with the fields `budget::state` reads.

use std::sync::Arc;

use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::lifecycle::budget;
use teff_store::Db;

const SINCE: i64 = 10_000;

fn settings(limit: f64) -> Settings {
    let mut workflow = Workflow::default();
    workflow.budget.session_usd = limit;
    Settings {
        config: Config::default(),
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

fn session(
    tx: &rusqlite::Transaction,
    id: &str,
    parent: Option<&str>,
    handoff: Option<&str>,
    role: &str,
) -> teff_store::Result<()> {
    tx.execute(
        "INSERT INTO sessions (id, parent_id, handoff_from, role, mode, output_style, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, 'manual', 'efficient', 0, 0)",
        rusqlite::params![id, parent, handoff, role],
    )?;
    Ok(())
}

fn usage(
    tx: &rusqlite::Transaction,
    id: &str,
    session: &str,
    at: i64,
    cost: Option<f64>,
    outcome: &str,
    input: i64,
) -> teff_store::Result<()> {
    tx.execute(
        "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, input, cost_usd, outcome, created_at)
         VALUES (?1, ?2, 1, 'test', 'test', ?3, ?4, ?5, ?6)",
        rusqlite::params![id, session, input, cost, outcome, at],
    )?;
    Ok(())
}

fn ledger(
    tx: &rusqlite::Transaction,
    id: &str,
    session: &str,
    kind: &str,
    amount: f64,
    at: i64,
) -> teff_store::Result<()> {
    tx.execute(
        "INSERT INTO budget_ledger (id, session_id, kind, amount_usd, spent_usd, created_at)
         VALUES (?1, ?2, ?3, ?4, 0, ?5)",
        rusqlite::params![id, session, kind, amount, at],
    )?;
    Ok(())
}

fn fixture() -> (tempfile::TempDir, Arc<Db>) {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    db.write(|tx| {
        // Root with child sessions, an old call and one unpriced call today.
        session(tx, "a1", None, None, "orchestrator")?;
        session(tx, "a1c", Some("a1"), None, "worker")?;
        session(tx, "a1g", Some("a1c"), None, "worker")?;
        usage(tx, "u1", "a1", 1_000, Some(0.5), "ok", 10)?;
        usage(tx, "u2", "a1c", 12_000, Some(0.25), "ok", 10)?;
        usage(tx, "u3", "a1c", 13_000, None, "ok", 10)?;
        usage(tx, "u4", "a1g", 14_000, Some(0.125), "ok", 10)?;
        // Root whose child spends today and whose limit was extended.
        session(tx, "b1", None, None, "orchestrator")?;
        session(tx, "b1c", Some("b1"), None, "worker")?;
        usage(tx, "u5", "b1", 1_000, Some(1.0), "ok", 10)?;
        usage(tx, "u6", "b1c", 16_000, Some(0.5), "ok", 10)?;
        ledger(tx, "l1", "b1", "limit", 5.0, 100)?;
        ledger(tx, "l2", "b1", "extend", 7.5, 200)?;
        // Handoff chain: only the last session spent today.
        session(tx, "h1", None, None, "orchestrator")?;
        session(tx, "h2", None, Some("h1"), "orchestrator")?;
        session(tx, "h3", None, Some("h2"), "orchestrator")?;
        usage(tx, "u7", "h2", 2_000, Some(0.25), "ok", 10)?;
        usage(tx, "u8", "h3", 17_000, Some(0.5), "ok", 10)?;
        // Paused root.
        session(tx, "p1", None, None, "orchestrator")?;
        usage(tx, "u9", "p1", 18_000, Some(2.0), "ok", 10)?;
        ledger(tx, "l3", "p1", "limit", 3.0, 100)?;
        ledger(tx, "l4", "p1", "pause", 3.0, 200)?;
        // Root with usage only before today and a root with no usage at all.
        session(tx, "old", None, None, "orchestrator")?;
        usage(tx, "u10", "old", 5_000, Some(9.0), "ok", 10)?;
        session(tx, "idle", None, None, "orchestrator")?;
        Ok(())
    })
    .unwrap();
    (dir, Arc::new(db))
}

#[test]
fn roots_since_returns_todays_roots_with_the_state_fields() {
    let (_dir, db) = fixture();
    let s = settings(10.0);
    let roots = budget::roots_since(&db, SINCE, &s).unwrap();
    let ids: Vec<&str> = roots.iter().map(|(id, _)| id.0.as_str()).collect();
    assert_eq!(ids, ["a1", "b1", "h1", "p1"]);
    for (id, state) in &roots {
        let want = budget::state(&db, id, &s).unwrap();
        assert_eq!(
            (state.limit_usd, state.spent_usd, state.unpriced_calls, state.paused),
            (want.limit_usd, want.spent_usd, want.unpriced_calls, want.paused),
            "state of {}",
            id.0
        );
    }
    let of = |name: &str| roots.iter().find(|(id, _)| id.0 == name).map(|(_, state)| state).unwrap();
    assert_eq!(of("a1").limit_usd, Some(10.0));
    assert_eq!((of("a1").spent_usd, of("a1").unpriced_calls, of("a1").paused), (0.875, 1, false));
    assert_eq!(of("b1").limit_usd, Some(7.5));
    assert_eq!((of("b1").spent_usd, of("b1").unpriced_calls, of("b1").paused), (1.5, 0, false));
    assert_eq!(of("h1").limit_usd, Some(10.0));
    assert_eq!((of("h1").spent_usd, of("h1").unpriced_calls, of("h1").paused), (0.75, 0, false));
    assert_eq!(of("p1").limit_usd, Some(3.0));
    assert_eq!((of("p1").spent_usd, of("p1").unpriced_calls, of("p1").paused), (2.0, 0, true));
    let later = budget::roots_since(&db, 100_000, &s).unwrap();
    assert!(later.is_empty());
    let none = budget::roots_since(&db, SINCE, &settings(0.0)).unwrap();
    assert_eq!(none.len(), 4);
    assert!(none.iter().all(|(_, state)| state.limit_usd.is_none()));
}
