//! Upgrade from a v0.1.0 home and project to the current binary, end to end.
// [SOT:rel:upgrade] v0.1.0 home upgrade test: config warnings, database migration, config migrate, model leftovers

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::{stderr, stdout};
use rusqlite::Connection;
use teff_store::{Library, TeffHome};

/// The newest migration file a v0.1.0 database holds.
const LAST_010_MIGRATION: &str = "0019_batches.sql";
/// Tables the v0.1.0 rows go into; their counts must survive the upgrade.
const COUNTED: [&str; 5] = ["sessions", "messages", "usage_log", "decisions", "memories"];

struct Upgrade {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
    database: PathBuf,
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("mkdir");
    for entry in std::fs::read_dir(from).expect("read fixture dir").flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy fixture file");
        }
    }
}

fn migrations_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-store/src/migrations")
}

/// The SQL file names of the `PROJECT` list in `mod.rs`, in list order (version = position).
fn project_migration_files() -> Vec<String> {
    let source = std::fs::read_to_string(migrations_dir().join("mod.rs")).expect("read migrations/mod.rs");
    let block = source.split("const PROJECT").nth(1).and_then(|s| s.split("];").next()).expect("PROJECT list");
    block
        .lines()
        .filter_map(|line| line.split("include_str!(\"").nth(1))
        .filter_map(|rest| rest.split('"').next())
        .map(str::to_string)
        .collect()
}

/// A v0.1.0 `teff.db`: the 0.1.0 migrations applied in list order, `user_version` set, a few rows.
fn build_v010_database(path: &Path) {
    let all = project_migration_files();
    let upto = all.iter().position(|f| f == LAST_010_MIGRATION).expect("0019 in the list") + 1;
    assert_eq!(upto, 19, "the v0.1.0 list is 19 migrations: {all:?}");
    assert!(all.len() > upto, "the current list must extend the v0.1.0 one");
    let conn = Connection::open(path).expect("create teff.db");
    for file in &all[..upto] {
        let sql = std::fs::read_to_string(migrations_dir().join(file)).expect("read migration");
        conn.execute_batch(&sql).unwrap_or_else(|e| panic!("{file}: {e}"));
    }
    conn.pragma_update(None, "user_version", upto as i64).expect("set user_version");
    conn.execute_batch(
        "INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES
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
           ('mem-init','The repo is a Rust workspace','fact','[\"init\"]',3100,3100);",
    )
    .expect("insert v0.1.0 rows");
}

fn counts(conn: &Connection) -> Vec<(String, i64)> {
    COUNTED
        .iter()
        .map(|t| (t.to_string(), conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0)).expect("count")))
        .collect()
}

fn user_version(conn: &Connection) -> i64 {
    conn.query_row("PRAGMA user_version", [], |r| r.get(0)).expect("user_version")
}

fn has_table(conn: &Connection, name: &str) -> bool {
    conn.query_row("SELECT count(*) FROM sqlite_master WHERE name = ?1", [name], |r| r.get::<_, i64>(0)).expect("master") > 0
}

