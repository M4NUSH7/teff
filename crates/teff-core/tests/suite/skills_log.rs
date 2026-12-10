//! The invocation log: rows with the SKILL.md hash, the outcome set at turn end, and the
//! counts `/skills` shows.

use crate::tools_common;
use crate::skills_support as support;

use support::*;
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::hooks::{Hook, HookEvent, HookKind};
use teff_core::skills::{How, InvocationLog, Skills, usage};
use teff_store::TeffHome;
use tools_common::Env;

fn outcomes(env: &Env) -> Vec<(u32, String, Option<String>)> {
    env.db.flush().unwrap();
    env.db
        .read(|c| {
            let mut stmt = c.prepare("SELECT turn, how, outcome FROM skill_invocations ORDER BY turn, rowid")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap()
}

#[tokio::test]
async fn the_outcome_is_error_when_the_turn_has_a_fact_with_an_error_else_ok() {
    let env = Env::new();
    let home = TeffHome::at(env.home.clone());
    install_valid(&home);
    let (skills, _) = Skills::load(&home, &env.root, &[]);
    let docker = skills.get("docker-compose").unwrap();
    let session = env.cx("c").session;
    let log = InvocationLog::new(Some(env.db.clone()));
    log.record(&session, 1, docker, How::Auto);
    log.record(&session, 2, docker, How::Model);
    log.record(&session, 3, docker, How::User);
    let facts = Facts::new(env.db.clone());
    facts.record(&session, 2, Fact { error: Some("boom".into()), ..Fact::new(FactKind::Tool) });
    facts.record(&session, 3, Fact { exit_code: Some(0), ..Fact::new(FactKind::Tool) });
    assert_eq!(outcomes(&env), [(1, "auto".to_string(), None), (2, "model".into(), None), (3, "user".into(), None)]);

    assert!(log.wants(HookKind::TurnEnd, None) && !log.wants(HookKind::PostTool, Some("read")));
    for turn in 1..=3 {
        log.run(&HookEvent::TurnEnd { session: session.clone(), turn }).await;
    }
    assert_eq!(
        outcomes(&env),
        [(1, "auto".to_string(), Some("ok".to_string())), (2, "model".into(), Some("error".into())), (3, "user".into(), Some("ok".into()))]
    );
}

#[tokio::test]
async fn a_settled_row_keeps_its_outcome() {
    let env = Env::new();
    let home = TeffHome::at(env.home.clone());
    install_valid(&home);
    let (skills, _) = Skills::load(&home, &env.root, &[]);
    let session = env.cx("c").session;
    let log = InvocationLog::new(Some(env.db.clone()));
    log.record(&session, 1, skills.get("docker-compose").unwrap(), How::Auto);
    log.run(&HookEvent::TurnEnd { session: session.clone(), turn: 1 }).await;
    Facts::new(env.db.clone()).record(&session, 1, Fact { error: Some("late".into()), ..Fact::new(FactKind::Tool) });
    log.run(&HookEvent::TurnEnd { session, turn: 1 }).await;
    assert_eq!(outcomes(&env), [(1, "auto".to_string(), Some("ok".to_string()))]);
}

#[tokio::test]
async fn usage_counts_invocations_and_gives_the_latest_outcome_per_skill() {
    let env = Env::new();
    let home = TeffHome::at(env.home.clone());
    install_valid(&home);
    let (skills, _) = Skills::load(&home, &env.root, &[]);
    let session = env.cx("c").session;
    let log = InvocationLog::new(Some(env.db.clone()));
    for turn in 1..=2 {
        log.record(&session, turn, skills.get("docker-compose").unwrap(), How::Model);
    }
    log.record(&session, 3, skills.get("git-rebase").unwrap(), How::Auto);
    let facts = Facts::new(env.db.clone());
    facts.record(&session, 2, Fact { error: Some("boom".into()), ..Fact::new(FactKind::Tool) });
    for turn in 1..=3 {
        log.run(&HookEvent::TurnEnd { session: session.clone(), turn }).await;
    }
    let used = usage(&env.db).unwrap();
    assert_eq!(used["docker-compose"].count, 2);
    assert_eq!(used["docker-compose"].last.as_deref(), Some("error"));
    assert_eq!((used["git-rebase"].count, used["git-rebase"].last.as_deref()), (1, Some("ok")));
    assert!(!used.contains_key("redis-caching"));
}

#[test]
fn without_a_store_nothing_is_logged_and_nothing_fails() {
    let env = Env::new();
    let home = TeffHome::at(env.home.clone());
    install_valid(&home);
    let (skills, _) = Skills::load(&home, &env.root, &[]);
    InvocationLog::new(None).record(&env.cx("c").session, 1, skills.get("docker-compose").unwrap(), How::Auto);
}

#[tokio::test]
async fn a_failed_turn_settles_its_open_rows_as_error_without_a_fact_and_leaves_the_others() {
    let env = Env::new();
    let home = TeffHome::at(env.home.clone());
    install_valid(&home);
    let (skills, _) = Skills::load(&home, &env.root, &[]);
    let docker = skills.get("docker-compose").unwrap();
    let session = env.cx("c").session;
    let log = InvocationLog::new(Some(env.db.clone()));
    log.record(&session, 1, docker, How::Auto);
    log.record(&session, 2, docker, How::Model);
    log.fail(&session, 1);
    for turn in 1..=2 {
        log.run(&HookEvent::TurnEnd { session: session.clone(), turn }).await;
    }
    assert_eq!(outcomes(&env), [(1, "auto".to_string(), Some("error".to_string())), (2, "model".into(), Some("ok".into()))]);
}
