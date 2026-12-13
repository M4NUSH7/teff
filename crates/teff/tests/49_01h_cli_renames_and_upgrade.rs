//! 49-01h: the binary reads the renamed tables and columns, `teff config upgrade` rewrites both kinds of old names, and old homes upgrade and run.

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::{Sandbox, scrub_keys, stderr, stdout};
use rusqlite::Connection;
use teff_core::config::renamed;
use teff_store::{Db, Library, ProjectRef, TeffHome};

/// The newest migration file a v0.1.0 database holds.
const LAST_010_MIGRATION: &str = "0019_batches.sql";
/// The migration that renames the stored names; a 0.2.x database does not have it yet.
const RENAME_MIGRATION: &str = "0030_rename_batch.sql";

/// The answer columns of the old table, in the order `old_answer` fills them.
const ANSWER_COLUMNS: &str = "id, session_id, use_no, card_sha, card, question, kind, options, probabilities, decoded, checkpoint, cached, gate_decision_id, created_at, judge, judge_model, context_sha, latency_ms, first_probabilities, \"cascade\", reviewer_model, source, question_sha";

/// Rows of a 0.2.x database under the old names: a session, three calls with their role in `agent_type` and two prompts in `decisions`.
const OLD_ROWS: &str = "
INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s1','orchestrator','manual','efficient',1000,1500);
INSERT INTO usage_log (id,session_id,turn,provider,model_requested,input,output,cost_usd,created_at,agent_type) VALUES
  ('u1','s1',1,'acme','planner-large',100,20,0.25,1100,'worker'),
  ('u2','s1',2,'acme','coder-small',50,10,0.05,2100,'reviewer'),
  ('u3','s1',3,'acme','coder-small',50,10,0.05,2200,'worker');
INSERT INTO decisions (id,session_id,turn,input,understanding,created_at,updated_at) VALUES
  ('d1','s1',1,'rename the quarterly report','about reports',1000,1000),
  ('d2','s1',2,'fix the login page','about login',2000,2000);
";

/// Rows of a v0.1.0 database: sessions, messages, calls, prompts and memories.
const V010_ROWS: &str = "
INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES
  ('old-session-1','worker','manual','efficient',1000,1500),
  ('old-session-2','reviewer','manual','efficient',2000,2500);
INSERT INTO messages (id,session_id,turn,seq,role,content,created_at) VALUES
  ('m1','old-session-1',1,0,'user','Inspect the sources',1000),
  ('m2','old-session-1',1,1,'assistant','Looked at them',1100),
  ('m3','old-session-2',1,0,'user','Review the change',2000);
INSERT INTO usage_log (id,session_id,turn,provider,model_requested,input,output,cost_usd,created_at) VALUES
  ('u1','old-session-1',1,'acme','planner-large',100,20,0.25,1100),
  ('u2','old-session-2',1,'acme','coder-small',50,10,0.05,2100);
INSERT INTO decisions (id,session_id,turn,input,understanding,created_at,updated_at) VALUES
  ('dec-1','old-session-1',1,'Inspect the sources','read the sources',1000,1000),
  ('dec-2','old-session-2',1,'Review the change','review the diff',2000,2000);
INSERT INTO memories (id,content,type,sources,created_at,updated_at) VALUES
  ('mem-user','Tests run with make test','convention','[]',3000,3000),
  ('mem-init','The repo is a Rust workspace','fact','[\"init\"]',3100,3100);
";

/// The judge probabilities of the calibrate sample, as (P(true), count, successes).
const GROUPS: [(f64, usize, usize); 5] = [(0.95, 20, 20), (0.85, 15, 15), (0.6, 10, 5), (0.4, 10, 5), (0.05, 20, 0)];

