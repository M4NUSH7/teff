//! 46-07c: `teff config upgrade [--global] [--dry-run]` moves the removed workflow keys of one file pair to their replacements.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const MOVED: &str = "moved workflow.subagents.max to subagents.max";
const DROPPED: &str = "dropped workflow.budget.on_limit: the run pauses at the limit";
const KEPT: &str = "kept workflow.subagents.max: subagents.max already has a value";
const NOTHING: &str = "nothing to upgrade";

/// A workflow file holding two removed keys.
const OLD_WORKFLOW: &str = "# my workflow\nversion = 2\n\n[budget]\nsession_usd = 5.0\non_limit = \"pause\"\n\n[subagents]\nmax = 4\n";
const OLD_CONFIG: &str = "# machine\n[general]\nupdate_check = false\n";
/// A workflow file and a config file holding no removed key.
const CLEAN_WORKFLOW: &str = "version = 2\n\n[git]\nbase = \"main\"\n";

struct Sandbox {
    home: tempfile::TempDir,
    project: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Sandbox {
        Sandbox { home: tempfile::tempdir().expect("home"), project: tempfile::tempdir().expect("project") }
    }

    /// Runs `teff config upgrade <args>` in the project with a cleared environment so no provider key reaches it.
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

    /// The project's `.teff/` folder.
    fn project_dir(&self) -> PathBuf {
        self.project.path().join(".teff")
    }

    /// The user home folder.
    fn home_dir(&self) -> &Path {
        self.home.path()
    }
}

fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    fs::create_dir_all(dir).expect("create the folder");
    let path = dir.join(name);
    fs::write(&path, text).expect("write the file");
    path
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn has_line(text: &str, line: &str) -> bool {
    text.lines().any(|l| l.trim_end() == line)
}

fn backup(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(".bak");
    PathBuf::from(name)
}

fn table(text: &str) -> toml::Table {
    toml::from_str(text).unwrap_or_else(|e| panic!("not TOML: {e}\n{text}"))
}

