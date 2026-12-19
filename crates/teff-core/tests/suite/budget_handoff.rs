use crate::subagents_kit as kit;
use crate::loop_common;
use crate::orchestrators_kit as okit;

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use kit::{Fleet, configure, direct_ask, open};
use loop_common::{Env, finish, run_turn, started, until};
use okit::{Router, command};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::lifecycle::budget;
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{Event, Role, SessionId};
use teff_core::session::Approvals;
use teff_core::stats::{self, Query, Scope, Source, Window};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_provider::fallback::ModelKey;
use teff_provider::{ProviderError, StreamEvent, Usage};
use teff_store::Db;

const WAIT: Duration = Duration::from_secs(30);

#[tokio::test]
async fn handoff_carries_the_previous_sessions_budget() {
    tokio::time::timeout(WAIT, async {
        let env = Env::new();
        configure(&env.home(), "manual", "", None);
        let o = open(
            &env.home(),
            &env.root,
            Fleet::single(Router::standard()),
            direct_ask(),
            Approvals::DenyAll,
            |_| {},
        );
        let (mut front, handle) = (o.front, o.handle);
        let (old, _) = started(&mut front).await;
        assert!(kit::errors(&run_turn(&mut front, "first").await).is_empty());
        let db = env.db();
        db.write(move |tx| {
            tx.execute(
                "UPDATE usage_log SET cost_usd=0.75 WHERE session_id=?1",
                [&old.0],
            )?;
            Ok(())
        })
        .unwrap();
        command(&mut front, "handoff-next", "continue").await;
        let events = until(&mut front, |e| {
            matches!(e, Event::OrchestratorSwitched { .. })
        })
        .await;
        assert!(kit::errors(&events).is_empty(), "{events:?}");
        let next = db
            .read(|c| {
                Ok(SessionId(c.query_row(
                    "SELECT id FROM sessions WHERE handoff_from IS NOT NULL",
                    [],
                    |r| r.get(0),
                )?))
            })
            .unwrap();
        let state = budget::state(&db, &next, &settings()).unwrap();
        assert_eq!(state.spent_usd, 0.75);
        finish(front, handle).await;
    })
    .await
    .expect("handoff finishes within its timeout");
}