/// A workflow file holding two removed keys.
const OLD_WORKFLOW: &str = "# my workflow\nversion = 2\n\n[budget]\nsession_usd = 5.0\non_limit = \"pause\"\n\n[subagents]\nmax = 4\n";
/// A config file holding the old judge table, a consent flag and comments.
const OLD_CONFIG: &str = "# machine\n[general]\nupdate_check = false\n\n# the judge settings\n[local]\njudge = \"laya\"\njudge_remote_ok = true\njudge_cooldown_s = 30\n";
/// A project with neither kind of old name.
const CLEAN_WORKFLOW: &str = "version = 2\n\n[git]\nbase = \"main\"\n";
const CLEAN_CONFIG: &str = "[general]\nupdate_check = false\n\n[judge]\nmode = \"auto\"\n";
const NOTHING: &str = "nothing to upgrade";

fn migrations_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-store/src/migrations")
}

/// The SQL file names of the `PROJECT` list in `mod.rs`, in list order (version = position).
fn project_migration_files() -> Vec<String> {
    let source = fs::read_to_string(migrations_dir().join("mod.rs")).expect("read migrations/mod.rs");
    let block = source.split("const PROJECT").nth(1).and_then(|s| s.split("];").next()).expect("PROJECT list");
    block
        .lines()
        .filter_map(|line| line.split("include_str!(\"").nth(1))
        .filter_map(|rest| rest.split('"').next())
        .map(str::to_string)
        .collect()
}

/// A `teff.db` with the given migration files applied in order and `user_version` set.
fn database_at(path: &Path, files: &[String]) -> Connection {
    let conn = Connection::open(path).expect("create teff.db");
    for file in files {
        let sql = fs::read_to_string(migrations_dir().join(file)).expect("read migration");
        conn.execute_batch(&sql).unwrap_or_else(|e| panic!("{file}: {e}"));
    }
    conn.pragma_update(None, "user_version", files.len() as i64).expect("set user_version");
    conn
}

/// A v0.1.0 `teff.db`: the first 19 migrations and a few rows.
fn build_v010_database(path: &Path) {
    let all = project_migration_files();
    let upto = all.iter().position(|f| f == LAST_010_MIGRATION).expect("0019 in the list") + 1;
    assert!(all.len() > upto, "the current list must extend the v0.1.0 one");
    let conn = database_at(path, &all[..upto]);
    conn.execute_batch(V010_ROWS).expect("insert v0.1.0 rows");
}

/// One answer row of the old table with every column set.
fn old_answer(id: &str, judge: &str) -> String {
    format!(
        "INSERT INTO laya_answers ({ANSWER_COLUMNS}) VALUES ('{id}', 's1', 7, 'card-sha', 'the card', 'which?', 'choice', '[\"a\",\"b\"]', '[0.9,0.1]', 'a', 'full', 1, NULL, 11, '{judge}', 'model-x', 'ctx-sha', 42, '[0.8,0.2]', '[\"first\"]', 'model-y', 'google', 'q-sha')"
    )
}

/// A 0.2.x `teff.db`: every migration but the rename one, with rows under the old names.
fn build_v02x_database(path: &Path) {
    let all = project_migration_files();
    let (last, before) = all.split_last().expect("migration list");
    assert_eq!(last, RENAME_MIGRATION, "the rename migration is registered last");
    let conn = database_at(path, before);
    conn.execute_batch(OLD_ROWS).expect("insert 0.2.x rows");
    for (id, judge) in [("a-laya", "laya"), ("a-remote", "remote"), ("a-fallback", "fallback")] {
        conn.execute_batch(&old_answer(id, judge)).expect("insert an old answer");
    }
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("mkdir");
    for entry in fs::read_dir(from).expect("read fixture dir").flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

fn bak(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".bak");
    PathBuf::from(name)
}

fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|l| l.trim_end() == line)
}

fn table(text: &str) -> toml::Table {
    toml::from_str(text).unwrap_or_else(|e| panic!("not TOML: {e}\n{text}"))
}

fn count(conn: &Connection, sql: &str) -> i64 {
    conn.query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}: {e}"))
}

