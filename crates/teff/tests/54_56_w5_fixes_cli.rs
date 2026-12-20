//! 54-56: doctor reads the judge counts, and the help names no removed command.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::{Sandbox, run_teff, scrub_keys, stderr, stdout};
use teff_store::{Db, TeffHome};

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

#[test]
fn doctor_reads_the_judge_counts() {
    let w = World::new();
    seed_judge(&Db::open(&w.database).expect("create the store"));
    let out = w.teff(&["doctor"]);
    let text = stdout(&out);
    assert!(out.status.success(), "doctor failed:\n{text}\n{}", stderr(&out));
    let judge: Vec<&str> = text.lines().filter(|l| l.split_whitespace().nth(1) == Some("judge")).collect();
    assert!(judge.iter().any(|l| l.contains("unknown rate remote 25% (4 questions, 7 days)")), "the judge counts are read from judge_answers:\n{text}");
    assert!(!judge.iter().any(|l| l.contains("could not read judge counts")), "{text}");
}

#[test]
fn the_agents_help_line_names_no_migration() {
    let home = tempfile::tempdir().expect("home");
    let out = run_teff(&["--help"], home.path(), &[]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    let line = text.lines().find(|l| l.split_whitespace().next() == Some("agents")).unwrap_or_else(|| panic!("no agents line:\n{text}"));
    assert!(!line.contains("migrate"), "{line}");
}
