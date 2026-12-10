use crate::commands_common;

use std::sync::Arc;

use commands_common::{Env, command, finish, menu_action, start};
use teff_core::commands::Command;
use teff_core::commands::budget_cmd::{BudgetCommand, BudgetReport, report};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{Event, Role, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_provider::fallback::ModelKey;
use teff_provider::{Effort, ProviderError, Usage};
use teff_store::Db;

struct ReadOnlyModels;

impl Models for ReadOnlyModels {
    fn pick(&self, _role: Role) -> Result<Picked, PickError> {
        panic!("a report must not pick a model")
    }

    fn report(&self, _key: &ModelKey, _error: &ProviderError) {
        panic!("a report must not update model health")
    }

    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        panic!("a report reads recorded costs")
    }

    fn effort(&self, role: Role) -> Option<Effort> {
        match role {
            Role::Implementor => Some(Effort::High),
            Role::Worker => Some(Effort::Medium),
            _ => None,
        }
    }

    fn set_override(&self, _role: Role, _key: Option<ModelKey>) -> Result<(), String> {
        panic!("a report must not change models")
    }

    fn set_effort(&self, _role: Role, _effort: Option<Effort>) -> Result<(), String> {
        panic!("a report must not change effort")
    }

    fn reload(&self, _settings: Arc<Settings>) {
        panic!("a report must not reload settings")
    }
}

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
    tx: &rusqlite::Transaction<'_>,
    id: &str,
    parent: Option<&str>,
) -> teff_store::Result<()> {
    tx.execute(
        "INSERT INTO sessions (id,parent_id,role,mode,output_style,created_at,updated_at)
         VALUES (?1,?2,'orchestrator','manual','efficient',0,0)",
        (id, parent),
    )?;
    Ok(())
}

fn fact(
    tx: &rusqlite::Transaction<'_>,
    sid: &str,
    turn: u32,
    detail: Option<&str>,
) -> teff_store::Result<()> {
    tx.execute(
        "INSERT INTO turn_facts (id,session_id,turn,seq,kind,detail,created_at)
         VALUES (?1,?2,?3,1,'turn',?4,0)",
        (format!("{sid}-f{turn}"), sid, turn, detail),
    )?;
    Ok(())
}

fn state(
    tx: &rusqlite::Transaction<'_>,
    sid: &str,
    turn: u32,
    prefix: &str,
    tools: &str,
) -> teff_store::Result<()> {
    tx.execute(
        "INSERT OR REPLACE INTO turn_state
         (session_id,turn,created_ms,role,mode,output_style,plan_enforce,prefix_sha,tools_sha,prefix_tokens,settings_sha)
         VALUES (?1,?2,0,'orchestrator','manual','efficient',0,?3,?4,0,'s')",
        (sid, turn, prefix, tools),
    )?;
    Ok(())
}