fn pairs(conn: &Connection, sql: &str) -> Vec<(String, String)> {
    let mut stmt = conn.prepare(sql).unwrap_or_else(|e| panic!("{sql}: {e}"));
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).expect("query");
    rows.collect::<Result<Vec<_>, _>>().expect("rows")
}

fn user_version(conn: &Connection) -> i64 {
    count(conn, "PRAGMA user_version")
}

/// A set-up installation with one registered project; its database is not created yet.
struct World {
    sb: Sandbox,
    project: PathBuf,
    database: PathBuf,
}

impl World {
    fn new() -> World {
        let sb = Sandbox::new(&[]);
        let setup = sb.setup_offline();
        assert!(setup.status.success(), "setup failed: {}", stderr(&setup));
        let project = sb.home.path().join("user").join("repo");
        fs::create_dir_all(&project).expect("create the project");
        let init = Command::new("git").args(["init", "-q"]).current_dir(&project).output().expect("git init");
        assert!(init.status.success(), "{}", stderr(&init));
        let reference = teff_store::project::discover(&project).expect("discover the project");
        let library = Library::open(&TeffHome::at(sb.home.path())).expect("open the library");
        let folder = library.touch(&reference).expect("register the project");
        drop(library);
        let database = folder.join("teff.db");
        World { sb, project, database }
    }

    fn home(&self) -> &Path {
        self.sb.home.path()
    }

    /// Runs `teff` in the project with the sandbox's home and command-compressor pins.
    fn teff(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
        scrub_keys(&mut cmd);
        let user = self.home().join("user");
        cmd.args(args)
            .current_dir(&self.project)
            .stdin(Stdio::null())
            .env("TEFF_HOME", self.home())
            .env("HOME", &user)
            .env("USERPROFILE", &user)
            .env("TEFF_RTK_PINS", &self.sb.rtk.pins_file)
            .env("PATH", self.sb.path_with_bin());
        cmd.output().expect("execute teff")
    }

    /// Runs a command that must exit 0 and returns its standard output.
    fn ok(&self, args: &[&str]) -> String {
        let out = self.teff(args);
        assert!(out.status.success(), "teff {args:?} failed:\n{}\n{}", stdout(&out), stderr(&out));
        stdout(&out)
    }

    fn conn(&self) -> Connection {
        Connection::open(&self.database).expect("open teff.db")
    }
}

/// The calibrate sample: 75 answers of use 2, each linked to a decision with a known outcome.
fn seed_sample(db: &Db) {
    db.write(move |tx| {
        tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s','orchestrator','auto','efficient',0,0)", [])?;
        for (id, outcome) in [("ok", "success"), ("bad", "failure")] {
            tx.execute(
                "INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,behaviour,hard,soft,missing,conflicts,evidence_refs,outcome,created_at)
                VALUES (?1,'s',1,'T','plan',1,'yes',0.9,'proceed','[]','[]','[]','[]','[]',?2,1)",
                rusqlite::params![id, outcome],
            )?;
        }
        let mut n = 0;
        for &(p, total, successes) in &GROUPS {
            for i in 0..total {
                let decision = if i < successes { "ok" } else { "bad" };
                // An answer inside the default band is unsure: its row says unknown.
                let (probabilities, decoded) = if (0.30..=0.90).contains(&p) {
                    ("[0.5]".to_string(), "\"unknown\"".to_string())
                } else {
                    (format!("[{p}]"), format!("{{\"noul\":{}}}", p >= 0.5))
                };
                tx.execute(
                    "INSERT INTO judge_answers (id,session_id,use_no,card_sha,card,question,kind,options,probabilities,decoded,checkpoint,cached,gate_decision_id,created_at,judge,first_probabilities)
                    VALUES (?1,'s',2,'sha',?2,'Does the plan cover the task?','noul','[]',?3,?4,'ck',0,?5,?6,'remote',?7)",
                    rusqlite::params![format!("a{n}"), format!("card {n}"), probabilities, decoded, decision, n as i64, format!("[{p}]")],
                )?;
                n += 1;
            }
        }
        Ok(())
    })
    .expect("seed the sample");
}

