//! 49-01h: the binary reads the renamed tables and columns, and `teff config upgrade` rewrites both kinds of old names.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::{Sandbox, scrub_keys, stderr, stdout};
use rusqlite::Connection;
use teff_core::config::renamed;
use teff_store::{Db, Library, ProjectRef, TeffHome};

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
        let prepared = teff_core::session::prepare_in(TeffHome::at(sb.home.path()), &project).expect("register the project");
        let database = prepared.paths.memory_db();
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
fn projects_export_copies_prompts() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let home = TeffHome::at(tmp.path());
    home.ensure().expect("ensure home");
    let library = Library::open(&home).expect("open the library");
    let register = |id: &str, name: &str| {
        let root = tmp.path().join("user").join(name);
        fs::create_dir_all(root.join(".git")).expect("mkdir .git");
        library.touch(&ProjectRef { id: id.into(), name: name.into(), root: root.clone(), is_git: true }).expect("register the project");
        root.join(".teff").join("state")
    };

    // A project written by this release: the export holds the prompts and their full-text index.
    let fresh = register("abcdef12", "fresh");
    {
        let db = Db::open(&teff_store::memory_db(&fresh)).expect("create the store");
        db.write(|tx| {
            tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s1','worker','manual','efficient',1000,1000)", [])?;
            for (id, input) in [("d1", "rename the quarterly report"), ("d2", "fix the login page")] {
                tx.execute("INSERT INTO prompts (id,session_id,turn,input,understanding,created_at,updated_at) VALUES (?1,'s1',1,?2,'x',1000,1000)", [id, input])?;
            }
            Ok(())
        })
        .expect("seed the prompts");
    }
    let exported = |name: &str| -> PathBuf {
        let out = tmp.path().join(format!("export-{name}"));
        let run = common::run_teff(&["projects", "export", name, "--out", &out.to_string_lossy()], tmp.path(), &[]);
        assert!(run.status.success(), "export of {name} failed: {}", stderr(&run));
        let entries: Vec<_> = fs::read_dir(&out).expect("read the export folder").flatten().collect();
        assert_eq!(entries.len(), 1, "one exported folder");
        teff_store::memory_db(&entries[0].path())
    };

    let new_copy = exported("fresh");
    let conn = Connection::open(&new_copy).expect("open the export");
    assert_eq!(count(&conn, "SELECT count(*) FROM prompts"), 2);
    assert_eq!(count(&conn, "SELECT count(*) FROM prompts_fts WHERE prompts_fts MATCH 'quarterly'"), 1);
    conn.execute("INSERT INTO prompts_fts(prompts_fts) VALUES('integrity-check')", []).expect("prompts_fts integrity-check");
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

/// The files the unit changes whose SQL is not already renamed.
const OWNED: [&str; 8] = [
    "src/cmd/config_upgrade.rs",
    "src/cmd/projects.rs",
    "tests/gate_calibrate.rs",
    "tests/gate_export.rs",
    "tests/projects_test.rs",
    "tests/trace_test.rs",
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
                hits.push(format!("{rel}:{line}: {name}"));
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