impl Upgrade {
    /// A v0.1.0 home (fixture copy) and a git-marked project whose `teff.db` is at migration 0019.
    fn new(with_deprecated_keys: bool) -> Self {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        copy_tree(&Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/home-0.1.0"), &home);
        if !with_deprecated_keys {
            std::fs::write(home.join("config.toml"), "").expect("blank config");
        }
        let project = tmp.path().join("project");
        std::fs::create_dir_all(&project).expect("project");
        // a real repository with no commits: `memory reindex` runs git in the project root
        let init = Command::new("git").args(["init", "-q"]).current_dir(&project).output().expect("git init");
        assert!(init.status.success(), "{}", stderr(&init));
        let library = Library::open(&TeffHome::at(&home)).expect("open library");
        let reference = teff_store::project::discover(&project).expect("discover");
        let folder = library.touch(&reference).expect("touch project");
        drop(library);
        let database = folder.join("teff.db");
        build_v010_database(&database);
        Self { _tmp: tmp, home, project, database }
    }

    /// Runs `teff` in the project with no input (a non-interactive run).
    fn teff(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
        common::scrub_keys(&mut cmd);
        cmd.args(args).current_dir(&self.project).stdin(Stdio::null());
        cmd.env("TEFF_HOME", &self.home);
        cmd.env("HOME", self.home.join("user")).env("USERPROFILE", self.home.join("user"));
        cmd.output().expect("execute teff")
    }

    fn db(&self) -> Connection {
        Connection::open(&self.database).expect("open teff.db")
    }

    fn models(&self) -> PathBuf {
        self.home.join("models")
    }

    /// `teff config` lines as `key = value`, without the source comment.
    fn effective(&self) -> Vec<String> {
        let out = self.teff(&["config"]);
        assert!(out.status.success(), "{}", stderr(&out));
        stdout(&out).lines().map(|l| l.split("  # ").next().unwrap_or(l).to_string()).collect()
    }
}

fn tree_bytes(path: &Path) -> u64 {
    std::fs::read_dir(path)
        .expect("read dir")
        .flatten()
        .map(|e| if e.file_type().expect("type").is_dir() { tree_bytes(&e.path()) } else { e.metadata().expect("meta").len() })
        .sum()
}

#[test]
fn the_built_database_is_at_the_v010_version_with_its_rows() {
    let up = Upgrade::new(true);
    let conn = up.db();
    assert_eq!(user_version(&conn), 19);
    assert!(!has_table(&conn, "commits") && !has_table(&conn, "recall_rows"), "no 0.2.0 table yet");
    assert!(counts(&conn).iter().all(|(_, n)| *n > 0), "{:?}", counts(&conn));
}

#[test]
fn config_warns_once_per_deprecated_key_and_the_effective_settings_stay() {
    let up = Upgrade::new(true);
    let out = up.teff(&["config"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let err = stderr(&out);
    for key in ["local.laya", "plan.laya_wait_ms"] {
        let hits: Vec<&str> = err.lines().filter(|l| l.contains(&format!("{key} in "))).collect();
        assert_eq!(hits.len(), 1, "{key} must be warned once:\n{err}");
        assert!(hits[0].contains("deprecated"), "{}", hits[0]);
    }
    let text = stdout(&out);
    let line = |key: &str| text.lines().find(|l| l.starts_with(&format!("{key} = "))).unwrap_or_else(|| panic!("no {key} in:\n{text}")).to_string();
    assert!(line("workflow.gate.pass").contains("0.9"), "{}", line("workflow.gate.pass"));
    assert!(line("workflow.git.base").contains("develop"), "{}", line("workflow.git.base"));
    assert!(line("workflow.checks.test_at_end").contains("full"), "{}", line("workflow.checks.test_at_end"));
    assert!(!text.contains("laya"), "removed keys are not effective settings:\n{text}");

    let without = Upgrade::new(false);
    assert_eq!(up.effective(), without.effective(), "only the removed keys differ");
}

#[test]
fn the_database_migrates_to_the_end_of_the_list_with_row_counts_unchanged() {
    let up = Upgrade::new(true);
    let before = counts(&up.db());
    let old_trace = up.teff(&["trace"]);
    assert!(old_trace.status.success(), "{}", stderr(&old_trace));
    assert!(stdout(&old_trace).contains("old-sess"), "trace reads the old sessions:\n{}", stdout(&old_trace));
    assert_eq!(user_version(&up.db()), 19, "trace opens the database read-only");

    let export = up.teff(&["memory", "export"]);
    assert!(export.status.success(), "{}", stderr(&export));
    let new_trace = up.teff(&["trace"]);
    assert!(new_trace.status.success(), "{}", stderr(&new_trace));
    assert!(stdout(&new_trace).contains("old-sess"), "{}", stdout(&new_trace));

    let conn = up.db();
    assert_eq!(user_version(&conn) as usize, project_migration_files().len());
    assert_eq!(counts(&conn), before);
    for table in ["commits", "recall_rows", "recall_meta"] {
        assert!(has_table(&conn, table), "{table} is missing after the upgrade");
    }
    let harness: i64 = conn
        .query_row("SELECT count(*) FROM pragma_table_info('turn_state') WHERE name = 'harness'", [], |r| r.get(0))
        .expect("table_info");
    assert_eq!(harness, 1, "0021 adds turn_state.harness");
    let trust = |id: &str| -> (String, Option<i64>) {
        conn.query_row("SELECT trust, valid_from FROM memories WHERE id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).expect("memory row")
    };
    assert_eq!(trust("mem-user"), ("user".to_string(), Some(3000)), "a row nobody compiled is the user's");
    assert_eq!(trust("mem-init"), ("model".to_string(), Some(3100)), "an init row is the model's");
}

#[test]
fn memory_reindex_full_fills_the_recall_index_from_the_old_rows() {
    let up = Upgrade::new(true);
    let opened = up.teff(&["memory", "export"]);
    assert!(opened.status.success(), "{}", stderr(&opened));
    // migration 0023 updates the old memory rows after the 0022 triggers exist, so only those are indexed by the upgrade itself
    let early: i64 = up.db().query_row("SELECT count(*) FROM recall_rows WHERE id NOT GLOB 'mem:*'", [], |r| r.get(0)).expect("count");
    assert_eq!(early, 0, "decision rows from before the upgrade are not indexed yet");

    let out = up.teff(&["memory", "reindex", "--full"]);
    assert!(out.status.success(), "{}{}", stdout(&out), stderr(&out));
    let conn = up.db();
    for id in ["dec:dec-1", "dec:dec-2", "mem:mem-user", "mem:mem-init"] {
        let n: i64 = conn.query_row("SELECT count(*) FROM recall_rows WHERE id = ?1", [id], |r| r.get(0)).expect("count");
        assert_eq!(n, 1, "{id} is missing from the recall index");
    }
}

#[test]
fn config_migrate_round_trips_and_keeps_the_settings() {
    let up = Upgrade::new(true);
    let original = std::fs::read_to_string(up.home.join("workflow.json")).expect("read workflow.json");
    let before = up.effective();

    let dry = up.teff(&["config", "migrate", "--global", "--dry-run"]);
    assert!(dry.status.success(), "{}", stderr(&dry));
    let printed = stdout(&dry);
    assert!(printed.contains("preset = \"none\"") && printed.contains("version = 2"), "{printed}");
    assert!(up.home.join("workflow.json").exists() && !up.home.join("workflow.toml").exists(), "a dry run writes nothing");

    let out = up.teff(&["config", "migrate", "--global"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(std::fs::read_to_string(up.home.join("workflow.toml")).expect("workflow.toml"), printed);
    assert!(!up.home.join("workflow.json").exists(), "the JSON is renamed");
    assert_eq!(std::fs::read_to_string(up.home.join("workflow.json.bak")).expect("backup"), original);
    assert_eq!(up.effective(), before, "the settings do not change");
}

#[test]
fn doctor_reports_the_model_leftovers_and_prune_deletes_only_after_a_yes() {
    let up = Upgrade::new(true);
    let laya = up.models().join("laya");
    let bytes = tree_bytes(&laya);
    assert!(bytes > 0 && bytes < 1024, "the stubs are a few bytes: {bytes}");

    let doctor = stdout(&up.teff(&["doctor"]));
    let line = doctor
        .lines()
        .find(|l| l.split_whitespace().take(2).collect::<Vec<_>>() == ["warn", "models"])
        .unwrap_or_else(|| panic!("no `warn models` line in:\n{doctor}"));
    assert!(line.contains(&format!("{bytes} B")) && line.contains("teff models prune"), "{line}");

    let declined = up.teff(&["models", "prune"]);
    assert!(declined.status.success(), "{}", stderr(&declined));
    assert!(stdout(&declined).contains("cancelled"), "{}", stdout(&declined));
    assert_eq!(tree_bytes(&laya), bytes, "nothing is deleted without a yes");

    let yes = up.teff(&["models", "prune", "--yes"]);
    assert!(yes.status.success(), "{}", stderr(&yes));
    assert!(!laya.exists(), "{}", stdout(&yes));
    assert!(up.home.join("config.toml").exists() && up.home.join("workflow.json").exists(), "prune touches only the models");
    let after = stdout(&up.teff(&["doctor"]));
    assert!(
        after.lines().any(|l| l.split_whitespace().take(2).collect::<Vec<_>>() == ["ok", "models"]),
        "{after}"
    );
}