/// Four remote answers of the last week, one of them unknown, and one call, all under the new names.
fn seed_judge(db: &Db) {
    let now = teff_store::now_ms();
    db.write(move |tx| {
        tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s','orchestrator','auto','efficient',0,0)", [])?;
        tx.execute(
            "INSERT INTO usage_log (id,session_id,turn,provider,model_requested,input,output,cost_usd,role,created_at) VALUES ('u','s',1,'p','m',100,20,0.25,'worker',?1)",
            [now],
        )?;
        for i in 0..4 {
            tx.execute(
                "INSERT INTO judge_answers (id,use_no,card_sha,card,question,kind,options,probabilities,decoded,checkpoint,cached,created_at,judge)
                VALUES (?1,1,'sha','card','q','noul','[]','[]',?2,'none',0,?3,'remote')",
                rusqlite::params![format!("q{i}"), if i == 0 { "\"unknown\"" } else { "true" }, now],
            )?;
        }
        Ok(())
    })
    .expect("seed the judge answers");
}

/// A project folder and a home folder for the config commands, with a cleared environment.
struct Folders {
    home: tempfile::TempDir,
    project: tempfile::TempDir,
}

impl Folders {
    fn new() -> Folders {
        Folders { home: tempfile::tempdir().expect("home"), project: tempfile::tempdir().expect("project") }
    }

    /// Runs `teff config upgrade <args>` in the project so no provider key reaches it.
    fn upgrade(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
        cmd.env_clear();
        for keep in ["PATH", "SystemRoot", "TMP", "TEMP"] {
            if let Some(v) = std::env::var_os(keep) {
                cmd.env(keep, v);
            }
        }
        cmd.args(["config", "upgrade"])
            .args(args)
            .env("TEFF_HOME", self.home.path())
            .env("HOME", self.home.path().join("user"))
            .env("USERPROFILE", self.home.path().join("user"))
            .current_dir(self.project.path())
            .stdin(Stdio::null())
            .output()
            .expect("run teff")
    }

