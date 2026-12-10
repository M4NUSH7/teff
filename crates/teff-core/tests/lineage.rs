//! 19/08 lineage: the commits table, response ids on usage rows, run columns, routing columns,
//! `teff trace --commit`, and `n/a` for unknown cache writes.

mod loop_common;
#[path = "subagents_kit.rs"]
mod kit;
#[path = "workflow_kit.rs"]
mod wk;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;
use kit::*;
use loop_common::*;
use serde_json::{Value, json};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::protocol::{Event, Role};
use teff_core::session::Approvals;
use teff_core::stats::{self, Query, Scope, Source, Window};
use teff_core::testing::{ScriptedProvider, text_reply};
use teff_core::trace::collect::{commit_lineage, open_readonly};
use teff_core::workflow::{GitFlow, RoutedTask, TaskReport};
use teff_gate::ask::Use;
use teff_gate::plan::{Plan, TaskPlan};
use teff_provider::{StopReason, StreamEvent, Usage};
use teff_store::Db;

fn plan_ask() -> Ask {
    Arc::new(|use_, _, _| match use_ {
        Use::NeedsPlan => wk::choice(2),
        Use::Coverage | Use::Scope | Use::Requirement => wk::noul(0.9, true),
        Use::ReturnValid => noul(true),
        _ => unsure(),
    })
}

fn is_hex_sha256(text: &str) -> bool {
    text.len() == 64 && text.chars().all(|c| c.is_ascii_hexdigit())
}

// ---------------------------------------------------------------------------------------------
// Behaviour 1: migration 0020

fn columns(db: &Db, table: &'static str) -> Vec<String> {
    db.read(|c| {
        let mut stmt = c.prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))?;
        Ok(stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .unwrap()
}

fn indexes(db: &Db, table: &'static str) -> Vec<String> {
    db.read(|c| {
        let mut stmt = c.prepare(&format!("SELECT name FROM pragma_index_list('{table}')"))?;
        Ok(stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .unwrap()
}

#[test]
fn migration_0020_creates_the_commits_table_and_the_lineage_columns() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("p").join("teff.db")).unwrap();
    let has = |table: &'static str, names: &[&str]| {
        let found = columns(&db, table);
        for name in names {
            assert!(found.iter().any(|f| f == name), "{table}.{name} missing from {found:?}");
        }
    };
    has("commits", &["sha", "parent_sha", "branch", "session_id", "turn", "run_id", "decision_id", "paths", "subject", "made_by_teff", "at"]);
    has("usage_log", &["response_id", "cache_write_known"]);
    has("subagent_runs", &["tool_call_id", "inputs_hash", "attempt"]);
    has("routing_outcomes", &["model", "tokens", "cost_usd"]);
    let found = indexes(&db, "commits");
    assert!(found.iter().any(|n| n == "commits_session"), "{found:?}");
    assert!(found.iter().any(|n| n == "commits_paths"), "{found:?}");
    assert_eq!(rows(&db, "SELECT name FROM pragma_table_info('subagent_runs') WHERE name = 'attempt' AND dflt_value = '1'").len(), 1);
    assert_eq!(rows(&db, "SELECT name FROM pragma_table_info('usage_log') WHERE name = 'cache_write_known' AND dflt_value = '1'").len(), 1);
}

// ---------------------------------------------------------------------------------------------
// Behaviours 2, 6 and 7: commits, `teff trace --commit`, no trailer

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(root).args(args).output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().into()
}

/// A repository with one commit, or `None` when git is absent or cannot run here.
fn repo() -> Option<Env> {
    let env = Env::new();
    match Command::new("git").arg("-C").arg(&env.root).args(["init", "-b", "main"]).output() {
        Ok(o) if o.status.success() => {}
        Ok(o) => {
            eprintln!("default taken: lineage git tests not run: {}", String::from_utf8_lossy(&o.stderr));
            return None;
        }
        Err(e) => {
            eprintln!("skip: git absent: {e}");
            return None;
        }
    }
    git(&env.root, &["config", "user.name", "Test"]);
    git(&env.root, &["config", "user.email", "test@example.invalid"]);
    git(&env.root, &["config", "core.autocrlf", "false"]);
    std::fs::write(env.root.join("initial.rs"), "initial\n").unwrap();
    git(&env.root, &["add", "initial.rs"]);
    git(&env.root, &["commit", "-m", "chore: initial"]);
    Some(env)
}

/// One task that writes `src/search.rs`, then the policy's per-task commit.
struct OneCommit {
    plan: Plan,
}

