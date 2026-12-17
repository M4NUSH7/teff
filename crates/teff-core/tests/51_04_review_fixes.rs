//! The review fixes of the first wave of phase 51: what a pass closes, the long error key, the counters, the files of a fix,
//! the stored registry errors and `/memory expire` (51-04). The private functions of the subagent manager are tested in `manager.rs`.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;
#[path = "suite/subagents_kit.rs"]
mod kit;
#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/memory_support.rs"]
mod support;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use loop_common::{Env, finish, run_turn, started};
use serde_json::{Value, json};
use support::open_db;
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::facts::{Fact, FactKind};
use teff_core::kernel::loop_guard::{BatchCall, LoopStep, after_batch};
use teff_core::memory::ledger::Writer;
use teff_core::memory::registry::{Seen, key, normalise, observe, resolve, resolve_keys};
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Staleness};
use teff_core::protocol::CallId;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_gate::ask::{Asker, Use};
use teff_provider::Part;
use teff_store::Db;

/// The text of the stop after the third repeat with no fix on record.
const REPEAT_TEXT: &str = "REPEAT: this error came back 3 times. Do not run it again as it is. State the cause, then change something else.";
const PARSER_ERROR: &str = "error[E0308]: mismatched types in the parser";

fn files(names: &[&str]) -> Vec<String> {
    names.iter().map(|s| s.to_string()).collect()
}

fn seen(session: &str, tool: &str, error: &str) -> Seen {
    Seen { session: session.into(), turn: 1, tool: tool.into(), error: error.into(), root: PathBuf::from("/home/ann/proj") }
}

/// Every row as `tool, sample, hits, sessions, fix, fixed_at`.
fn table(db: &Db) -> Vec<Vec<String>> {
    db.flush().unwrap();
    kit::rows(db, "SELECT tool, sample, hits, sessions, coalesce(fix, 'NULL'), coalesce(CAST(fixed_at AS TEXT), 'NULL') FROM failure_registry ORDER BY tool, sample")
}

fn row_of<'a>(rows: &'a [Vec<String>], text: &str) -> &'a Vec<String> {
    rows.iter().find(|r| r[1].contains(text)).unwrap_or_else(|| panic!("no row with {text:?}: {rows:?}"))
}

// ---------------------------------------------------------------------------------------
// Behaviour 1: a pass closes only the rows of the keys it names.

#[test]
fn resolve_keys_writes_exactly_those_keys() {
    let (_tmp, db) = open_db();
    let push = observe(&db, &seen("s1", "bash", "fatal: authentication failed"));
    let test = observe(&db, &seen("s1", "bash", "error: test failed in the parser"));
    observe(&db, &seen("s1", "bash", "fatal: authentication failed"));
    let (push_key, test_key) = (push.key.clone(), test.key.clone());
    assert!(!push_key.is_empty() && !test_key.is_empty() && push_key != test_key);

    resolve_keys(&db, std::slice::from_ref(&test_key), "cargo test", &files(&["src/a.rs"]));
    let rows = table(&db);
    let (fixed, open) = (row_of(&rows, "test failed"), row_of(&rows, "authentication"));
    assert_eq!(fixed[4], "changed src/a.rs; then cargo test passed", "{rows:?}");
    assert_ne!(fixed[5], "NULL", "{rows:?}");
    assert_eq!((open[4].as_str(), open[5].as_str()), ("NULL", "NULL"), "the other row is not touched: {rows:?}");

    // A retry never replaces a text with files, and a row that is already fixed is left as it is.
    observe(&db, &seen("s1", "bash", "error: test failed in the parser"));
    resolve_keys(&db, std::slice::from_ref(&test_key), "cargo test", &[]);
    assert_eq!(row_of(&table(&db), "test failed")[4], "changed src/a.rs; then cargo test passed");
    resolve_keys(&db, std::slice::from_ref(&push_key), "git push", &[]);
    let rows = table(&db);
    assert_eq!(row_of(&rows, "authentication")[4], "git push passed on a retry", "{rows:?}");

    // `resolve` keeps its meaning: every open row of the tool and the session.
    observe(&db, &seen("s2", "edit", "patch does not apply"));
    observe(&db, &seen("s2", "edit", "no such file to patch"));
    resolve(&db, "s2", "edit", "edit src", &[]);
    let rows = table(&db);
    assert!(rows.iter().filter(|r| r[0] == "edit").all(|r| r[4] == "edit src passed on a retry" && r[5] != "NULL"), "{rows:?}");
}