    /// Writes a file of the project's `.teff/` folder.
    fn write(&self, name: &str, text: &str) -> PathBuf {
        let dir = self.project.path().join(".teff");
        fs::create_dir_all(&dir).expect("create the folder");
        let path = dir.join(name);
        fs::write(&path, text).expect("write the file");
        path
    }
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The lines `config upgrade` prints for `OLD_WORKFLOW` and `OLD_CONFIG` together.
fn combined_lines() -> Vec<String> {
    let consent = renamed::TABLE.iter().find(|e| e.key == "local.judge_remote_ok").expect("the consent entry").text;
    vec![
        "moved workflow.subagents.max to subagents.max".to_string(),
        "dropped workflow.budget.on_limit: the run pauses at the limit".to_string(),
        "moved local.judge to judge.mode".to_string(),
        "moved local.judge_cooldown_s to judge.cooldown_s".to_string(),
        format!("dropped local.judge_remote_ok: {consent}"),
    ]
}

#[test]
fn doctor_reads_the_renamed_tables() {
    let w = World::new();
    seed_judge(&Db::open(&w.database).expect("create teff.db"));
    let out = w.teff(&["doctor"]);
    let text = stdout(&out);
    assert!(out.status.success(), "doctor failed:\n{text}\n{}", stderr(&out));
    let judge: Vec<&str> = text.lines().filter(|l| l.split_whitespace().nth(1) == Some("judge")).collect();
    assert!(judge.iter().any(|l| l.contains("unknown rate remote 25% (4 questions, 7 days)")), "the judge counts are read from judge_answers:\n{text}");
    assert!(!judge.iter().any(|l| l.contains("could not read judge counts")), "{text}");
}

#[test]
fn gate_export_and_calibrate_use_judge_answers() {
    let w = World::new();
    seed_sample(&Db::open(&w.database).expect("create teff.db"));
    let dir = w.home().join("gate-out");
    let export = w.ok(&["gate", "export", "--out", &dir.to_string_lossy()]);
    assert!(export.contains("gate-u2-does-the-plan-cover-the-task.csv  40 rows"), "{export}");
    assert!(export.contains("35 abstain band"), "{export}");
    let csv = read(&dir.join("gate-u2-does-the-plan-cover-the-task.csv"));
    assert_eq!(csv.lines().count(), 41, "the header and 40 rows: {csv}");

    let calibrate = w.ok(&["gate", "calibrate"]);
    let lines: Vec<&str> = calibrate.lines().collect();
    assert_eq!(
        lines,
        [
            "current band    0.30-0.90",
            "suggested band  0.39-0.61   (target 0.95)",
            "settled answers use 2: 75",
            "sent to the reviewer  now 47%, suggested 27%",
            "change with: teff gate calibrate --apply user  (or project)",
        ],
        "{calibrate}"
    );
}

#[test]
fn stats_reads_role() {
    let w = World::new();
    build_v02x_database(&w.database);
    let text = w.ok(&["stats", "--json"]);
    let report: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("not JSON: {e}\n{text}"));
    let rows = report["by_agent"].as_array().expect("by_agent");
    let calls: BTreeMap<&str, i64> = rows.iter().map(|r| (r["agent"].as_str().expect("agent"), r["calls"].as_i64().expect("calls"))).collect();
    assert_eq!(calls, BTreeMap::from([("reviewer", 1), ("worker", 2)]), "{text}");
    let cost = |agent: &str| rows.iter().find(|r| r["agent"] == agent).and_then(|r| r["cost_usd"].as_f64()).expect("cost");
    assert!((cost("worker") - 0.30).abs() < 1e-9 && (cost("reviewer") - 0.05).abs() < 1e-9, "{text}");
    let conn = w.conn();
    assert_eq!(pairs(&conn, "SELECT id, role FROM usage_log ORDER BY id"), [("u1", "worker"), ("u2", "reviewer"), ("u3", "worker")].map(|(a, b)| (a.to_string(), b.to_string())));
}

#[test]
fn projects_export_copies_prompts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = TeffHome::at(tmp.path());
    home.ensure().expect("ensure home");
    let library = Library::open(&home).expect("open the library");
    let register = |id: &str, name: &str| {
        let root = tmp.path().join("user").join(name);
        fs::create_dir_all(root.join(".git")).expect("mkdir .git");
        library.touch(&ProjectRef { id: id.into(), name: name.into(), root, is_git: true }).expect("register the project")
    };

    // A project written by this release: the export holds the prompts and their full-text index.
    let fresh = register("abcdef12", "fresh");
    {
        let db = Db::open(&fresh.join("teff.db")).expect("create teff.db");
        db.write(|tx| {
            tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s1','worker','manual','efficient',1000,1000)", [])?;
            for (id, input) in [("d1", "rename the quarterly report"), ("d2", "fix the login page")] {
                tx.execute("INSERT INTO prompts (id,session_id,turn,input,understanding,created_at,updated_at) VALUES (?1,'s1',1,?2,'x',1000,1000)", [id, input])?;
            }
            Ok(())
        })
        .expect("seed the prompts");
    }
    // A project from the release before: its database still has the old names.
    let legacy = register("11111111", "legacy");
    build_v02x_database(&legacy.join("teff.db"));

    let exported = |name: &str| -> PathBuf {
        let out = tmp.path().join(format!("export-{name}"));
        let run = common::run_teff(&["projects", "export", name, "--out", &out.to_string_lossy()], tmp.path(), &[]);
        assert!(run.status.success(), "export of {name} failed: {}", stderr(&run));
        let entries: Vec<_> = fs::read_dir(&out).expect("read the export folder").flatten().collect();
        assert_eq!(entries.len(), 1, "one exported folder");
        entries[0].path().join("teff.db")
    };

    let new_copy = exported("fresh");
    let conn = Connection::open(&new_copy).expect("open the export");
    assert_eq!(count(&conn, "SELECT count(*) FROM prompts"), 2);
    assert_eq!(count(&conn, "SELECT count(*) FROM sqlite_master WHERE name IN ('decisions', 'decisions_fts')"), 0, "no old table in a new export");
    assert_eq!(count(&conn, "SELECT count(*) FROM prompts_fts WHERE prompts_fts MATCH 'quarterly'"), 1);
    conn.execute("INSERT INTO prompts_fts(prompts_fts) VALUES('integrity-check')", []).expect("prompts_fts integrity-check");

    // The export of an old project opens under this release and keeps its prompts.
    let old_copy = exported("legacy");
    drop(Db::open(&old_copy).expect("open the old export"));
    let conn = Connection::open(&old_copy).expect("open the old export");
    assert_eq!(
        pairs(&conn, "SELECT id, input FROM prompts ORDER BY id"),
        [("d1", "rename the quarterly report"), ("d2", "fix the login page")].map(|(a, b)| (a.to_string(), b.to_string()))
    );
    assert_eq!(count(&conn, "SELECT count(*) FROM sqlite_master WHERE name IN ('decisions', 'decisions_fts')"), 0, "the old names are renamed on import");
}