impl Pipeline for OneCommit {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let policy = t.get::<teff_core::git::GitPolicy>().expect("git installed");
            if let Err(reason) = policy.plan_start(t, &self.plan).await {
                t.io().emit(Event::Error { message: reason }).await;
                return Ok(());
            }
            let task = self.plan.tasks[0].clone();
            let path = t.shared().root.join(&task.write_set[0]);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "changed\n").unwrap();
            let report = TaskReport {
                ok: true,
                summary: String::new(),
                changed: task.write_set.clone(),
                review: None,
                gate: None,
                deferred: Vec::new(),
            };
            let routed = RoutedTask { task, role: Role::Worker, difficulty: 0.0, confidence: 1.0, attempt: 1, fix: None };
            policy.task_done(t, &self.plan, &routed, &report).await;
            policy.plan_done(t, &self.plan, &[report]).await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_harness_commit_is_recorded_traced_and_carries_no_trailer() {
    let Some(env) = repo() else { return };
    let first = git(&env.root, &["rev-parse", "HEAD"]);
    let workflow = json!({"git": {"commit": "per_task", "push": "never", "dirty_tree": "continue", "push_kinds": {"unit": true}}});
    configure(&env.home(), "manual", "", Some(workflow));
    let plan = Plan {
        decisions: Vec::new(),
        understanding: "Add Search Support".into(),
        tasks: vec![TaskPlan { id: "T0".into(), title: "add search".into(), write_set: vec!["src/search.rs".into()], ..Default::default() }],
    };
    let script = ScriptedProvider::new(vec![text_reply("feat: add search"); 2]);
    let o = open(&env.home(), &env.root, Fleet::single(script), plan_ask(), Approvals::DenyAll, move |b| {
        b.pipeline(Arc::new(OneCommit { plan }));
    });
    let (mut front, handle) = (o.front, o.handle);
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "execute").await;
    finish(front, handle).await;
    assert!(errors(&events).is_empty(), "{events:?}");

    let head = git(&env.root, &["rev-parse", "HEAD"]);
    let emitted: Vec<(String, String)> = events
        .iter()
        .filter_map(|e| match e {
            Event::Commit { subject, sha, .. } => Some((subject.clone(), sha.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(emitted, [("feat: add search".to_string(), head.clone())], "{events:?}");

    let recorded = rows(&env.db(), "SELECT sha, parent_sha, branch, session_id, turn, subject, made_by_teff, paths, run_id FROM commits");
    assert_eq!(
        recorded,
        vec![vec![
            head.clone(),
            first,
            "feat/add-search-support".into(),
            session.0.clone(),
            "1".into(),
            "feat: add search".into(),
            "1".into(),
            "src/search.rs".into(),
            "NULL".into(),
        ]]
    );
    // ADR 0034: the message is the subject and nothing else.
    assert_eq!(git(&env.root, &["log", "-1", "--format=%B"]), "feat: add search");

    let c = open_readonly(&env.db_path()).unwrap();
    let text = commit_lineage(&c, &head).unwrap();
    assert!(text.contains(&format!("commit {head}")) && text.contains("subject: feat: add search"), "{text}");
    assert!(text.contains("agent: orchestrator") && text.contains(&format!("session: {}", session.0)), "{text}");
    assert!(text.contains("decision: ") && text.contains("run: "), "{text}");
    let by_prefix = commit_lineage(&c, &head[..8]).unwrap();
    assert_eq!(by_prefix, text);

    // A commit the harness did not make is not in the table.
    std::fs::write(env.root.join("outside.rs"), "x\n").unwrap();
    git(&env.root, &["add", "outside.rs"]);
    git(&env.root, &["commit", "-m", "chore: by hand"]);
    let outside = git(&env.root, &["rev-parse", "HEAD"]);
    assert_eq!(commit_lineage(&c, &outside).unwrap(), "not made by teff");
    assert_eq!(commit_lineage(&c, "deadbeef").unwrap(), "not made by teff");
}

#[test]
fn a_database_without_the_commits_table_prints_not_made_by_teff() {
    let old = rusqlite::Connection::open_in_memory().unwrap();
    assert_eq!(commit_lineage(&old, "abcdef0").unwrap(), "not made by teff");
}

// ---------------------------------------------------------------------------------------------
// Behaviour 3 and the moved item: usage rows keep the response id and the cache-write flag

fn reply_with(usage: Usage) -> Vec<StreamEvent> {
    vec![
        StreamEvent::TextDelta("hello".into()),
        StreamEvent::Usage(usage),
        StreamEvent::Done { stop: StopReason::EndTurn, model_served: None },
    ]
}

fn unknown_write(response_id: &str) -> Usage {
    Usage {
        input: 100,
        output: 10,
        cache_read: 20,
        cache_write: 0,
        reasoning: 0,
        cost_usd: None,
        response_id: Some(response_id.into()),
        cache_write_known: false,
    }
}

#[tokio::test]
async fn the_usage_row_stores_the_response_id_and_whether_the_cache_write_is_known() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![reply_with(unknown_write("resp_42"))]);
    let o = open(&env.home(), &env.root, Fleet::single(script), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "say hello").await;
    finish(front, handle).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert_eq!(
        rows(&env.db(), "SELECT response_id, cache_write_known FROM usage_log WHERE agent_type = 'orchestrator'"),
        vec![vec!["resp_42".to_string(), "0".into()]]
    );
}

#[test]
fn a_usage_row_written_before_the_wire_set_the_flag_reads_as_known() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("p").join("teff.db")).unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s', 'orchestrator', 'manual', 'efficient', 1, 1)", [])?;
        tx.execute(
            "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, created_at) VALUES ('u', 's', 1, 'p', 'm', 1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    assert_eq!(rows(&db, "SELECT response_id, cache_write_known FROM usage_log"), vec![vec!["NULL".to_string(), "1".into()]]);
}

