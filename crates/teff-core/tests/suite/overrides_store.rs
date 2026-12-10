//! Migration 0016 and the override rows (phase 13 unit 03).

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use futures_util::future::BoxFuture;
use teff_core::overrides::{IntentOracle, IntentRequest, OverrideGate, Refused, Resolution, RuleId, UserInputLog};
use teff_core::protocol::Role;
use teff_store::Db;

// The first fifteen entries of the project list, in list order.
const V15: [&str; 15] = [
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
];

fn version_15(path: &Path) {
    let c = rusqlite::Connection::open(path).unwrap();
    for sql in V15 {
        c.execute_batch(sql).unwrap();
    }
    c.pragma_update(None, "user_version", 15).unwrap();
}

fn insert(db: &Db, id: &str, path: &str, outcome: &str, judge: Option<&str>, expires: Option<i64>) -> teff_store::Result<()> {
    let (id, path, outcome, judge) = (id.to_string(), path.to_string(), outcome.to_string(), judge.map(str::to_string));
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO overrides (id, session_id, rule, action_hash, action, path, user_text, judge_answer,
            outcome, created_at, expires_at) VALUES (?1,'s','git.push.kind','h','git push',?2,NULL,?3,?4,?5,?6)",
            rusqlite::params![id, path, judge, outcome, 1_000, expires],
        )?;
        Ok(())
    })
}

#[test]
fn version_15_upgrades_and_the_table_checks_its_values() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    version_15(&path);
    let db = Db::open(&path).unwrap();

    insert(&db, "a", "A", "used", Some("yes"), None).unwrap();
    insert(&db, "b", "B", "asked", Some("skipped"), None).unwrap();
    insert(&db, "c", "command", "granted", None, Some(5)).unwrap();
    assert!(insert(&db, "d", "Z", "used", None, None).is_err());
    assert!(insert(&db, "e", "A", "x", None, None).is_err());
    assert!(insert(&db, "f", "A", "used", Some("maybe"), None).is_err());
    assert!(insert(&db, "a", "A", "used", None, None).is_err(), "ids are unique");

    let version: i64 = db.read(|c| Ok(c.query_row("PRAGMA user_version", [], |r| r.get(0))?)).unwrap();
    let files = std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-store/src/migrations"))
        .unwrap()
        .filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "sql"))
        .count();
    assert_eq!(version, files as i64);
    let index: i64 = db
        .read(|c| {
            Ok(c.query_row("SELECT count(*) FROM sqlite_master WHERE type='index' AND name='overrides_session'", [], |r| r.get(0))?)
        })
        .unwrap();
    assert_eq!(index, 1);
}

struct Yes;

impl IntentOracle for Yes {
    fn authorises<'a>(&'a self, _req: IntentRequest<'a>) -> BoxFuture<'a, Option<bool>> {
        Box::pin(async { Some(true) })
    }
}

fn gate_with(db: &Arc<Db>, clock: &Arc<AtomicI64>) -> OverrideGate {
    let gate = OverrideGate::new(Some(db.clone()), Arc::new(UserInputLog::new()));
    gate.set_intent(Arc::new(Yes));
    let clock = clock.clone();
    gate.set_clock(Arc::new(move || clock.load(Ordering::SeqCst)));
    gate
}

#[test]
fn recent_shows_an_old_granted_row_as_expired() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    let clock = Arc::new(AtomicI64::new(10_000));
    let gate = gate_with(&db, &clock);
    insert(&db, "old", "command", "granted", Some("yes"), Some(5_000)).unwrap();
    insert(&db, "new", "command", "granted", Some("yes"), Some(20_000)).unwrap();
    insert(&db, "used", "A", "used", Some("yes"), Some(5_000)).unwrap();
    let rows = gate.recent(10);
    let outcome = |id: &str| rows.iter().find(|r| r.id == id).unwrap().outcome.clone();
    assert_eq!(outcome("old"), "expired");
    assert_eq!(outcome("new"), "granted");
    assert_eq!(outcome("used"), "used");
    assert_eq!(gate.recent(2).len(), 2);
}

#[tokio::test]
async fn the_next_sweep_writes_the_expiry_and_use_to_the_row() {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    let clock = Arc::new(AtomicI64::new(1_000));
    let gate = gate_with(&db, &clock);
    let r = Refused {
        rule: RuleId::GitPushKind,
        action: "git push origin x".into(),
        command: Some("git push origin x".into()),
        paths: vec![],
        detail: String::new(),
    };
    let raw = |db: &Db| -> Vec<(String, String, Option<i64>, Option<i64>)> {
        db.flush().unwrap();
        db.read(|c| {
            let mut s = c.prepare("SELECT path, outcome, expires_at, used_at FROM overrides ORDER BY created_at, id")?;
            Ok(s.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?.collect::<Result<_, _>>()?)
        })
        .unwrap()
    };

    assert!(matches!(gate.resolve(&r, Role::Orchestrator, Some("s")).await, Resolution::Ask { .. }));
    gate.grant_from_command(1, "yes push it").await.unwrap();
    let rows = raw(&db);
    assert_eq!(rows[1], ("command".to_string(), "granted".to_string(), Some(601_000), None));

    clock.store(700_000, Ordering::SeqCst);
    assert!(matches!(gate.resolve(&r, Role::Orchestrator, Some("s")).await, Resolution::Ask { .. }));
    let rows = raw(&db);
    assert_eq!(rows[1].1, "expired");
    assert!(rows[1].3.is_none());

    // A token used in time records when.
    clock.store(800_000, Ordering::SeqCst);
    gate.grant_from_command(1, "yes push it").await.unwrap();
    clock.store(801_000, Ordering::SeqCst);
    assert!(matches!(gate.resolve(&r, Role::Orchestrator, Some("s")).await, Resolution::Granted { .. }));
    let rows = raw(&db);
    let used: Vec<_> = rows.iter().filter(|r| r.1 == "used").collect();
    assert_eq!(used.len(), 1);
    assert_eq!(used[0].3, Some(801_000));
}
