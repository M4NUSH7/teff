//! 49-01e: usage queries read the `role` column of the usage log wherever they read the old column, with the same totals.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use futures_util::future::BoxFuture;
use serde_json::Value;
use teff_core::batch::run::{Ctx, Live, drive_sequential};
use teff_core::batch::store::{self, Item, Job};
use teff_core::bench_live::{Arm, live_with};
use teff_core::bench_record::Outcome;
use teff_core::commands::budget_cmd::{BudgetReport, report};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::engine::{DirectPipeline, EngineError, Pipeline, Turn};
use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::{Role, SessionId};
use teff_core::session::{BuilderFn, prepare_in};
use teff_core::stats::{self, CallFilter, Query, Scope, Source, Window};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_provider::batch::BatchRequest;
use teff_provider::fallback::ModelKey;
use teff_provider::{ChatRequest, Effort, Message, Provider, ProviderError, StreamEvent, Usage};
use teff_store::{Db, TeffHome, now_ms};

/// The files this unit owns, as the unit's pointers list them with their real paths.
const OWNED: [&str; 11] = [
    "src/batch/run.rs",
    "src/bench_live.rs",
    "src/commands/budget_cmd.rs",
    "src/stats.rs",
    "src/utility.rs",
    "tests/suite/batch_run.rs",
    "tests/suite/budget_cmd.rs",
    "tests/suite/lineage.rs",
    "tests/suite/stats.rs",
    "tests/suite/stats_export.rs",
    "tests/suite/stats_record.rs",
];

/// The stored sample: the first line of the CSV that `stats export` writes.
const CSV_HEADER: &str = "record,section,name,value,at_ms,project,session,agent,provider,model,input,output,cache_read,cache_write,reasoning,cost_usd,cost_uncached_usd,ttft_ms,latency_ms,outcome,error_kind,retries,fallback,cache_miss";

/// The stored sample: the top-level keys of the JSON that `stats export` writes.
const JSON_KEYS: [&str; 9] = ["by_agent", "by_model", "calls", "generated_at", "harness", "scope", "sections", "unpriced_calls", "window"];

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

/// One session and five usage rows, written under the new column name.
fn seed(db: &Db) {
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s123456', 'orchestrator', 'manual', 'efficient', 1, 1)", [])?;
        for (id, role, input, output, cost, at) in [
            ("u1", Some("orchestrator"), 100, 20, 0.25, 10),
            ("u2", Some("orchestrator"), 200, 30, 0.5, 20),
            ("u3", Some("worker"), 1000, 100, 1.0, 30),
            ("u4", Some("implementor"), 400, 40, 2.0, 40),
            ("u5", None, 50, 5, 0.0625, 50),
        ] {
            tx.execute(
                "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, role, input, output, cost_usd, created_at) VALUES (?1, 's123456', 1, 'p', 'm', ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![id, role, input, output, cost, at],
            )?;
        }
        Ok(())
    })
    .unwrap();
}

fn seeded() -> (tempfile::TempDir, Vec<Source>) {
    let tmp = tempfile::tempdir().unwrap();
    let db = Db::open(&tmp.path().join("teff.db")).unwrap();
    seed(&db);
    (tmp, vec![Source { project: "shop-api".into(), db: Arc::new(db), settings: None }])
}

fn query() -> Query {
    Query { scope: Scope::Project, window: Window::All, now: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000) }
}