// ---------------------------------------------------------------------------------------
// The loop guard with no engine around it: a batch, its results and what the agent does next.

type Job<P, R> = for<'a, 'b> fn(&'a mut Turn<'b>, &'a P) -> BoxFuture<'a, R>;

struct Run<P, R> {
    job: Job<P, R>,
    param: P,
    out: Arc<Mutex<Option<R>>>,
}

impl<P: Send + Sync + 'static, R: Send + 'static> Pipeline for Run<P, R> {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let result = (self.job)(t, &self.param).await;
            *self.out.lock().unwrap() = Some(result);
            Ok(())
        })
    }
}

#[derive(Clone, Copy)]
enum Judge {
    Yes,
    No,
}

fn judge(answer: Judge) -> kit::Ask {
    Arc::new(move |use_, _card, _questions| match use_ {
        Use::StepDone => kit::noul(matches!(answer, Judge::Yes)),
        Use::NeedsPlan => kit::choice(0),
        _ => kit::unsure(),
    })
}

/// Runs `job` in one turn of a kernel-mode session whose loop limits are `repeat` and `idle`.
async fn in_turn<P: Send + Sync + 'static, R: Send + 'static>(repeat: u32, idle: u32, answer: Judge, job: Job<P, R>, param: P) -> R {
    let env = Env::new();
    kit::configure(&env.home(), "auto", "", Some(json!({"kernel": {"enabled": true, "loop_repeat": repeat, "loop_idle_turns": idle}})));
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(Run { job, param, out: out.clone() });
    let ask = judge(answer);
    let slot = ask.clone();
    let opened = kit::open(&env.home(), &env.root, kit::Fleet::single(ScriptedProvider::new(vec![])), ask, Approvals::DenyAll, move |b| {
        b.put(Arc::new(Asker::scripted(Arc::new(move |u, c, qs| qs.iter().map(|_| slot(u, c, qs)).collect()))));
        b.pipeline(pipeline);
    });
    let (mut front, handle) = (opened.front, opened.handle);
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let result = out.lock().unwrap().take();
    result.expect("the job ran")
}

/// One tool batch: the facts the tools wrote before it, `(call id, tool, args)` and the results `(call id, text, is_error)`.
struct Step {
    facts: Vec<Fact>,
    calls: Vec<(String, String, Value)>,
    results: Vec<(String, String, bool)>,
}

/// A stored row to start from: `(key, tool, sample, fix)`, last seen in an older session.
type Seed = (String, String, String, String);

struct Plan {
    seed: Vec<Seed>,
    steps: Vec<Step>,
}

struct Drove {
    steps: Vec<LoopStep>,
    rows: Vec<Vec<String>>,
}

