//! The live run: three milestones on the test model pass check and verify, the run pauses on budget, resumes and compacts.

mod common;

use std::collections::BTreeSet;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;
use teff_store::{Db, TeffHome};

/// The most one `teff` process may run before the test stops it.
const RUN_LIMIT: Duration = Duration::from_secs(45 * 60);
const PROMPT: &str = "Do the tasks in TASKS.md. Plan first: one milestone per task, in order, each accepted by its check command (node check1.js, node check2.js, node check3.js). Change only the files a task names.";

struct Ran {
    code: Option<i32>,
    out: String,
    err: String,
}

impl Ran {
    fn shown(&self) -> String {
        format!("exit {:?}\n--- stdout\n{}\n--- stderr\n{}", self.code, self.out, self.err)
    }
}

/// Runs the binary in `project`, its output kept in `logs/<name>.out` and `.err`; a run past the limit is stopped.
fn teff(project: &Path, logs: &Path, name: &str, args: &[&str]) -> Ran {
    let out_path = logs.join(format!("{name}.out"));
    let err_path = logs.join(format!("{name}.err"));
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    cmd.args(args)
        .current_dir(project)
        .stdin(Stdio::null())
        .stdout(File::create(&out_path).expect("create the stdout log"))
        .stderr(File::create(&err_path).expect("create the stderr log"));
    let mut child = cmd.spawn().expect("start teff");
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for teff") {
            break status;
        }
        if started.elapsed() > RUN_LIMIT {
            let _ = child.kill();
            let _ = child.wait();
            panic!("{name} ran over {RUN_LIMIT:?}; the transcript is in {}", logs.display());
        }
        std::thread::sleep(Duration::from_millis(500));
    };
    let read = |path: &Path| String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned();
    Ran { code: status.code(), out: read(&out_path), err: read(&err_path) }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(dir).args(args).output().expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// A check script that exits 0 once `out<n>.txt` holds the word `done`.
fn check_script(n: usize) -> String {
    format!(
        "const fs = require('fs');\nlet text = '';\ntry {{ text = fs.readFileSync('out{n}.txt', 'utf8'); }} catch (e) {{}}\nprocess.exit(text.trim() === 'done' ? 0 : 1);\n"
    )
}

/// A scratch repository with `tasks` independent tasks, each with a node check that fails until the task is done.
fn project(base: &Path, name: &str, tasks: usize) -> PathBuf {
    let dir = base.join(name);
    std::fs::create_dir_all(dir.join(".teff")).expect("create the project");
    git(&dir, &["init", "-q", "-b", "main"]);
    for (key, value) in [("user.name", "teff test"), ("user.email", "test@example.invalid"), ("commit.gpgsign", "false")] {
        git(&dir, &["config", key, value]);
    }
    let mut list = String::from("# Tasks\n");
    let mut checks = serde_json::Map::new();
    for n in 1..=tasks {
        std::fs::write(dir.join(format!("check{n}.js")), check_script(n)).expect("write a check");
        list.push_str(&format!("{n}. Create out{n}.txt holding the single word done. Accepted by: node check{n}.js\n"));
    }
    for (key, n) in [("typecheck", 1), ("lint", 2), ("test", 3)] {
        if n <= tasks {
            checks.insert(key.to_string(), Value::String(format!("node check{n}.js")));
        }
    }
    std::fs::write(dir.join("TASKS.md"), list).expect("write the tasks");
    std::fs::write(dir.join(".gitignore"), ".teff/\n").expect("write the ignore file");
    let workflow = serde_json::json!({ "checks": Value::Object(checks) });
    std::fs::write(dir.join(".teff").join("workflow.json"), workflow.to_string()).expect("write workflow.json");
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-q", "-m", "tasks"]);
    dir
}

/// The `--set` pairs of every run; the same ones go to the resume.
fn settings(cap: f64) -> Vec<String> {
    let pairs = [
        "workflow.kernel.enabled=true".to_string(),
        "workflow.kernel.plan_at=0.01".to_string(),
        format!("workflow.budget.session_usd={cap:.6}"),
        "context.compact_at=0.05".to_string(),
        "permissions.mode=auto".to_string(),
        r#"permissions.allow=["read(*)", "search(*)", "shell(node check*)"]"#.to_string(),
    ];
    pairs.into_iter().flat_map(|pair| ["--set".to_string(), pair]).collect()
}