fn fixture() -> (tempfile::TempDir, Db, SessionId) {
    let temp = tempfile::tempdir().unwrap();
    let db = Db::open(&temp.path().join("teff.db")).unwrap();
    db.write(|tx| {
        session(tx, "s1", None)?;
        tx.execute(
            "INSERT INTO usage_log
             (id,session_id,turn,provider,model_requested,agent_type,input,output,reasoning,cache_read,cache_write,cost_usd,cache_miss,created_at)
             VALUES ('u1','s1',1,'p','m','worker',100,200,10,300,50,0.25,'expired',0),
                    ('u2','s1',2,'p','m','worker',50,100,20,0,0,0.125,'too_short',0),
                    ('u3','s1',3,'p','m','implementor',0,400,40,100,0,NULL,'expired',0)",
            [],
        )?;
        fact(tx, "s1", 1, Some(r#"{"narration_chars":2,"finding_chars":4,"stripped_chars":2,"continued":1}"#))?;
        fact(tx, "s1", 2, Some(r#"{"narration_chars":3,"stripped_chars":3,"continued":2}"#))?;
        fact(tx, "s1", 3, Some("{}"))?;
        fact(tx, "s1", 4, None)?;
        tx.execute(
            "INSERT INTO turn_facts (id,session_id,turn,seq,kind,detail,created_at)
             VALUES ('tool-fact','s1',4,2,'tool',?1,0)",
            [r#"{"narration_chars":999,"stripped_chars":999,"continued":999}"#],
        )?;
        state(tx, "s1", 1, "a", "x")?;
        state(tx, "s1", 2, "b", "x")?;
        state(tx, "s1", 3, "b", "x")?;
        Ok(())
    }).unwrap();
    (temp, db, SessionId("s1".into()))
}

fn rows<'a>(report: &'a BudgetReport, title: &str) -> Vec<(&'a str, &'a str, &'a str)> {
    report
        .sections
        .iter()
        .find(|section| section.title == title)
        .unwrap()
        .rows
        .iter()
        .map(|row| (row.item.as_str(), row.value.as_str(), row.note.as_str()))
        .collect()
}

#[test]
fn every_fixture_row_matches_hand_computed_values() {
    let (_temp, db, sid) = fixture();
    let r = report(&db, &sid, &settings(10.0), &ReadOnlyModels).unwrap();
    assert_eq!(
        r.sections
            .iter()
            .map(|section| section.title)
            .collect::<Vec<_>>(),
        ["Spend", "Output by role", "Narration", "Cache", "Prefix"]
    );
    assert_eq!(
        rows(&r, "Spend"),
        [
            ("session", "$0.38 of $10.00", ""),
            ("state", "running", ""),
            ("all projects", "$0.38", ""),
            ("unpriced", "1 calls unpriced, not counted", ""),
        ]
    );
    assert_eq!(
        rows(&r, "Output by role"),
        [
            (
                "implementor",
                "1 calls, 400 out, 40 reasoning tokens",
                "catalogue max; effort high"
            ),
            (
                "worker",
                "2 calls, 300 out, 30 reasoning tokens",
                "cap 8192; effort medium"
            ),
        ]
    );
    assert_eq!(
        rows(&r, "Narration"),
        [
            ("text between tool calls", "5 of 9 characters (56%)", ""),
            ("dropped from history", "5", ""),
            ("continues", "3", ""),
            ("strip", "on", ""),
        ]
    );
    assert_eq!(
        rows(&r, "Cache"),
        [
            ("hit", "67%", ""),
            ("expired", "2", ""),
            ("too_short", "1", "")
        ]
    );
    assert_eq!(
        rows(&r, "Prefix"),
        [("changes", "1", ""), ("turn 2", "prefix", "")]
    );
}

#[test]
fn empty_session_has_only_three_sections_and_zero_metrics() {
    let temp = tempfile::tempdir().unwrap();
    let db = Db::open(&temp.path().join("teff.db")).unwrap();
    let r = report(
        &db,
        &SessionId("missing' OR 1=1 --".into()),
        &settings(0.0),
        &ReadOnlyModels,
    )
    .unwrap();
    assert_eq!(
        r.sections
            .iter()
            .map(|section| section.title)
            .collect::<Vec<_>>(),
        ["Spend", "Narration", "Prefix"]
    );
    assert_eq!(
        rows(&r, "Spend"),
        [
            ("session", "$0.00, no limit", ""),
            ("state", "running", ""),
            ("all projects", "$0.00", ""),
        ]
    );
    assert_eq!(
        rows(&r, "Narration"),
        [
            ("text between tool calls", "0 of 0 characters (0%)", ""),
            ("dropped from history", "0", ""),
            ("continues", "0", ""),
            ("strip", "on", ""),
        ]
    );
    assert_eq!(rows(&r, "Prefix"), [("changes", "0", "")]);
}

#[test]
fn spend_obeys_limits_ledger_pause_and_no_limit() {
    let (_temp, db, sid) = fixture();
    assert_eq!(
        rows(
            &report(&db, &sid, &settings(0.0), &ReadOnlyModels).unwrap(),
            "Spend"
        )[0]
        .1,
        "$0.38, no limit"
    );
    db.write(|tx| {
        for (id, kind, amount) in [
            ("l", "limit", 0.5),
            ("e", "extend", 2.0),
            ("p", "pause", 2.0),
        ] {
            tx.execute(
                "INSERT INTO budget_ledger (id,session_id,kind,amount_usd,spent_usd,created_at)
                        VALUES (?1,'s1',?2,?3,0.375,0)",
                (id, kind, amount),
            )?;
        }
        Ok(())
    })
    .unwrap();
    let r = report(&db, &sid, &settings(1.0), &ReadOnlyModels).unwrap();
    assert_eq!(rows(&r, "Spend")[0].1, "$0.38 of $2.00");
    assert_eq!(rows(&r, "Spend")[1].1, "paused");
    db.write(|tx| {
        tx.execute(
            "INSERT INTO budget_ledger VALUES ('r','s1','resume',2,0.375,1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        rows(
            &report(&db, &sid, &settings(1.0), &ReadOnlyModels).unwrap(),
            "Spend"
        )[1]
        .1,
        "running"
    );
}

#[test]
fn unrelated_sessions_are_isolated_and_children_only_add_spend() {
    let (_temp, db, sid) = fixture();
    let before = report(&db, &sid, &settings(10.0), &ReadOnlyModels).unwrap();
    db.write(|tx| {
        session(tx, "other", None)?;
        session(tx, "child", Some("s1"))?;
        for (id, cost) in [("other", 50.0), ("child", 1.0)] {
            tx.execute("INSERT INTO usage_log (id,session_id,turn,provider,model_requested,agent_type,input,output,cache_read,cost_usd,cache_miss,created_at)
                        VALUES (?1,?1,1,'p','m','utility',9999,9999,9999,?2,'other',0)", (id, cost))?;
            fact(tx, id, 1, Some(r#"{"narration_chars":9999,"stripped_chars":9999,"continued":9999}"#))?;
            state(tx, id, 1, "other-a", "other-x")?;
            state(tx, id, 2, "other-b", "other-y")?;
        }
        Ok(())
    }).unwrap();
    let after = report(&db, &sid, &settings(10.0), &ReadOnlyModels).unwrap();
    assert_eq!(after.sections[1..], before.sections[1..]);
    assert_eq!(
        rows(&after, "Spend"),
        [
            ("session", "$1.38 of $10.00", ""),
            ("state", "running", ""),
            ("all projects", "$51.38", ""),
            ("unpriced", "1 calls unpriced, not counted", ""),
        ]
    );
    let unknown = report(
        &db,
        &SessionId("s1' OR 1=1 --".into()),
        &settings(0.0),
        &ReadOnlyModels,
    )
    .unwrap();
    assert_eq!(unknown.sections.len(), 3);
    assert_eq!(rows(&unknown, "Spend")[0].1, "$0.00, no limit");
}

#[test]
fn percentages_round_and_missing_values_and_small_costs_render() {
    let (_temp, db, sid) = fixture();
    db.write(|tx| {
        tx.execute("DELETE FROM turn_facts", [])?;
        fact(
            tx,
            "s1",
            1,
            Some(r#"{"narration_chars":1,"finding_chars":7,"stripped_chars":2,"continued":1}"#),
        )?;
        fact(
            tx,
            "s1",
            2,
            Some(r#"{"finding_chars":8,"stripped_chars":4,"continued":2}"#),
        )?;
        tx.execute(
            "UPDATE usage_log SET cost_usd=NULL,input=0,cache_read=0,cache_write=0",
            [],
        )?;
        tx.execute("UPDATE usage_log SET cost_usd=0.0012 WHERE id='u1'", [])?;
        Ok(())
    })
    .unwrap();
    let mut cfg = settings(0.0);
    cfg.workflow.output.narration = "keep".into();
    cfg.workflow.output.max_output.worker = 123;
    let r = report(&db, &sid, &cfg, &ReadOnlyModels).unwrap();
    assert_eq!(
        rows(&r, "Narration"),
        [
            ("text between tool calls", "1 of 16 characters (6%)", ""),
            ("dropped from history", "6", ""),
            ("continues", "3", ""),
            ("strip", "off", ""),
        ]
    );
    assert_eq!(rows(&r, "Spend")[0].1, "$0.0012, no limit");
    assert_eq!(rows(&r, "Cache")[0].1, "0%");
    assert_eq!(rows(&r, "Output by role")[1].2, "cap 123; effort medium");
}

#[test]
fn prefix_changes_compare_adjacent_turns_and_show_last_five() {
    let (_temp, db, sid) = fixture();
    db.write(|tx| {
        state(tx, "s1", 2, "a", "x")?;
        state(tx, "s1", 3, "a", "x")?;
        Ok(())
    })
    .unwrap();
    assert_eq!(
        rows(
            &report(&db, &sid, &settings(0.0), &ReadOnlyModels).unwrap(),
            "Prefix"
        ),
        [("changes", "0", "")]
    );
    db.write(|tx| {
        for (turn, prefix, tools) in [
            (2, "b", "x"),
            (3, "b", "y"),
            (4, "c", "z"),
            (5, "d", "z"),
            (6, "d", "w"),
            (7, "e", "q"),
            (8, "e", "q"),
        ] {
            state(tx, "s1", turn, prefix, tools)?;
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        rows(
            &report(&db, &sid, &settings(0.0), &ReadOnlyModels).unwrap(),
            "Prefix"
        ),
        [
            ("changes", "6", ""),
            ("turn 3", "tools", ""),
            ("turn 4", "both", ""),
            ("turn 5", "prefix", ""),
            ("turn 6", "tools", ""),
            ("turn 7", "both", ""),
        ]
    );
}

fn table_counts(db: &Db) -> Vec<(String, i64)> {
    db.flush().unwrap();
    db.read(|c| {
        let mut stmt = c.prepare("SELECT name FROM sqlite_schema WHERE type=?1 ORDER BY name")?;
        let names = stmt
            .query_map(["table"], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        names
            .into_iter()
            // start_index writes recall_meta and recall_tri*, the code index build writes its own tables, both in the background.
            .filter(|name| name != "recall_meta" && !name.starts_with("recall_tri"))
            .filter(|name| !name.starts_with("index_") && !name.starts_with("symbols") && name != "edges")
            .map(|name| {
                let quoted = name.replace('"', "\"\"");
                let count =
                    c.query_row(&format!("SELECT COUNT(*) FROM \"{quoted}\""), [], |row| {
                        row.get(0)
                    })?;
                Ok((name, count))
            })
            .collect()
    })
    .unwrap()
}

#[tokio::test]
async fn command_reopens_one_read_only_menu_and_changes_no_table_counts() {
    let env = Env::new();
    let (mut front, handle) = engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        |b| {
            b.models(Arc::new(ReadOnlyModels));
        },
    );
    let (sid, _) = start(&mut front).await;
    let db = env.db();
    db.write(move |tx| {
        tx.execute("INSERT INTO usage_log (id,session_id,turn,provider,model_requested,agent_type,created_at)
                    VALUES ('call',?1,1,'p','m','utility',0)", [&sid.0])?;
        Ok(())
    }).unwrap();
    let before = table_counts(&db);
    for _ in 0..2 {
        // The engine sends Orchestrators after the command list, so the first fence collects it.
        let events: Vec<_> = command(&mut front, "budget", "")
            .await
            .into_iter()
            .filter(|e| !matches!(e, Event::Orchestrators { .. } | Event::StatusNote { .. }))
            .collect();
        assert_eq!(events.len(), 1, "{events:?}");
        let Event::Menu {
            menu,
            title,
            columns,
            rows,
            keys,
            footer,
            selected,
            search,
            empty,
        } = &events[0]
        else {
            panic!("expected budget menu: {events:?}");
        };
        assert_eq!(menu, "budget");
        assert_eq!(title, "budget");
        assert_eq!(columns, &["ITEM", "VALUE", "NOTE"]);
        assert_eq!(keys, &[teff_core::commands::menu_key("esc", "close")]);
        assert_eq!(
            footer.as_deref(),
            Some("read-only; limits are set in workflow.json")
        );
        assert!(selected.is_none());
        assert!(search.is_none() && empty.is_none());
        assert_eq!(
            rows.iter()
                .filter(|row| row.dim)
                .map(|row| row.cells[0].as_str())
                .collect::<Vec<_>>(),
            ["Spend", "Output by role", "Narration", "Cache", "Prefix"]
        );
        assert!(rows.iter().all(|row| row.cells.len() == 3));
        assert!(rows.iter().any(|row| !row.dim
            && row.cells[0] == "utility"
            && row.cells[2] == "cap 1024; effort --"));
        assert_eq!(table_counts(&db), before);
        let closed = menu_action(&mut front, "budget", None, "esc", None).await;
        assert_eq!(closed.len(), 1);
        assert!(matches!(&closed[0], Event::MenuClosed { menu } if menu == "budget"));
    }
    assert_eq!(table_counts(&db), before);
    finish(front, handle).await;
}

#[tokio::test]
async fn command_is_registered_with_the_contract_summary_and_orchestrator_guard() {
    let spec = BudgetCommand::default();
    assert!(spec.spec().orchestrator_only);
    assert_eq!(spec.spec().usage, "/budget");
    let env = Env::new();
    let (mut front, handle) = engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        |_| {},
    );
    let (_, events) = start(&mut front).await;
    let Event::CommandList { commands } = events.last().unwrap() else {
        panic!("no command list")
    };
    let budget = commands
        .iter()
        .find(|command| command.name == "budget")
        .expect("registered /budget");
    assert_eq!(budget.summary, "Show spend, output caps and cache health");
    assert!(budget.summary.chars().count() <= 60);
    finish(front, handle).await;
}
