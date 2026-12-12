use crate::commands_common;

use commands_common::*;
use teff_core::commands::Command;
use teff_core::gate::view::judge::{StoredTier, overview_line, section, section_with_patterns, stored_tiers};
use teff_core::judge_privacy::destination;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_gate::ask::{JudgeStatus, TierCount, Use};
use teff_gate::judge::{JudgeMode, Tier};
use teff_store::Db;

fn status(mode: JudgeMode) -> JudgeStatus {
    JudgeStatus { mode, tiers: match mode { JudgeMode::Auto => vec![Tier::Remote, Tier::Scripted], _ => vec![] }, remote: Some(("mock".into(), "judge-model".into())), leaves_machine: mode == JudgeMode::Auto }
}

#[test]
fn overview_and_section_goldens_cover_remote_scripted_and_off() {
    let live = [(Use::NeedsPlan, TierCount { remote: 10, laya: 2, fallback: 0, remote_unknown: 2, laya_unknown: 1, scripted: 0, scripted_unknown: 0 })];
    let stored = [StoredTier { use_no: 1, judge: "remote".into(), questions: 4, unknown: 1 }];
    let remote = status(JudgeMode::Auto);
    assert_eq!(destination(&remote).as_deref(), Some("mock/judge-model"));
    assert_eq!(overview_line(&remote, true), "judge   auto: remote mock/judge-model   cards leave this machine");
    assert_eq!(section_with_patterns(&remote, &live, &stored, 14, true, 2), [
        "judge  mode auto   consent yes   redact: 2 user patterns, 14 redactions this session",
        "tiers  remote mock/judge-model (cards leave this machine)  then use fallback",
        "this session", "use  questions  remote  scripted  fallback  remote unknown  scripted unknown",
        "1    12         10      2         0         20%             50%",
        "last 7 days", "use  questions  remote  scripted  fallback  remote unknown  scripted unknown",
        "1    4          4       0         0         25%             -",
    ]);
    {
        let (mode, overview, tiers) = (JudgeMode::Off, "judge   no judge: rules and fallbacks   nothing leaves this machine", "tiers  no judge: rules and fallbacks; nothing leaves this machine");
        let state = status(mode);
        assert_eq!(destination(&state), None);
        assert_eq!(overview_line(&state, false), overview);
        assert_eq!(section(&state, &[], &[], 0, false), vec![
            format!("judge  mode {}   consent no   redact: 0 user patterns, 0 redactions this session", mode.as_str()),
            tiers.into(), "this session".into(),
            "use  questions  remote  scripted  fallback  remote unknown  scripted unknown".into(),
            "  no questions".into(), "last 7 days".into(),
            "use  questions  remote  scripted  fallback  remote unknown  scripted unknown".into(),
            "  no questions".into(),
        ]);
    }
    let rows = section(&remote, &[(Use::Scope, TierCount { fallback: 1, ..Default::default() })], &[], 0, true);
    assert_eq!(rows[4], "3    1          0       0         1         -               -");
    assert!(!overview_line(&remote, false).contains("cards leave"));
}

fn seed(db: &Db) {
    db.write(|tx| {
        let now = teff_store::now_ms();
        for (id, use_no, tier, decoded, at) in [
            ("r1", 1, "remote", "\"unknown\"", now), ("r2", 1, "remote", "true", now),
            ("l1", 1, "laya", "\"unknown\"", now), ("f1", 3, "fallback", "\"unknown\"", now),
            ("old", 1, "remote", "\"unknown\"", now - 8 * 24 * 60 * 60 * 1000),
        ] {
            tx.execute("INSERT INTO laya_answers (id,use_no,card_sha,card,question,kind,options,probabilities,decoded,checkpoint,cached,created_at,judge)
                VALUES (?1,?2,'sha','card','q','noul','[]','[]',?3,'none',0,?4,?5)", rusqlite::params![id, use_no, decoded, at, tier])?;
        }
        Ok(())
    }).unwrap();
}

#[test]
fn stored_counts_group_by_use_and_tier_and_exclude_older_than_seven_days() {
    let temp = tempfile::tempdir().unwrap();
    let db = Db::open(&temp.path().join("teff.db")).unwrap();
    seed(&db);
    assert_eq!(stored_tiers(&db, teff_store::now_ms() - 7 * 24 * 60 * 60 * 1000).unwrap(), [
        StoredTier { use_no: 1, judge: "laya".into(), questions: 1, unknown: 1 },
        StoredTier { use_no: 1, judge: "remote".into(), questions: 2, unknown: 1 },
        StoredTier { use_no: 3, judge: "fallback".into(), questions: 1, unknown: 1 },
    ]);
}

#[tokio::test]
async fn gate_judge_and_overview_use_migrated_database_and_offer_judge_hint() {
    let env = Env::new();
    let provider = ScriptedProvider::new(vec![]);
    let (mut front, handle) = engine_with(&env.root, provider.clone(), Approvals::Interactive, |_| {});
    start(&mut front).await;
    seed(&env.db());
    let events = command(&mut front, "gate", "judge").await;
    assert!(errors(&events).is_empty());
    let lines = findings(&events).join("\n");
    for text in ["judge  mode", "this session", "last 7 days", "50%"] { assert!(lines.contains(text), "{lines}"); }
    let events = command(&mut front, "gate", "").await;
    assert!(errors(&events).is_empty());
    assert!(findings(&events).iter().any(|line| line.contains("judge   ") && line.contains("nothing leaves this machine")));
    let command = teff_core::gate::view::GateCommand::default();
    assert!(command.spec().args.iter().any(|arg| arg == "judge"));
    assert!(command.spec().usage.contains("judge"));
    assert!(provider.requests().is_empty());
    finish(front, handle).await;
}

#[test]
fn the_cascade_line_sums_the_uses() {
    use teff_gate::ask::CascadeCount;
    use teff_core::gate::view::judge::cascade_line;
    assert_eq!(cascade_line(&[]), "cascade  0 unsure, 0 resolved by the reviewer, 0 left unknown");
    let counts = [
        (Use::Coverage, CascadeCount { unsure: 3, resolved: 2, unresolved: 1 }),
        (Use::Scope, CascadeCount { unsure: 4, resolved: 1, unresolved: 3 }),
    ];
    assert_eq!(cascade_line(&counts), "cascade  7 unsure, 3 resolved by the reviewer, 4 left unknown");
    // The tier table has no cascade column.
    let table = section(&status(JudgeMode::Auto), &[(Use::NeedsPlan, TierCount { remote: 1, ..Default::default() })], &[], 0, true);
    assert!(table.iter().all(|line| !line.starts_with("cascade")));
}

#[tokio::test]
async fn gate_judge_shows_the_cascade_line_after_the_tiers() {
    let env = Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;
    let events = command(&mut front, "gate", "judge").await;
    assert!(errors(&events).is_empty());
    let lines = findings(&events);
    let at = lines.iter().position(|line| line.starts_with("cascade  ")).expect("a cascade line");
    assert!(lines[at - 1].starts_with("tiers  "), "{lines:?}");
    assert!(lines[at].ends_with("left unknown"), "{lines:?}");
    assert!(lines[at + 1].starts_with("this session"), "{lines:?}");
    finish(front, handle).await;
}
