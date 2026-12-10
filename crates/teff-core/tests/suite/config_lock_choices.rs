//! Ordered choice locks (25/04): local.judge, workflow.deviation.on_unapproved and workflow.git.sign_commits.

use crate::config_common;

use std::fs;
use std::path::{Path, PathBuf};

use config_common::Env;
use teff_core::config::schema::Registry;
use teff_core::config::ConfigError;

/// One lockable key: where the locked value and a project value are written.
struct Case {
    entry: &'static str,
    locked: &'static str,
    /// Writes the locked value in the global file and returns the global `workflow.toml` that declares the lock.
    global: fn(&Env, &str) -> PathBuf,
    /// Writes a project value and returns the file written.
    project: fn(&Env, &str) -> PathBuf,
}

fn declare(entry: &str) -> String {
    format!("version = 2\n\n[policy]\nlock = [\"{entry}\"]\n")
}

fn judge() -> Case {
    Case {
        entry: "local.judge",
        locked: "auto",
        global: |env, v| {
            env.write_home("config.toml", &format!("[local]\njudge = \"{v}\"\n"));
            env.global_toml(&declare("local.judge"))
        },
        project: |env, v| env.write_project(".teff/config.toml", &format!("[local]\njudge = \"{v}\"\n")),
    }
}

fn on_unapproved() -> Case {
    Case {
        entry: "deviation.on_unapproved",
        locked: "stop",
        global: |env, v| env.global_toml(&format!("{}\n[deviation]\non_unapproved = \"{v}\"\n", declare("deviation.on_unapproved"))),
        project: |env, v| env.project_toml(&format!("[deviation]\non_unapproved = \"{v}\"\n")),
    }
}

fn sign_commits() -> Case {
    Case {
        entry: "git.sign_commits",
        locked: "true",
        global: |env, v| env.global_toml(&format!("{}\n[git]\nsign_commits = {v}\n", declare("git.sign_commits"))),
        project: |env, v| env.project_toml(&format!("[git]\nsign_commits = {v}\n")),
    }
}

fn canon(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

/// The error text and the file it points at, each file canonicalized.
fn refused(env: &Env, case: &Case, value: &str) -> (PathBuf, String) {
    let global = (case.global)(env, case.locked);
    let project = (case.project)(env, value);
    let error = env.layers(&[], &Registry::builtin()).expect_err(&format!("{} = {value} must be refused", case.entry));
    let ConfigError::At { file, msg, .. } = error else { panic!("expected an error with a position, got {error:?}") };
    assert_eq!(canon(&file), canon(&project), "{msg}");
    assert!(msg.contains("locked in"), "{msg}");
    assert!(msg.contains(&canon(&global).display().to_string()) || msg.contains(&global.display().to_string()), "{msg}");
    (project, msg)
}

fn loads(case: &Case, value: &str) {
    let env = Env::new();
    (case.global)(&env, case.locked);
    (case.project)(&env, value);
    let layered = env.layers(&[], &Registry::builtin()).unwrap_or_else(|e| panic!("{} = {value} must load: {e}", case.entry));
    // `laya` loads with its deprecation warning and no other.
    assert!(layered.warnings.iter().all(|w| w.contains("deprecated")), "{:?}", layered.warnings);
}

#[test]
fn a_judge_lock_refuses_a_looser_mode_and_accepts_the_same_or_stricter() {
    let case = judge();
    for value in ["auto", "off"] {
        loads(&case, value);
    }
    let env = Env::new();
    let (_, msg) = refused(&env, &case, "remote");
    assert!(msg.contains("local.judge") && msg.contains("is looser than"), "{msg}");
}

#[test]
fn laya_is_the_same_rank_as_auto_in_both_directions() {
    let case = judge();
    loads(&case, "laya");
    // A lock of laya refuses remote and accepts auto.
    let env = Env::new();
    env.write_home("config.toml", "[local]\njudge = \"laya\"\n");
    env.global_toml(&declare("local.judge"));
    env.write_project(".teff/config.toml", "[local]\njudge = \"auto\"\n");
    env.layers(&[], &Registry::builtin()).unwrap();
    env.write_project(".teff/config.toml", "[local]\njudge = \"remote\"\n");
    assert!(env.layers(&[], &Registry::builtin()).is_err());
}

#[test]
fn a_judge_lock_of_off_refuses_every_other_mode() {
    for value in ["remote", "auto", "laya"] {
        let env = Env::new();
        env.write_home("config.toml", "[local]\njudge = \"off\"\n");
        env.global_toml(&declare("local.judge"));
        let project = env.write_project(".teff/config.toml", &format!("[local]\njudge = \"{value}\"\n"));
        let ConfigError::At { file, msg, .. } = env.layers(&[], &Registry::builtin()).unwrap_err() else { panic!("no position") };
        assert_eq!(canon(&file), canon(&project), "{msg}");
        assert!(msg.contains("locked in"), "{msg}");
    }
}

#[test]
fn an_unapproved_action_lock_refuses_a_looser_action_and_accepts_the_same_or_stricter() {
    let case = on_unapproved();
    for value in ["stop", "kill"] {
        loads(&case, value);
    }
    let env = Env::new();
    let (_, msg) = refused(&env, &case, "refuse");
    assert!(msg.contains("workflow.deviation.on_unapproved") && msg.contains("is looser than"), "{msg}");
}

#[test]
fn a_signing_lock_refuses_unsigned_commits_and_accepts_signing() {
    let case = sign_commits();
    loads(&case, "true");
    let env = Env::new();
    let (_, msg) = refused(&env, &case, "false");
    assert!(msg.contains("workflow.git.sign_commits") && msg.contains("is looser than"), "{msg}");
}

#[test]
fn a_value_outside_the_order_is_refused() {
    // The choice check names an unlisted value before the lock check can compare it.
    for case in [judge(), on_unapproved()] {
        let env = Env::new();
        (case.global)(&env, case.locked);
        (case.project)(&env, "sideways");
        let error = env.layers(&[], &Registry::builtin()).expect_err("an unknown value is refused");
        assert!(error.to_string().contains("sideways"), "{error}");
    }
}

#[test]
fn a_session_value_looser_than_the_lock_is_refused_too() {
    let env = Env::new();
    let case = on_unapproved();
    (case.global)(&env, case.locked);
    let error = env.layers(&[("workflow.deviation.on_unapproved", "refuse")], &Registry::builtin()).unwrap_err();
    let ConfigError::At { msg, .. } = error else { panic!("no position") };
    assert!(msg.contains("locked in"), "{msg}");
    assert!(env.layers(&[("workflow.deviation.on_unapproved", "kill")], &Registry::builtin()).is_ok());
}
