//! `teff stats` and `teff resume` from the shell, against a project database seeded by hand.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use teff_store::{Db, Library, TeffHome, project};

struct Fixture {
    tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("shop");
        std::fs::create_dir_all(&root).unwrap();
        Fixture { tmp, root }
    }

    fn home(&self) -> PathBuf {
        self.tmp.path().join("home")
    }

    /// Registers the project and gives it a database with one session.
    fn seed(&self) {
        let home = TeffHome::at(self.home());
        home.ensure().unwrap();
        let library = Library::open(&home).unwrap();
        let project = project::discover(&self.root).unwrap();
        let folder = library.touch(&project).unwrap();
        let db = Db::open(&folder.join("teff.db")).unwrap();
        db.write(|tx| {
            tx.execute(
                "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at)
                 VALUES ('s1', 'orchestrator', 'manual', 'efficient', 1000, 1000)",
                [],
            )?;
            tx.execute(
                "INSERT INTO messages (id, session_id, turn, seq, role, content, created_at)
                 VALUES ('m1', 's1', 1, 0, 'user', 'add refresh tokens', 1000)",
                [],
            )?;
            tx.execute(
                "INSERT INTO usage_log (id, session_id, turn, provider, model_requested, input, output,
                   cache_read, cache_write, reasoning, cost_usd, created_at)
                 VALUES ('u1', 's1', 1, 'p', 'm', 100, 20, 300, 50, 5, 0.25, 1000)",
                [],
            )?;
            Ok(())
        })
        .unwrap();
        db.flush().unwrap();
    }

    fn run(&self, dir: &Path, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
        common::scrub_keys(&mut cmd);
        cmd.args(args)
            .current_dir(dir)
            .env("TEFF_HOME", self.home())
            .env("HOME", self.home().join("user"))
            .env("USERPROFILE", self.home().join("user"))
            .output()
            .expect("run teff")
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn stats_prints_the_totals_of_the_current_project() {
    let f = Fixture::new();
    f.seed();
    let out = f.run(&f.root, &["stats"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("── project shop · all time ─"), "{}", lines[0]);
    assert_eq!(lines[0].chars().count(), 60);
    assert_eq!(lines[1], "spend");
    assert_eq!(lines[2], "total  $0.25");
    assert_eq!(lines[3], "sessions  1");
    assert!(lines.contains(&"in  100"), "{text}");
    // 300 / (100 + 300 + 50)
    assert!(lines.contains(&"hit rate  67%"), "{text}");
}

#[test]
fn stats_takes_a_project_by_name_from_anywhere() {
    let f = Fixture::new();
    f.seed();
    let elsewhere = f.tmp.path().join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let out = f.run(&elsewhere, &["stats", "--project", "shop"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out).lines().nth(3), Some("sessions  1"), "{}", stdout(&out));

    let missing = f.run(&elsewhere, &["stats", "--project", "nosuch"]);
    assert!(!missing.status.success());
    assert!(stderr(&missing).contains("no project named nosuch"), "{}", stderr(&missing));
}

#[test]
fn stats_of_a_project_without_sessions_is_an_error() {
    let f = Fixture::new();
    TeffHome::at(f.home()).ensure().unwrap();
    let out = f.run(&f.root, &["stats"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("has no recorded sessions"), "{}", stderr(&out));
}

#[test]
fn resume_with_an_unknown_id_lists_the_recent_sessions() {
    let f = Fixture::new();
    f.seed();
    let out = f.run(&f.root, &["resume", "nosuchid"]);
    assert!(!out.status.success());
    let err = stderr(&out);
    assert!(err.contains("no session `nosuchid`; the most recent sessions:"), "{err}");
    assert!(err.contains("s1") && err.contains("add refresh tokens"), "{err}");
}

#[test]
fn resume_in_a_project_without_sessions_says_so() {
    let f = Fixture::new();
    let out = f.run(&f.root, &["resume"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("no earlier session in this project"), "{}", stderr(&out));
}