#[test]
fn usage_by_role_totals_unchanged() {
    let (_tmp, src) = seeded();
    let sums = |agent: &str| {
        let rows = stats::calls(&src, &query(), &CallFilter::Agent(agent.into()), 100).unwrap();
        (rows.len(), rows.iter().map(|r| r.input).sum::<i64>(), rows.iter().map(|r| r.output).sum::<i64>(), rows.iter().filter_map(|r| r.cost_usd).sum::<f64>())
    };
    assert_eq!(sums("orchestrator"), (2, 300, 50, 0.75));
    assert_eq!(sums("worker"), (1, 1000, 100, 1.0));
    assert_eq!(sums("implementor"), (1, 400, 40, 2.0));
    assert_eq!(sums("reviewer").0, 0);
    assert_eq!(stats::calls(&src, &query(), &CallFilter::All, 100).unwrap().len(), 5);
    let r = stats::report(&src, &query(), &settings(10.0)).unwrap();
    assert_eq!(r.by_agent.iter().map(|a| a.agent.as_str()).collect::<Vec<_>>(), ["orchestrator", "implementor", "worker"]);
}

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

fn pairs<'a>(report: &'a BudgetReport, title: &str) -> Vec<(&'a str, &'a str)> {
    report.sections.iter().find(|s| s.title == title).unwrap().rows.iter().map(|row| (row.item.as_str(), row.value.as_str())).collect()
}

#[test]
fn budget_reads_the_role_column() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(&dir.path().join("teff.db")).unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', 'manual', 'efficient', 0, 0)", [])?;
        tx.execute(
            "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, role, input, output, reasoning, cache_read, cache_write, cost_usd, cache_miss, created_at)
             VALUES ('u1', 's1', 1, 'p', 'm', 'worker', 100, 200, 10, 300, 50, 0.25, 'expired', 0),
                    ('u2', 's1', 2, 'p', 'm', 'worker', 50, 100, 20, 0, 0, 0.125, 'too_short', 0),
                    ('u3', 's1', 3, 'p', 'm', 'implementor', 0, 400, 40, 100, 0, NULL, 'expired', 0),
                    ('u4', 's1', 4, 'p', 'm', NULL, 0, 7, 1, 0, 0, 0.0, NULL, 0)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let r = report(&db, &SessionId("s1".into()), &settings(10.0), &ReadOnlyModels).unwrap();
    // a call with no role is grouped under the role of its session
    assert_eq!(
        pairs(&r, "Output by role"),
        [
            ("implementor", "1 calls, 400 out, 40 reasoning tokens"),
            ("orchestrator", "1 calls, 7 out, 1 reasoning tokens"),
            ("worker", "2 calls, 300 out, 30 reasoning tokens"),
        ]
    );
}

type Seen = Result<Vec<String>, String>;

/// A pipeline that runs the turn, then reads the roles the session's usage rows carry.
struct RoleProbe(Arc<Mutex<Option<Seen>>>);

impl Pipeline for RoleProbe {
    fn turn<'a>(&'a self, turn: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            DirectPipeline.turn(turn, prompt).await?;
            let db = turn.shared().db.clone();
            let seen = db.flush().map_err(|e| e.to_string()).and_then(|()| {
                db.read(|c| {
                    let mut stmt = c.prepare("SELECT role FROM usage_log ORDER BY rowid")?;
                    Ok(stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?)
                })
                .map_err(|e| e.to_string())
            });
            *self.0.lock().unwrap() = Some(seen);
            Ok::<(), EngineError>(())
        })
    }
}

fn priced(mut events: Vec<StreamEvent>) -> Vec<StreamEvent> {
    for event in &mut events {
        if let StreamEvent::Usage(usage) = event {
            usage.cost_usd = Some(0.01);
        }
    }
    events
}

fn tiny_fixture(temp: &Path) -> (PathBuf, PathBuf) {
    let tasks = temp.join("tasks");
    let project = temp.join("projects/tiny");
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("value.txt"), "keep this fixture\n").unwrap();
    std::fs::write(tasks.join("tiny.toml"), "name = 'tiny'\nproject = 'tiny'\nprompt = 'Read value.txt and answer without edits.'\ncheck = 'echo checked'\n").unwrap();
    (tasks, temp.join("results/measured.md"))
}