fn settings() -> Settings {
    Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

fn insert_session(
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    parent: Option<&str>,
    from: Option<&str>,
) -> teff_store::Result<()> {
    tx.execute(
        "INSERT INTO sessions(id,parent_id,handoff_from,role,mode,output_style,created_at,updated_at)
         VALUES(?1,?2,?3,'orchestrator','manual','efficient',1,1)",
        rusqlite::params![id, parent, from],
    )?;
    Ok(())
}

fn insert_usage(
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    session: &str,
    cost: Option<f64>,
) -> teff_store::Result<()> {
    tx.execute(
        "INSERT INTO usage_log(id,session_id,turn,provider,model_requested,input,cost_usd,created_at)
         VALUES(?1,?2,1,'scripted','scripted-1',10,?3,1)",
        rusqlite::params![id, session, cost],
    )?;
    Ok(())
}

fn seeded(db: &Db) {
    db.write(|tx| {
        insert_session(tx, "old", None, None)?;
        insert_session(tx, "child", Some("old"), None)?;
        insert_session(tx, "next", None, Some("old"))?;
        insert_session(tx, "last", Some("next"), Some("next"))?;
        insert_session(tx, "other", None, None)?;
        insert_usage(tx, "u1", "old", Some(0.75))?;
        insert_usage(tx, "u2", "child", None)?;
        insert_usage(tx, "u3", "next", Some(0.25))?;
        insert_usage(tx, "u4", "last", None)?;
        insert_usage(tx, "u5", "other", Some(99.0))?;
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn handoff_link_is_present_at_session_insertion() {
    tokio::time::timeout(WAIT, async {
        let env = Env::new();
        configure(&env.home(), "manual", "", None);
        let o = open(
            &env.home(),
            &env.root,
            Fleet::single(Router::standard()),
            direct_ask(),
            Approvals::DenyAll,
            |_| {},
        );
        let (mut front, handle) = (o.front, o.handle);
        started(&mut front).await;
        assert!(kit::errors(&run_turn(&mut front, "first").await).is_empty());
        env.db()
            .write(|tx| {
                tx.execute_batch(
                    "CREATE TRIGGER require_handoff BEFORE INSERT ON sessions
                 WHEN NEW.role='orchestrator' AND NEW.handoff_from IS NULL
                 BEGIN SELECT RAISE(ABORT,'handoff link missing at insertion'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        command(&mut front, "handoff-next", "").await;
        let events = until(&mut front, |e| {
            matches!(e, Event::OrchestratorSwitched { .. } | Event::Error { .. })
        })
        .await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::OrchestratorSwitched { .. })),
            "{events:?}"
        );
        finish(front, handle).await;
    })
    .await
    .expect("handoff finishes within its timeout");
}

#[tokio::test]
async fn family_spend_counts_null_costs_once_and_terminates_on_cycles() {
    tokio::time::timeout(WAIT, async {
        let env = Env::new();
        let db = Db::open(&env.root.join("family.db")).unwrap();
        seeded(&db);
        db.write(|tx| {
            tx.execute("UPDATE sessions SET handoff_from='last' WHERE id='old'", [])?;
            Ok(())
        })
        .unwrap();
        let spend = budget::family_spend(&db, &SessionId("next".into())).unwrap();
        assert_eq!(spend.usd, 1.0);
        assert_eq!(spend.unpriced_calls, 2);
    })
    .await
    .expect("family query terminates");
}

#[tokio::test]
async fn budget_stats_json_and_trace_include_the_handoff_family() {
    tokio::time::timeout(WAIT, async {
        let env = Env::new();
        let db = Arc::new(Db::open(&env.root.join("reports.db")).unwrap());
        seeded(&db);
        let session = SessionId("next".into());
        let settings = settings();
        let models = StaticModels::new(Arc::new(ScriptedProvider::new(vec![])));
        let panel =
            teff_core::commands::budget_cmd::report(&db, &session, &settings, &models).unwrap();
        assert!(
            panel
                .sections
                .iter()
                .flat_map(|s| &s.rows)
                .any(|r| r.value == "2 calls unpriced, not counted")
        );
        let sources = [Source {
            project: "test".into(),
            db: db.clone(),
            settings: None,
        }];
        let query = Query {
            scope: Scope::Session(SessionId("old".into())),
            window: Window::All,
            now: SystemTime::now(),
        };
        let report = stats::report(&sources, &query, &settings).unwrap();
        assert!(
            stats::text(&report)
                .iter()
                .any(|l| l.contains("2 calls unpriced, not counted"))
        );
        let json = stats::json(&report, &[]);
        assert_eq!(json["unpriced_calls"], 2);
        assert_eq!(
            json["sections"]["spend"]["unpriced"],
            "2 calls unpriced, not counted"
        );
        let trace =
            teff_core::trace::collect::collect(&db, &SessionId("old".into()), &env.root).unwrap();
        assert_eq!(trace.session.children, 3);
        assert_eq!(trace.summary.cost_usd, 1.0);
    })
    .await
    .expect("reports finish within their timeout");
}

struct SelectedModels {
    inner: StaticModels,
    priced: bool,
}

impl Models for SelectedModels {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        let mut picked = self.inner.pick(role)?;
        if self.priced {
            picked.entry.price = Some(teff_provider::Price {
                input: 1.0,
                output: 2.0,
                cache_read: None,
                cache_write: None,
            });
        }
        Ok(picked)
    }

    fn report(&self, key: &ModelKey, error: &ProviderError) {
        self.inner.report(key, error);
    }

    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        self.priced.then_some(0.01)
    }
}

#[tokio::test]
async fn unpriced_policy_checks_the_selected_model_before_a_call() {
    tokio::time::timeout(WAIT, async {
        for (policy, priced, previous_cost, allowed) in [
            ("warn", false, false, true),
            ("block", false, false, false),
            ("block", true, false, true),
            ("block", false, true, true),
        ] {
            let env = Env::new();
            configure(
                &env.home(),
                "manual",
                "",
                Some(serde_json::json!({"budget": {"unpriced": policy}})),
            );
            let mut reply = text_reply("ok");
            reply[1] = StreamEvent::Usage(Usage {
                cost_usd: previous_cost.then_some(0.1),
                ..Default::default()
            });
            let provider = ScriptedProvider::new(vec![reply]);
            let models = Arc::new(SelectedModels {
                inner: StaticModels::new(Arc::new(provider.clone())),
                priced,
            });
            let o = open(
                &env.home(),
                &env.root,
                models,
                direct_ask(),
                Approvals::DenyAll,
                |_| {},
            );
            let (mut front, handle) = (o.front, o.handle);
            let (session, _) = started(&mut front).await;
            if previous_cost {
                env.db()
                    .write(move |tx| insert_usage(tx, "prior", &session.0, Some(0.1)))
                    .unwrap();
            }
            let events = run_turn(&mut front, "answer").await;
            assert_eq!(
                provider.requests().len(),
                usize::from(allowed),
                "{policy}, {priced}, {previous_cost}: {events:?}"
            );
            assert_eq!(kit::errors(&events).is_empty(), allowed, "{events:?}");
            finish(front, handle).await;
        }
    })
    .await
    .expect("policy checks finish within their timeout");
}

// Behaviour 1: the limit, extensions and pause belong to the family root.
#[tokio::test]
async fn a_descendant_checks_family_spend_against_the_root_limit() {
    let env = Env::new();
    let db = Db::open(&env.root.join("root-limit.db")).unwrap();
    db.write(|tx| {
        insert_session(tx, "p", None, None)?;
        insert_session(tx, "sub", Some("p"), None)?;
        insert_session(tx, "next", None, Some("p"))?;
        insert_usage(tx, "u1", "p", Some(6.0))?;
        tx.execute(
            "INSERT INTO budget_ledger(id,session_id,kind,amount_usd,spent_usd,created_at)
             VALUES('l1','p','extend',10.0,5.0,2)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let mut s = settings();
    s.workflow.budget.session_usd = 5.0;
    for id in ["p", "sub", "next"] {
        let state = budget::state(&db, &SessionId(id.into()), &s).unwrap();
        assert_eq!(state.limit_usd, Some(10.0), "{id}");
        assert_eq!(state.spent_usd, 6.0, "{id}");
        assert!(!state.paused, "{id}");
    }
    db.write(|tx| {
        tx.execute(
            "INSERT INTO budget_ledger(id,session_id,kind,amount_usd,spent_usd,created_at)
             VALUES('l2','p','pause',10.0,11.0,3)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    assert!(budget::state(&db, &SessionId("sub".into()), &s).unwrap().paused);
}

// Behaviour 1: stats and trace for one session cover it and its descendants only.
#[tokio::test]
async fn reports_for_a_session_exclude_its_parent_and_siblings() {
    let env = Env::new();
    let db = Arc::new(Db::open(&env.root.join("scope.db")).unwrap());
    db.write(|tx| {
        insert_session(tx, "p", None, None)?;
        insert_session(tx, "a", Some("p"), None)?;
        insert_session(tx, "b", Some("p"), None)?;
        insert_usage(tx, "u1", "p", Some(1.0))?;
        insert_usage(tx, "u2", "a", Some(2.0))?;
        insert_usage(tx, "u3", "b", Some(4.0))?;
        Ok(())
    })
    .unwrap();
    let trace = teff_core::trace::collect::collect(&db, &SessionId("a".into()), &env.root).unwrap();
    assert_eq!(trace.summary.cost_usd, 2.0);
    let sources = [Source { project: "test".into(), db: db.clone(), settings: None }];
    let query = Query { scope: Scope::Session(SessionId("a".into())), window: Window::All, now: SystemTime::now() };
    let rows = stats::calls(&sources, &query, &stats::CallFilter::All, 100).unwrap();
    assert_eq!(rows.len(), 1);
}

// Behaviour 2: only ok calls with usage and no cost are unpriced.
#[tokio::test]
async fn failed_and_usage_less_calls_are_not_unpriced() {
    let env = Env::new();
    let db = Arc::new(Db::open(&env.root.join("unpriced.db")).unwrap());
    db.write(|tx| {
        insert_session(tx, "s", None, None)?;
        insert_usage(tx, "ok-unpriced", "s", None)?;
        tx.execute(
            "INSERT INTO usage_log(id,session_id,turn,provider,model_requested,input,outcome,created_at)
             VALUES('failed','s',1,'scripted','scripted-1',0,'failed',1)",
            [],
        )?;
        tx.execute(
            "INSERT INTO usage_log(id,session_id,turn,provider,model_requested,input,outcome,created_at)
             VALUES('no-usage','s',1,'scripted','scripted-1',0,'ok',1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let session = SessionId("s".into());
    assert_eq!(budget::family_spend(&db, &session).unwrap().unpriced_calls, 1);
    let sources = [Source { project: "test".into(), db: db.clone(), settings: None }];
    let query = Query { scope: Scope::Session(session), window: Window::All, now: SystemTime::now() };
    let report = stats::report(&sources, &query, &settings()).unwrap();
    assert_eq!(stats::json(&report, &[])["unpriced_calls"], 1);
}