fn drive<'a, 'b>(t: &'a mut Turn<'b>, plan: &'a Plan) -> BoxFuture<'a, Drove> {
    Box::pin(async move {
        for (key, tool, sample, fix) in plan.seed.clone() {
            t.db()
                .write(move |tx| {
                    tx.execute(
                        "INSERT INTO failure_registry (key, tool, sample, fix, hits, sessions, last_session, first_at, last_at, fixed_at)
                         VALUES (?1, ?2, ?3, ?4, 2, 1, 'old-session', 1000, 2000, 2000)",
                        (key, tool, sample, fix),
                    )?;
                    Ok(())
                })
                .unwrap();
        }
        let turn = t.number();
        let mut steps = Vec::new();
        for step in &plan.steps {
            for fact in &step.facts {
                t.facts().record(t.session(), turn, fact.clone());
            }
            let calls: Vec<BatchCall> =
                step.calls.iter().map(|(id, tool, args)| BatchCall { id: CallId(id.clone()), tool: tool.clone(), args: args.clone() }).collect();
            let results: Vec<Part> =
                step.results.iter().map(|(id, text, is_error)| Part::ToolResult { id: id.clone(), content: text.clone(), is_error: *is_error }).collect();
            let (agent, io) = t.split();
            steps.push(after_batch(agent, io, turn, &calls, &results).await);
        }
        t.db().flush().unwrap();
        let rows = kit::rows(t.db(), "SELECT tool, sample, hits, sessions, coalesce(fix, 'NULL'), coalesce(CAST(fixed_at AS TEXT), 'NULL') FROM failure_registry ORDER BY tool, sample");
        Drove { steps, rows }
    })
}

/// One bash call and its result.
fn bash(id: &str, command: &str, text: &str, is_error: bool) -> Step {
    Step { facts: Vec::new(), calls: vec![(id.into(), "bash".into(), json!({ "command": command }))], results: vec![(id.into(), text.into(), is_error)] }
}

/// A batch with one failing `bash` call; the arguments differ by `n`, so only the registry sees a repeat.
fn failing(n: u32, error: &str) -> Step {
    bash(&format!("c{n}"), &format!("cargo check --jobs {n}"), &error.replace("{n}", &n.to_string()), true)
}

fn same_error(count: u32) -> Plan {
    Plan { seed: Vec::new(), steps: (1..=count).map(|n| failing(n, "error[E0308]: mismatched types at src/main.rs:{n}:5")).collect() }
}

fn tool_fact(tool: &str, path: &str) -> Fact {
    let mut fact = Fact::new(FactKind::Tool);
    fact.tool = Some(tool.into());
    fact.paths = vec![path.into()];
    fact
}

fn gate_fact(path: &str) -> Fact {
    let mut fact = Fact::new(FactKind::Hook);
    fact.tool = Some("gate".into());
    fact.paths = vec![path.into()];
    fact.detail = Some(json!({"gate_touched": {"task": "t1", "added": 1, "removed": 0}}));
    fact
}

#[tokio::test]
async fn a_pass_closes_only_the_rows_of_its_own_call() {
    // Behaviour 2 too: `cd foo && ls` and `cd foo && cargo test` are two heads.
    let plan = Plan {
        seed: Vec::new(),
        steps: vec![
            Step {
                facts: Vec::new(),
                calls: vec![
                    ("c1".into(), "bash".into(), json!({"command": "git push origin main"})),
                    ("c2".into(), "bash".into(), json!({"command": "cd foo && ls"})),
                    ("c3".into(), "bash".into(), json!({"command": "cd foo && cargo test"})),
                ],
                results: vec![
                    ("c1".into(), "fatal: authentication failed".into(), true),
                    ("c2".into(), "ls: cannot access the folder".into(), true),
                    ("c3".into(), "error: test failed in the parser".into(), true),
                ],
            },
            bash("c4", "cd foo && cargo test", "all passed", false),
        ],
    };
    let drove = in_turn(50, 50, Judge::No, drive, plan).await;
    assert_eq!(drove.rows.len(), 3, "{:?}", drove.rows);
    let fixed = row_of(&drove.rows, "test failed");
    assert_eq!(fixed[4], "cargo test passed on a retry", "{:?}", drove.rows);
    assert_ne!(fixed[5], "NULL", "{:?}", drove.rows);
    for text in ["authentication", "cannot access"] {
        let row = row_of(&drove.rows, text);
        assert_eq!((row[4].as_str(), row[5].as_str()), ("NULL", "NULL"), "a pass of another call does not fix {text}: {:?}", drove.rows);
    }
}

#[tokio::test]
async fn only_the_files_a_call_changed_are_named() {
    let mut fail = bash("c1", "cargo test", "error: test failed in the parser", true);
    fail.facts = vec![tool_fact("read", "src/early.rs")];
    let mut pass = bash("c2", "cargo test", "all passed", false);
    pass.facts = vec![
        tool_fact("read", "src/a.rs"),
        tool_fact("code", "src/c.rs"),
        tool_fact("grep", "src/g.rs"),
        tool_fact("bash", "src/e.rs"),
        tool_fact("edit", "src/b.rs"),
        gate_fact("src/d.rs"),
        tool_fact("write", "src/w.rs"),
    ];
    let drove = in_turn(50, 50, Judge::No, drive, Plan { seed: Vec::new(), steps: vec![fail, pass] }).await;
    assert_eq!(drove.rows.len(), 1, "{:?}", drove.rows);
    assert_eq!(drove.rows[0][4], "changed src/b.rs, src/d.rs, src/w.rs; then cargo test passed", "{:?}", drove.rows);
}

// ---------------------------------------------------------------------------------------
// Behaviour 3: the key of a long error.

#[test]
fn a_long_error_is_known_by_its_end() {
    let root = PathBuf::from("/home/ann/proj");
    let header = "running tests, compiling the crate and its parts ".repeat(12);
    let (one, two) = (format!("{header} error: alpha broke"), format!("{header} error: beta broke"));
    let (a, b) = (normalise("bash", &one, &root), normalise("bash", &two, &root));
    assert_eq!((a.chars().count(), b.chars().count()), (400, 400), "{a:?}");
    assert!(a.ends_with("error: alpha broke") && b.ends_with("error: beta broke"), "the end of the error is kept: {a:?}");
    assert_ne!(key("bash", &a), key("bash", &b), "one header, two errors");

    let words = format!("{} tail error", "ab\u{e9} ".repeat(300));
    let collapsed = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let all: Vec<char> = collapsed.chars().collect();
    let expected = format!("{} ... {}", all[..120].iter().collect::<String>(), all[all.len() - 275..].iter().collect::<String>());
    assert_eq!(normalise("bash", &words, &root), expected, "120 characters, the join and 275 characters, counted as characters");

    let exact = "q".repeat(400);
    assert_eq!(normalise("bash", &exact, &root), exact, "400 characters are unchanged");
    assert_eq!(normalise("bash", &"q".repeat(401), &root).chars().count(), 400);
}

// ---------------------------------------------------------------------------------------
// Behaviour 4: the counters.

#[tokio::test]
async fn a_pass_and_a_stop_take_the_hits_back_to_zero() {
    let mut steps: Vec<Step> = (1..=4).map(|n| failing(n, "error[E0308]: mismatched types at src/main.rs:{n}:5")).collect();
    steps.push(bash("p1", "cargo check --jobs 99", "fine", false));
    steps.extend((5..=8).map(|n| failing(n, "error[E0308]: mismatched types at src/main.rs:{n}:5")));
    let drove = in_turn(50, 50, Judge::No, drive, Plan { seed: Vec::new(), steps }).await;
    let stopped: Vec<&LoopStep> = drove.steps.iter().filter(|s| matches!(s, LoopStep::EndTurn(_))).collect();
    assert!(stopped.is_empty(), "four hits, a pass and four hits are not five hits: {:?}", drove.steps);

    // After the stop at the fifth hit, the next failure is the first one again.
    let drove = in_turn(50, 50, Judge::No, drive, same_error(6)).await;
    assert_eq!(drove.steps[4], LoopStep::EndTurn("stopped: the same error 5 times".to_string()), "{:?}", drove.steps);
    assert!(!matches!(drove.steps[5], LoopStep::EndTurn(_)), "the next turn is not ended by its first failure: {:?}", drove.steps);
}

// ---------------------------------------------------------------------------------------
// Behaviour 5: what the agent loop returns when both the registry and the loop guard speak.

#[tokio::test]
async fn a_drop_says_nothing_so_the_registry_speaks() {
    // The same command three times: the loop guard drops the tool (the judge says not done), the registry asks to stop.
    let steps = (1..=3).map(|n| bash(&format!("c{n}"), "cargo check", &format!("error[E0308]: mismatched types at src/main.rs:{n}:5"), true)).collect();
    let drove = in_turn(3, 50, Judge::No, drive, Plan { seed: Vec::new(), steps }).await;
    assert_eq!(drove.steps[1], LoopStep::Continue, "{:?}", drove.steps);
    assert_eq!(drove.steps[2], LoopStep::Remind(REPEAT_TEXT.to_string()), "{:?}", drove.steps);
}

#[tokio::test]
async fn a_reminder_that_was_not_delivered_is_not_counted_as_shown() {
    let sample = normalise("bash", PARSER_ERROR, &PathBuf::from("/home/ann/proj"));
    let seed = (key("bash", &sample), "bash".to_string(), sample, "changed src/parser.rs; then cargo check passed".to_string());
    let steps = vec![
        bash("c1", "cargo check", "linker failed badly", true),
        // The same call twice: the loop guard ends the turn and the fix reminder is not delivered.
        bash("c2", "cargo check", PARSER_ERROR, true),
        bash("c3", "cargo check", PARSER_ERROR, true),
    ];
    let drove = in_turn(2, 50, Judge::Yes, drive, Plan { seed: vec![seed], steps }).await;
    assert_eq!(drove.steps[1], LoopStep::EndTurn("stopped: bash repeated 2 times: the step is done, ending the turn".to_string()), "{:?}", drove.steps);
    assert!(matches!(&drove.steps[2], LoopStep::Remind(t) if t.starts_with("Seen before")), "the fix is shown the next time: {:?}", drove.steps);
}

// ---------------------------------------------------------------------------------------
// Behaviour 7: an error of the registry is stored, never printed.

#[test]
fn registry_errors_are_stored() {
    let (_tmp, db) = open_db();
    support::session(&db, "s1", None, "orchestrator");
    db.write(|tx| {
        tx.execute("DROP TABLE failure_registry", [])?;
        Ok(())
    })
    .unwrap();
    let known = observe(&db, &seen("s1", "bash", PARSER_ERROR));
    assert!(known.key.is_empty(), "a registry that cannot be read answers nothing");
    resolve_keys(&db, &["k".to_string()], "cargo check", &[]);
    db.flush().unwrap();
    let rows = kit::rows(&db, "SELECT kind, code, coalesce(session_id, 'NULL') FROM errors ORDER BY created_at");
    assert_eq!(rows.len(), 2, "one row for the read and one for the write: {rows:?}");
    assert!(rows.iter().all(|r| r[0] == "internal" && r[1] == "failure-registry"), "{rows:?}");
    assert!(rows.iter().any(|r| r[2] == "s1"), "the read of a session names it: {rows:?}");
}

// ---------------------------------------------------------------------------------------
// Behaviour 10: a replaced memory cannot be revived.

fn signed(store: &MemoryStore, content: &str, supersedes: Option<&str>) -> String {
    let mut n = NewMemory::new(content, MemoryType::Fact).by(Writer::User);
    n.sot_tags = vec!["GATE".to_string()];
    n.supersedes = supersedes.map(str::to_string);
    store.insert(&n).unwrap().id
}

#[tokio::test]
async fn expire_refuses_a_replaced_or_stale_memory() {
    use commands_common::{command, errors};
    let env = commands_common::Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    commands_common::start(&mut front).await;
    let db = Arc::new(env.db());
    let store = Arc::new(MemoryStore::new(db.clone()));
    let refusal = "was replaced or is stale; add a new memory instead";

    let old = signed(&store, "Go files use tabs", None);
    let new = signed(&store, "Go files use spaces", Some(&old));
    assert_eq!(store.get(&new).unwrap().unwrap().supersedes.as_deref(), Some(old.as_str()));
    let ended = store.get(&old).unwrap().unwrap().valid_to;
    assert!(ended.is_some(), "the supersede closed the old memory");
    for when in ["never", "30"] {
        let said = errors(&command(&mut front, "memory", &format!("expire {old} {when}")).await);
        assert!(said.iter().any(|m| m.contains(refusal)), "{when}: {said:?}");
    }
    store.set_staleness(&old, Staleness::Fresh).unwrap();
    let said = errors(&command(&mut front, "memory", &format!("expire {old} never")).await);
    assert!(said.iter().any(|m| m.contains(refusal)), "a memory that another supersedes stays replaced: {said:?}");
    assert!(store.get(&old).unwrap().unwrap().valid_to.is_some(), "nothing was written");

    let said = errors(&command(&mut front, "memory", &format!("expire {old} 0")).await);
    assert!(said.is_empty(), "0 stays allowed: {said:?}");

    let stale = signed(&store, "The cache lives in the temp folder", None);
    store.set_staleness(&stale, Staleness::Stale).unwrap();
    let said = errors(&command(&mut front, "memory", &format!("expire {stale} never")).await);
    assert!(said.iter().any(|m| m.contains(refusal)), "a stale memory: {said:?}");

    // A memory ended by `expire` itself still comes back with `never`.
    let plain = signed(&store, "Tests run with cargo accept", None);
    assert!(errors(&command(&mut front, "memory", &format!("expire {plain} 0")).await).is_empty());
    assert!(errors(&command(&mut front, "memory", &format!("expire {plain} never")).await).is_empty());
    assert_eq!(store.get(&plain).unwrap().unwrap().valid_to, None);
    commands_common::finish(front, handle).await;
}