#[test]
fn upgrade_combines_both_rewrites() {
    let f = Folders::new();
    let workflow = f.write("workflow.toml", OLD_WORKFLOW);
    let config = f.write("config.toml", OLD_CONFIG);
    let out = f.upgrade(&[]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    for line in combined_lines() {
        assert_eq!(text.lines().filter(|l| l.trim_end() == line).count(), 1, "one list holds `{line}` once:\n{text}");
    }
    assert_eq!(text.lines().filter(|l| l.starts_with("wrote ")).count(), 2, "one wrote line per file: {text}");

    let new_config = read(&config);
    let parsed = table(&new_config);
    assert_eq!(parsed["subagents"]["max"].as_integer(), Some(4), "{new_config}");
    assert_eq!(parsed["judge"]["mode"].as_str(), Some("auto"), "the old judge value is the new mode: {new_config}");
    assert_eq!(parsed["judge"]["cooldown_s"].as_integer(), Some(30), "{new_config}");
    assert!(!parsed.contains_key("local") && parsed["judge"].get("consent").is_none(), "no old table and no carried consent: {new_config}");
    assert!(new_config.contains("# machine") && new_config.contains("# the judge settings"), "the comments stay: {new_config}");
    let new_workflow = read(&workflow);
    assert!(!new_workflow.contains("subagents") && !new_workflow.contains("on_limit"), "{new_workflow}");
    assert!(new_workflow.contains("session_usd = 5.0"), "{new_workflow}");
    assert_eq!(read(&bak(&workflow)), OLD_WORKFLOW, "workflow.toml.bak holds the old text");
    assert_eq!(read(&bak(&config)), OLD_CONFIG, "config.toml.bak holds the text from before both rewrites");
}

#[test]
fn upgrade_dry_run_writes_nothing() {
    let f = Folders::new();
    let workflow = f.write("workflow.toml", OLD_WORKFLOW);
    let config = f.write("config.toml", OLD_CONFIG);
    let out = f.upgrade(&["--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    for line in combined_lines() {
        assert!(has_line(&text, &line), "the dry run lists `{line}`:\n{text}");
    }
    assert!(!text.contains("wrote"), "{text}");
    assert_eq!(read(&workflow), OLD_WORKFLOW, "the workflow file is byte for byte as it was");
    assert_eq!(read(&config), OLD_CONFIG, "the config file is byte for byte as it was");
    assert!(!bak(&workflow).exists() && !bak(&config).exists(), "a dry run makes no backup");
}

#[test]
fn upgrade_clean_project_says_so() {
    let f = Folders::new();
    let workflow = f.write("workflow.toml", CLEAN_WORKFLOW);
    let config = f.write("config.toml", CLEAN_CONFIG);
    let out = f.upgrade(&[]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert!(has_line(&stdout(&out), NOTHING), "{}", stdout(&out));
    assert_eq!(read(&workflow), CLEAN_WORKFLOW);
    assert_eq!(read(&config), CLEAN_CONFIG);
    assert!(!bak(&workflow).exists() && !bak(&config).exists(), "an untouched file gets no backup");

    // An old judge table alone is something to upgrade.
    let old = Folders::new();
    old.write("workflow.toml", CLEAN_WORKFLOW);
    old.write("config.toml", "[local]\njudge_cooldown_s = 30\n");
    let out = old.upgrade(&[]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert!(!has_line(&stdout(&out), NOTHING), "an old [local] table is not clean:\n{}", stdout(&out));
    assert!(has_line(&stdout(&out), "moved local.judge_cooldown_s to judge.cooldown_s"), "{}", stdout(&out));
}

#[test]
fn home_010_upgrades_and_runs() {
    let w = World::new();
    copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/home-0.1.0"), w.home());
    build_v010_database(&w.database);
    let before = w.conn();
    let counted = ["sessions", "messages", "usage_log", "memories"].map(|t| (t, count(&before, &format!("SELECT count(*) FROM {t}"))));
    assert_eq!(count(&before, "SELECT count(*) FROM decisions"), 2);
    drop(before);

    w.ok(&["config", "upgrade", "--global"]);
    let stats = w.ok(&["stats"]);
    assert!(!stats.trim().is_empty(), "stats printed nothing");
    let doctor = w.ok(&["doctor"]);

    let conn = w.conn();
    assert_eq!(user_version(&conn) as usize, project_migration_files().len(), "the database is migrated to the end of the list");
    for (table, n) in counted {
        assert_eq!(count(&conn, &format!("SELECT count(*) FROM {table}")), n, "{table} keeps its rows");
    }
    assert_eq!(count(&conn, "SELECT count(*) FROM prompts"), 2, "the 0.1.0 prompts are in the renamed table");
    assert_eq!(count(&conn, "SELECT count(*) FROM sqlite_master WHERE name = 'decisions'"), 0);
    assert!(bak(&w.database).is_file(), "the upgrade keeps a copy of the old database");
    assert!(doctor.lines().any(|l| l.contains("teff.db.bak")), "doctor names the copy:\n{doctor}");
}

#[test]
fn home_02x_upgrades_and_keeps_rows() {
    let w = World::new();
    build_v02x_database(&w.database);
    fs::write(w.home().join("config.toml"), "[local]\njudge = \"laya\"\njudge_cooldown_s = 30\n").expect("write the 0.2.x config");

    let upgrade = w.ok(&["config", "upgrade", "--global"]);
    assert!(has_line(&upgrade, "moved local.judge to judge.mode"), "the old [local] table of the home is rewritten:\n{upgrade}");
    w.ok(&["stats"]);
    w.ok(&["doctor"]);

    let conn = w.conn();
    assert_eq!(user_version(&conn) as usize, project_migration_files().len());
    assert_eq!(
        pairs(&conn, "SELECT id, input FROM prompts ORDER BY id"),
        [("d1", "rename the quarterly report"), ("d2", "fix the login page")].map(|(a, b)| (a.to_string(), b.to_string()))
    );
    assert_eq!(
        pairs(&conn, "SELECT id, judge FROM judge_answers ORDER BY id"),
        [("a-fallback", "fallback"), ("a-laya", "scripted"), ("a-remote", "remote")].map(|(a, b)| (a.to_string(), b.to_string()))
    );
    assert_eq!(
        pairs(&conn, "SELECT id, role FROM usage_log ORDER BY id"),
        [("u1", "worker"), ("u2", "reviewer"), ("u3", "worker")].map(|(a, b)| (a.to_string(), b.to_string()))
    );
    assert_eq!(count(&conn, "SELECT count(*) FROM sqlite_master WHERE name IN ('decisions', 'laya_answers', 'decisions_fts')"), 0);
    let config = table(&read(&w.home().join("config.toml")));
    assert_eq!(config["judge"]["mode"].as_str(), Some("auto"));
}

#[test]
fn doctor_reports_the_backup() {
    let w = World::new();
    build_v02x_database(&w.database);
    w.ok(&["stats"]);
    let backup = bak(&w.database);
    let size = fs::metadata(&backup).expect("the upgrade keeps a copy of the old database").len();
    assert!(size > 0, "the copy is empty");

    let out = w.teff(&["doctor"]);
    let text = stdout(&out);
    assert!(out.status.success(), "doctor failed:\n{text}\n{}", stderr(&out));
    let line = text.lines().find(|l| l.contains("teff.db.bak")).unwrap_or_else(|| panic!("doctor does not name the copy:\n{text}"));
    assert!(line.contains(&format!("{size} bytes")), "the line gives the size in bytes ({size}): {line}");
    assert!(!line.starts_with("fail"), "{line}");
    assert_eq!(fs::metadata(&backup).expect("doctor leaves the copy").len(), size, "doctor does not touch the copy");
}

/// Statements that build a database as the 0.1.0 release left it, before the rename: the one place an old table name belongs.
const OLD_SCHEMA_FIXTURES: [(&str, &str); 1] = [("tests/upgrade_010.rs", "into decisions")];

/// The files the unit changes whose SQL is not already renamed.
const OWNED: [&str; 9] = [
    "src/cmd/config_upgrade.rs",
    "src/cmd/projects.rs",
    "tests/gate_calibrate.rs",
    "tests/gate_export.rs",
    "tests/projects_test.rs",
    "tests/trace_test.rs",
    "tests/upgrade_010.rs",
    "tests/44_12c_judge_section_cli.rs",
    "tests/45_16e_refusals_teff_binary.rs",
];

/// Words that make a string literal SQL text.
const SQL_WORDS: [&str; 9] = ["select", "insert", "update", "delete", "create", "alter", "drop", "pragma", "from"];
/// Words after which a table name follows.
const TABLE_WORDS: [&str; 8] = ["from", "into", "update", "join", "table", "exists", "on", "references"];

/// The old stored names one SQL literal holds, each as the text that matched.
fn old_names(literal: &str) -> Vec<String> {
    let lower = literal.to_lowercase();
    let words: Vec<&str> = lower.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).collect();
    if !words.iter().any(|w| SQL_WORDS.contains(w)) {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for (i, word) in words.iter().enumerate() {
        if word.contains("laya") || word.contains("agent_type") || word.starts_with("decisions_fts") || word.starts_with("recall_decisions") {
            hits.push((*word).to_string());
        }
        if *word == "decisions" && i > 0 && TABLE_WORDS.contains(&words[i - 1]) {
            hits.push(format!("{} decisions", words[i - 1]));
        }
    }
    hits
}


#[test]
fn owned_files_have_no_old_sql_names() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut hits = Vec::new();
    for rel in OWNED {
        let text = fs::read_to_string(root.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
        for (line, literal) in literals(&text) {
            for name in old_names(&literal) {
                let exempt = OLD_SCHEMA_FIXTURES.iter().any(|(file, allowed)| *file == rel && *allowed == name);
                if !exempt {
                    hits.push(format!("{rel}:{line}: {name}"));
                }
            }
        }
    }
    assert!(hits.is_empty(), "{} old names in SQL text, first:\n{}", hits.len(), hits[..hits.len().min(12)].join("\n"));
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