#[test]
fn dry_run_prints_and_writes_nothing() {
    let s = Sandbox::new();
    let workflow = write(&s.project_dir(), "workflow.toml", OLD_WORKFLOW);
    let config = write(&s.project_dir(), "config.toml", OLD_CONFIG);
    let out = s.upgrade(&["--dry-run"]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(has_line(&text, DROPPED), "a dropped line: {text}");
    assert!(has_line(&text, MOVED), "a moved line: {text}");
    assert_eq!(read(&workflow), OLD_WORKFLOW, "the workflow file is byte for byte as it was");
    assert_eq!(read(&config), OLD_CONFIG, "the config file is byte for byte as it was");
    assert!(!backup(&workflow).exists() && !backup(&config).exists(), "a dry run makes no backup");
}

#[test]
fn upgrade_writes_both_files_and_backups() {
    let s = Sandbox::new();
    let workflow = write(&s.project_dir(), "workflow.toml", OLD_WORKFLOW);
    let config = write(&s.project_dir(), "config.toml", OLD_CONFIG);
    let out = s.upgrade(&[]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(has_line(&text, DROPPED) && has_line(&text, MOVED), "the same lines as a dry run: {text}");
    assert!(text.contains("wrote") && text.contains("workflow.toml") && text.contains("config.toml"), "a wrote line per file: {text}");
    let new_config = read(&config);
    assert_eq!(table(&new_config)["subagents"]["max"].as_integer(), Some(4), "config.toml holds subagents.max: {new_config}");
    assert!(new_config.contains("# machine"), "its own comment stays: {new_config}");
    let new_workflow = read(&workflow);
    assert!(!new_workflow.contains("subagents") && !new_workflow.contains("on_limit"), "workflow.toml holds neither key: {new_workflow}");
    assert!(new_workflow.contains("session_usd = 5.0"), "the rest of the file stays: {new_workflow}");
    assert_eq!(read(&backup(&workflow)), OLD_WORKFLOW, "workflow.toml.bak holds the old text");
    assert_eq!(read(&backup(&config)), OLD_CONFIG, "config.toml.bak holds the old text");
}

#[test]
fn clean_project_is_nothing_to_upgrade() {
    let s = Sandbox::new();
    let workflow = write(&s.project_dir(), "workflow.toml", CLEAN_WORKFLOW);
    let config = write(&s.project_dir(), "config.toml", OLD_CONFIG);
    let out = s.upgrade(&[]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert!(has_line(&stdout(&out), NOTHING), "{}", stdout(&out));
    assert_eq!(read(&workflow), CLEAN_WORKFLOW);
    assert_eq!(read(&config), OLD_CONFIG);
    assert!(!backup(&workflow).exists() && !backup(&config).exists(), "an untouched file gets no backup");
}

#[test]
fn second_run_is_nothing_to_upgrade() {
    let s = Sandbox::new();
    write(&s.project_dir(), "workflow.toml", OLD_WORKFLOW);
    write(&s.project_dir(), "config.toml", OLD_CONFIG);
    let first = s.upgrade(&[]);
    assert_eq!(first.status.code(), Some(0), "stderr: {}", stderr(&first));
    assert!(has_line(&stdout(&first), MOVED), "the first run moved a key: {}", stdout(&first));
    let second = s.upgrade(&[]);
    assert_eq!(second.status.code(), Some(0), "stderr: {}", stderr(&second));
    let text = stdout(&second);
    assert!(has_line(&text, NOTHING), "{text}");
    assert!(!text.contains("moved") && !text.contains("dropped"), "the second run touches nothing: {text}");
}

#[test]
fn broken_toml_fails_with_position() {
    let s = Sandbox::new();
    let broken = "version = 2\nbudget = = 1\n";
    let workflow = write(&s.project_dir(), "workflow.toml", broken);
    let config = write(&s.project_dir(), "config.toml", OLD_CONFIG);
    let dry: &[&str] = &["--dry-run"];
    let plain: &[&str] = &[];
    for args in [dry, plain] {
        let out = s.upgrade(args);
        assert_eq!(out.status.code(), Some(1), "{args:?}: stdout: {}", stdout(&out));
        let err = stderr(&out);
        assert!(err.contains("workflow.toml") && err.contains(":2:"), "{args:?}: the file and the line are named: {err}");
    }
    assert_eq!(read(&workflow), broken, "nothing is written");
    assert_eq!(read(&config), OLD_CONFIG, "nothing is written");
    assert!(!backup(&workflow).exists() && !backup(&config).exists(), "no backup is made");
}

#[test]
fn global_flag_uses_the_home_files() {
    let s = Sandbox::new();
    let workflow = write(s.home_dir(), "workflow.toml", OLD_WORKFLOW);
    let config = write(s.home_dir(), "config.toml", OLD_CONFIG);
    let project_workflow = write(&s.project_dir(), "workflow.toml", OLD_WORKFLOW);
    let project_config = write(&s.project_dir(), "config.toml", OLD_CONFIG);
    let out = s.upgrade(&["--global"]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    assert!(has_line(&stdout(&out), MOVED), "{}", stdout(&out));
    assert_eq!(table(&read(&config))["subagents"]["max"].as_integer(), Some(4), "the home config holds subagents.max");
    assert!(!read(&workflow).contains("subagents"), "the home workflow file lost it");
    assert_eq!(read(&backup(&workflow)), OLD_WORKFLOW, "the home files are backed up");
    assert_eq!(read(&project_workflow), OLD_WORKFLOW, "the project's workflow file is untouched");
    assert_eq!(read(&project_config), OLD_CONFIG, "the project's config file is untouched");
    assert!(!backup(&project_workflow).exists(), "the project gets no backup");
}

#[test]
fn kept_value_is_reported() {
    let s = Sandbox::new();
    let workflow = write(&s.project_dir(), "workflow.toml", OLD_WORKFLOW);
    let config = write(&s.project_dir(), "config.toml", "[subagents]\nmax = 2\n");
    let out = s.upgrade(&[]);
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(&out));
    let text = stdout(&out);
    assert!(has_line(&text, KEPT), "a kept line: {text}");
    assert!(!has_line(&text, MOVED), "nothing was moved: {text}");
    assert_eq!(table(&read(&config))["subagents"]["max"].as_integer(), Some(2), "the value config.toml already had stays");
    assert!(!read(&workflow).contains("subagents"), "the old key is gone from workflow.toml");
}
