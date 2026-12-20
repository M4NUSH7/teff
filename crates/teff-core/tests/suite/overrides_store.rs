//! Migration 0016 and the override rows (phase 13 unit 03).

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use futures_util::future::BoxFuture;
use teff_core::overrides::{IntentOracle, IntentRequest, OverrideGate, Refused, Resolution, RuleId, UserInputLog};
use teff_core::protocol::Role;
use teff_store::Db;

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