// ---------------------------------------------------------------------------------------------
// Stats: unknown cache writes print n/a and stay out of the sums

fn stats_settings() -> Settings {
    Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

fn midnight() -> i64 {
    chrono::Local::now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .earliest()
        .unwrap()
        .timestamp_millis()
}

fn seeded(known: &[(&'static str, &'static str, &'static str, i64, bool)]) -> (tempfile::TempDir, Source, SystemTime) {
    const H: i64 = 3_600_000;
    let m = midnight();
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("teff.db")).unwrap();
    let rows: Vec<_> = known.to_vec();
    db.write(move |tx| {
        tx.execute("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', 'manual', 'efficient', ?1, ?1)", [m + H])?;
        for (i, (id, agent, model, write, is_known)) in rows.iter().enumerate() {
            tx.execute(
                "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, input, output, cache_read, cache_write,
                   cost_usd, outcome, agent_type, created_at, cache_write_known)
                 VALUES (?1, 's1', 1, 'p', ?2, 100, 10, 20, ?3, 0.1, 'ok', ?4, ?5, ?6)",
                rusqlite::params![id, model, write, agent, m + H * (i as i64 + 1), is_known],
            )?;
        }
        Ok(())
    })
    .unwrap();
    let now = SystemTime::UNIX_EPOCH + Duration::from_millis((m + 12 * H) as u64);
    (tmp, Source { project: "alpha".into(), db: Arc::new(db), settings: None }, now)
}

#[test]
fn stats_show_n_a_for_an_unknown_cache_write_and_leave_it_out_of_the_sums() {
    // The orchestrator call carries no creation count; the worker call reports 50.
    let (_tmp, src, now) = seeded(&[("u1", "orchestrator", "m1", 0, false), ("u2", "worker", "m2", 50, true)]);
    let query = Query { scope: Scope::Project, window: Window::Today, now };
    let report = stats::report(std::slice::from_ref(&src), &query, &stats_settings()).unwrap();
    assert_eq!(report.line("tokens.cache_write").unwrap().value_text(), "50");

    let json = stats::json(&report, &[]);
    let by_agent = json["by_agent"].as_array().unwrap();
    let write_of = |agent: &str| by_agent.iter().find(|a| a["agent"] == agent).unwrap()["cache_write"].clone();
    assert_eq!(write_of("orchestrator"), Value::Null, "unknown prints null, not 0");
    assert_eq!(write_of("worker"), json!(50));
    let by_model = json["by_model"].as_array().unwrap();
    assert_eq!(by_model.iter().find(|m| m["model"] == "m1").unwrap()["cache_write"], Value::Null);
    assert!(stats::csv(&report, &[]).contains("n/a"));

    // Every call unknown: the sum itself is n/a.
    let (_tmp2, only, now) = seeded(&[("u1", "orchestrator", "m1", 0, false)]);
    let report = stats::report(&[only], &Query { scope: Scope::Project, window: Window::Today, now }, &stats_settings()).unwrap();
    assert_eq!(report.line("tokens.cache_write").unwrap().value_text(), "n/a");
    assert_eq!(stats::json(&report, &[])["by_agent"][0]["cache_write"], Value::Null);
}

// ---------------------------------------------------------------------------------------------
// Behaviours 4 and 5: run columns and routing columns

async fn planned(env: &Env, script: ScriptedProvider) -> Vec<Event> {
    let o = open(&env.home(), &env.root, Fleet::single(script), plan_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    events
}

#[tokio::test]
async fn a_plan_run_numbers_every_earlier_run_of_the_task_and_hashes_each_runs_inputs() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![wk::task("T1", &["a.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(false, &[("major", "a.txt:3", "off by one")])),
        text_reply(&worker_ret(&["a.txt"], "fixed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = planned(&env, script).await;
    assert!(errors(&events).is_empty(), "{events:?}");

    let runs = rows(&env.db(), "SELECT agent_id, attempt, tool_call_id, inputs_hash FROM subagent_runs ORDER BY rowid");
    let ids: Vec<(&str, &str)> = runs.iter().map(|r| (r[0].as_str(), r[1].as_str())).collect();
    // 1 + the earlier runs with the same task id, whatever their role
    assert_eq!(ids, [("worker-1", "1"), ("reviewer-1", "2"), ("implementor-1", "3"), ("reviewer-2", "4")]);
    for run in &runs {
        assert_eq!(run[2], "NULL", "a plan-run spawn has no tool call: {run:?}");
        assert!(is_hex_sha256(&run[3]), "{run:?}");
    }
    let mut hashes: Vec<&String> = runs.iter().map(|r| &r[3]).collect();
    hashes.sort();
    hashes.dedup();
    // The two reviews carry the same brief, model, config and base, so they share a hash; the other runs differ.
    let briefs = rows(&env.db(), "SELECT agent_id, brief FROM subagent_runs ORDER BY rowid");
    let mut distinct: Vec<&String> = briefs.iter().map(|r| &r[1]).collect();
    distinct.sort();
    distinct.dedup();
    assert_eq!(briefs[1][1], briefs[3][1], "the fixture reviews the same task twice");
    assert_eq!(runs[1][3], runs[3][3], "equal inputs hash equally");
    assert_eq!(distinct.len(), 3);
    assert_eq!(hashes.len(), distinct.len(), "different briefs hash differently");
}

#[tokio::test]
async fn a_later_turn_that_reuses_a_task_id_keeps_counting() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let one_plan = |what: &str| {
        vec![
            wk::plan_call("p", what, vec![wk::task("T1", &["a.txt"])]),
            text_reply("planned"),
            text_reply(&worker_ret(&["a.txt"], what)),
            text_reply(&reviewer_ret(true, &[])),
        ]
    };
    let script = ScriptedProvider::new([one_plan("first change"), one_plan("second change")].concat());
    let o = open(&env.home(), &env.root, Fleet::single(script), plan_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    for prompt in ["add the feature", "add another feature"] {
        let events = run_turn(&mut front, prompt).await;
        assert!(errors(&events).is_empty(), "{events:?}");
    }
    finish(front, handle).await;
    let runs = rows(&env.db(), "SELECT agent_id, attempt FROM subagent_runs ORDER BY rowid");
    let got: Vec<(&str, &str)> = runs.iter().map(|r| (r[0].as_str(), r[1].as_str())).collect();
    // no turn filter: the retry in the second turn is attempt 3, not a fresh 1
    assert_eq!(got, [("worker-1", "1"), ("reviewer-1", "2"), ("worker-2", "3"), ("reviewer-2", "4")]);
}

#[tokio::test]
async fn a_spawn_tool_call_id_is_stored_with_the_run() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        spawn_call("call_s1", vec![agent("explore", "find the parser")]),
        text_reply(&explore_ret("found the parser")),
        text_reply("done"),
    ]);
    let o = open(&env.home(), &env.root, Fleet::single(script), direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "explore").await;
    finish(front, handle).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let run = rows(&env.db(), "SELECT tool_call_id, attempt, inputs_hash FROM subagent_runs");
    assert_eq!(run.len(), 1);
    assert_eq!((run[0][0].as_str(), run[0][1].as_str()), ("call_s1", "1"));
    assert!(is_hex_sha256(&run[0][2]), "{run:?}");
}

#[tokio::test]
async fn a_routing_outcome_carries_the_model_and_the_runs_tokens() {
    let env = Env::new();
    configure(&env.home(), "manual", "", None);
    let script = ScriptedProvider::new(vec![
        wk::plan_call("p", "change a", vec![wk::task("T1", &["a.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    let events = planned(&env, script).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let outcome = rows(&env.db(), "SELECT role, model, tokens > 0, tokens = (SELECT SUM(input + output + cache_read + cache_write) FROM usage_log WHERE session_id = (SELECT session_id FROM subagent_runs WHERE agent_id = 'worker-1')) FROM routing_outcomes");
    assert_eq!(outcome, vec![vec!["worker".to_string(), "m".into(), "1".into(), "1".into()]]);
}