fn with_args<'a>(set: &'a [String], tail: &[&'a str]) -> Vec<&'a str> {
    let mut args: Vec<&str> = set.iter().map(String::as_str).collect();
    args.extend_from_slice(tail);
    args
}

/// The project's store in the user's own teff home, where the binary wrote it.
fn store_of(project: &Path) -> PathBuf {
    let found = teff_store::project::discover(project).expect("discover the project");
    TeffHome::resolve().expect("the teff home").library().join(found.folder_name()).join("teff.db")
}

fn strings(db: &Db, sql: &str) -> Vec<String> {
    db.flush().unwrap();
    db.read(|c| Ok(c.prepare(sql)?.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?)).unwrap()
}

fn count(db: &Db, sql: &str) -> i64 {
    db.flush().unwrap();
    db.read(|c| Ok(c.query_row(sql, [], |r| r.get::<_, i64>(0))?)).unwrap()
}

fn spent(db: &Db) -> f64 {
    db.flush().unwrap();
    db.read(|c| Ok(c.query_row("SELECT COALESCE(SUM(cost_usd),0) FROM usage_log", [], |r| r.get::<_, f64>(0))?)).unwrap()
}

/// A run that never reached a model: the run printed an error and no usage.
fn no_model(ran: &Ran) -> bool {
    ran.out.contains("tokens in 0 out 0") && (ran.out.contains("error  ") || ran.err.contains("error  "))
}

fn sidecars(project: &Path) -> Vec<Value> {
    let dir = project.join(".teff").join("plans");
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.file_name().is_some_and(|n| n.to_string_lossy().ends_with(".verify.json")))
        .filter_map(|path| serde_json::from_str::<Value>(&std::fs::read_to_string(path).ok()?).ok())
        .collect()
}

fn listed(value: &Value, key: &str) -> usize {
    value.get(key).and_then(Value::as_array).map_or(0, Vec::len)
}