// The bench start check needs a catalogue price for every role model.
fn price_scripted(p: &mut teff_core::session::Prepared) {
    p.settings.config.providers.insert(
        "scripted".into(),
        teff_provider::ProviderSettings {
            base_url: Some("http://127.0.0.1:1".into()),
            format: Some(teff_provider::WireFormat::ChatCompletions),
            models: std::collections::BTreeMap::from([(
                "scripted-1".into(),
                teff_provider::ModelSettings {
                    price: Some(teff_provider::Price { input: 1.0, output: 2.0, cache_read: None, cache_write: None }),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    );
}

fn offline(home: &TeffHome, root: &Path) -> teff_core::session::Prepared {
    let mut p = prepare_in(home.clone(), root).unwrap();
    p.settings.workflow.roles.default = vec!["scripted/scripted-1".parse().unwrap()];
    price_scripted(&mut p);
    p
}

/// A two-task sequential batch job run against a scripted provider; the roles its usage rows carry.
async fn batch_roles() -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("teff.db")).unwrap());
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', 'manual', 'efficient', 0, 0)", [])?;
        Ok(())
    })
    .unwrap();
    let job = Job {
        id: format!("beef1234{}", "0".repeat(24)),
        session_id: Some("s1".into()),
        created_ms: now_ms(),
        finished_ms: None,
        mode: "sequential".into(),
        provider: "scripted".into(),
        model: "scripted-1".into(),
        remote_id: None,
        shape: None,
        state: "running".into(),
        total: 2,
        done: 0,
        failed: 0,
        discount: 0.0,
        cost_usd: None,
        saved_usd: None,
        source: "tasks.txt".into(),
        report_path: None,
        error: None,
    };
    let items: Vec<Item> = (0..2).map(|i| Item::pending(&job.id, i, format!("t{i}"), format!("Task {i}"), "0".repeat(64))).collect();
    store::insert_job(&db, &job, &items).unwrap();
    let reqs: Vec<BatchRequest> = (0..2)
        .map(|i| BatchRequest {
            custom_id: format!("t{i}"),
            request: ChatRequest { model: "scripted-1".into(), messages: vec![Message::user(format!("Task {i}"))], ..Default::default() },
        })
        .collect();
    let provider: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(vec![text_reply("one"), text_reply("two")]));
    let models: Arc<dyn Models> = Arc::new(StaticModels::new(provider.clone()));
    let (events, _seen) = tokio::sync::mpsc::channel(64);
    let live = Arc::new(Live::default());
    let registration = live.register(&job.id);
    let cx = Ctx { db: db.clone(), models, events, folder: dir.path().to_path_buf(), poll: Duration::from_millis(10), live };
    drive_sequential(cx, provider, job, reqs, registration).await;
    db.flush().unwrap();
    db.read(|c| {
        let mut stmt = c.prepare("SELECT role FROM usage_log ORDER BY rowid")?;
        Ok(stmt.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

#[tokio::test]
async fn batch_and_bench_write_the_role_column() {
    assert_eq!(batch_roles().await, ["batch", "batch"]);

    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path());
    let home = TeffHome::at(temp.path().join("home"));
    let probed: Arc<Mutex<Option<Seen>>> = Arc::new(Mutex::new(None));
    let rows = tokio::time::timeout(
        Duration::from_secs(90),
        live_with(&tasks, 1, true, &out, &[Arm::Baseline], |root| {
            let script = Arc::new(ScriptedProvider::new(vec![priced(text_reply("The fixture is unchanged."))]));
            let probed = probed.clone();
            let builder: BuilderFn = Box::new(move |b| {
                b.models(Arc::new(StaticModels::new(script)));
                b.pipeline(Arc::new(RoleProbe(probed)));
            });
            Ok((offline(&home, root), Some(builder)))
        }),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, Outcome::Passed, "{:?}", rows[0].failure);
    let stored = probed.lock().unwrap().take().expect("the probe never ran");
    assert_eq!(stored.unwrap(), ["orchestrator"]);
    assert_eq!(rows[0].roles.iter().map(|r| r.agent_type.as_str()).collect::<Vec<_>>(), ["orchestrator"]);
}

#[test]
fn export_headers_unchanged() {
    let (_tmp, src) = seeded();
    let out = tempfile::tempdir().unwrap();
    let [csv, json] = stats::export(&src, &query(), &settings(10.0), out.path()).unwrap();
    let csv = std::fs::read_to_string(csv).unwrap();
    assert_eq!(csv.split("\r\n").next().unwrap(), CSV_HEADER);
    let agents: Vec<&str> = csv.split("\r\n").filter(|l| l.starts_with("call,")).map(|l| l.split(',').nth(7).unwrap()).collect();
    assert_eq!(agents, ["", "implementor", "worker", "orchestrator", "orchestrator"]);
    let json: Value = serde_json::from_str(&std::fs::read_to_string(json).unwrap()).unwrap();
    let top: BTreeSet<&str> = json.as_object().unwrap().keys().map(String::as_str).collect();
    assert_eq!(top.into_iter().collect::<Vec<_>>(), JSON_KEYS);
    let call = json["calls"][1].as_object().unwrap();
    assert_eq!(call["agent"], "implementor");
    assert!(!call.contains_key("role") && !call.contains_key("agent_type"), "{:?}", call.keys().collect::<Vec<_>>());
    assert_eq!(json["by_agent"][0]["agent"], "orchestrator");
}

/// The string literals of Rust source as `(line, text)`; comments and char literals are skipped.
fn literals(src: &str) -> Vec<(usize, String)> {
    let c: Vec<char> = src.chars().collect();
    let ident = |ch: char| ch.is_alphanumeric() || ch == '_';
    let (mut i, mut line, mut out) = (0, 1, Vec::new());
    while i < c.len() {
        match c[i] {
            '\n' => {
                line += 1;
                i += 1;
            }
            '/' if c.get(i + 1) == Some(&'/') => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '/' if c.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < c.len() && (c[i], c[i + 1]) != ('*', '/') {
                    line += usize::from(c[i] == '\n');
                    i += 1;
                }
                i += 2;
            }
            'r' if (i == 0 || !ident(c[i - 1])) && matches!(c.get(i + 1), Some('"' | '#')) => {
                let mut j = i + 1;
                while c.get(j) == Some(&'#') {
                    j += 1;
                }
                if c.get(j) != Some(&'"') {
                    i += 1;
                    continue;
                }
                let close: Vec<char> = format!("\"{}", "#".repeat(j - i - 1)).chars().collect();
                let (start, mut body) = (line, String::new());
                j += 1;
                while j < c.len() && !c[j..].starts_with(&close) {
                    line += usize::from(c[j] == '\n');
                    body.push(c[j]);
                    j += 1;
                }
                out.push((start, body));
                i = j + close.len();
            }
            '"' => {
                let (start, mut body) = (line, String::new());
                i += 1;
                while i < c.len() && c[i] != '"' {
                    if c[i] == '\\' && i + 1 < c.len() {
                        i += 1;
                    }
                    line += usize::from(c[i] == '\n');
                    body.push(c[i]);
                    i += 1;
                }
                out.push((start, body));
                i += 1;
            }
            '\'' if c.get(i + 1) == Some(&'\\') => {
                i += 3;
                while i < c.len() && c[i] != '\'' {
                    i += 1;
                }
                i += 1;
            }
            '\'' if c.get(i + 2) == Some(&'\'') => i += 3,
            _ => i += 1,
        }
    }
    out
}

#[test]
fn owned_files_have_no_agent_type_sql() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut hits = Vec::new();
    for rel in OWNED {
        let source = std::fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
        for (line, lit) in literals(&source) {
            if lit.contains("agent_type") {
                hits.push(format!("{rel}:{line}: {}", lit.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(90).collect::<String>()));
            }
        }
    }
    assert!(hits.is_empty(), "{} `agent_type` in string literals, first:\n{}", hits.len(), hits[..hits.len().min(12)].join("\n"));
}