/// What the project's store must hold after the resume; panics on the first thing missing.
fn assert_finished(project: &Path, store: &Path, before: &BTreeSet<String>) {
    let db = Db::open(store).expect("open the project store again");
    let checkpoints: BTreeSet<u64> = strings(&db, "SELECT detail FROM turn_facts WHERE kind='turn' AND detail LIKE '%\"checkpoint\"%'")
        .iter()
        .filter_map(|detail| serde_json::from_str::<Value>(detail).ok()?.get("checkpoint")?.get("milestone")?.as_u64())
        .collect();
    assert_eq!(checkpoints.len(), 3, "three checkpoint facts with distinct milestones: {checkpoints:?}");
    db.flush().unwrap();
    let evidence: Vec<(Option<String>, String, Option<i64>)> = db
        .read(|c| {
            Ok(c.prepare("SELECT milestone, command, exit_code FROM evidence")?
                .query_map([], |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<i64>>(2)?)))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    let proven: BTreeSet<&str> = evidence
        .iter()
        .filter(|(_, command, code)| command.contains("node check") && *code == Some(0))
        .filter_map(|(milestone, _, _)| milestone.as_deref())
        .collect();
    assert_eq!(proven.len(), 3, "an evidence row with exit code 0 for each milestone's check: {evidence:?}");
    let approved = sidecars(project).iter().filter(|side| listed(side, "hunks") > 0 && listed(side, "open") == 0).count();
    assert!(approved >= 1, "no verify round finished approved; the sidecars are under {}", project.join(".teff").join("plans").display());
    assert!(count(&db, "SELECT COUNT(*) FROM turn_facts WHERE kind='turn' AND detail LIKE '%\"compaction\"%'") >= 1, "no compaction fact");
    assert_eq!(strings(&db, "SELECT stage FROM kernel_state"), ["done"]);
    let ledger = strings(&db, "SELECT kind FROM budget_ledger ORDER BY rowid");
    assert_eq!(ledger.iter().filter(|kind| *kind == "pause").count(), 1, "{ledger:?}");
    assert_eq!(ledger.iter().filter(|kind| *kind == "resume").count(), 1, "{ledger:?}");
    for n in 1..=3 {
        let script = format!("check{n}.js");
        let status = Command::new("node").arg(&script).current_dir(project).status().expect("node runs");
        assert!(status.success(), "{script} still fails");
    }
    let commits: i64 = git(project, &["rev-list", "--count", "HEAD"]).trim().parse().expect("a commit count");
    assert!(commits >= 4, "the run made {} commits, not three", commits - 1);
    let after: BTreeSet<String> = strings(&db, "SELECT id FROM messages").into_iter().collect();
    assert!(before.is_subset(&after) && after.len() > before.len(), "the log is append-only: {} rows before, {} after", before.len(), after.len());
    let pings = count(&db, "SELECT COUNT(*) FROM turn_facts WHERE detail LIKE '%keepalive%'");
    eprintln!("total cost {:.6} usd, keepalive pings {pings}", spent(&db));
}

fn message_ids(store: &Path) -> BTreeSet<String> {
    let db = Db::open(store).expect("open the project store");
    strings(&db, "SELECT id FROM messages").into_iter().collect()
}

fn cost_of(store: &Path) -> f64 {
    spent(&Db::open(store).expect("open the calibration store"))
}

fn remove_project(project: &Path, logs: &Path, name: &str) {
    let id = teff_store::project::discover(project).expect("discover the project").id;
    teff(project, logs, name, &["projects", "rm", &id]);
}

#[test]
#[ignore = "live run on the test model, started only through the heavy wrapper"]
fn live_three_milestones_pause_resume_compact() {
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let base = std::env::temp_dir().join(format!("teff-live-run-{stamp}"));
    std::fs::create_dir_all(&base).expect("create the scratch folder");
    eprintln!("scratch folder: {}", base.display());
    let git_ok = Command::new("git").arg("--version").output().is_ok_and(|o| o.status.success());
    let node_ok = Command::new("node").arg("--version").output().is_ok_and(|o| o.status.success());
    assert!(git_ok && node_ok, "the live run needs git and node on the path");

    // Calibration: the cost of the first milestone alone sets the cap.
    let first = project(&base, "first", 1);
    teff(&first, &base, "init-first", &["init-teff", "--yes"]);
    let task = "Do the task in TASKS.md. Its check command is node check1.js.";
    let calibrated = teff(&first, &base, "calibrate", &with_args(&settings(5.0), &["run", task]));
    if no_model(&calibrated) {
        eprintln!("no test model configured");
        let _ = std::fs::remove_dir_all(&base);
        return;
    }
    assert_eq!(calibrated.code, Some(0), "the calibration run: {}", calibrated.shown());
    let cost = cost_of(&store_of(&first));
    assert!(cost > 0.0, "the calibration run has no priced usage, so no cap can be set: {}", calibrated.shown());
    let cap = cost * 1.5;
    eprintln!("calibration cost {cost:.6} usd, cap {cap:.6} usd");

    // Run 1 pauses on budget; run 2 resumes and finishes.
    let main = project(&base, "main", 3);
    teff(&main, &base, "init-main", &["init-teff", "--yes"]);
    let store = store_of(&main);
    eprintln!("store: {}", store.display());
    let set = settings(cap);
    let run1 = teff(&main, &base, "run1", &with_args(&set, &["run", PROMPT]));
    assert_eq!(run1.code, Some(3), "run 1 must pause on budget: {}", run1.shown());
    assert!(run1.err.contains("paused: budget; resume with: teff run --resume"), "{}", run1.shown());
    let before = message_ids(&store);
    let run2 = teff(&main, &base, "run2", &with_args(&set, &["run", "--resume"]));
    assert_eq!(run2.code, Some(0), "run 2 must finish: {}", run2.shown());
    assert_finished(&main, &store, &before);

    // A passing run leaves nothing behind.
    remove_project(&main, &base, "remove-main");
    remove_project(&first, &base, "remove-first");
    let _ = std::fs::remove_dir_all(&base);
}
