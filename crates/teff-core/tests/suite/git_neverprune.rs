//! Neverprune marks in local git config, the `/neverprune-*` commands, and the admin git runner.

use crate::commands_common;

use std::path::Path;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use commands_common::*;
use teff_core::commands::Registry;
use teff_core::engine::Commands;
use teff_core::git::neverprune::{self, Mark, parse_hours};
use teff_core::git::runner::{allowed, allowed_admin};
use teff_core::git::{Git, GitError};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};

const HOURS_USAGE: &str = "usage: /neverprune-true-<hours>h, hours 1-8760";

fn raw(root: &Path, args: &[&str]) -> Output {
    Command::new("git").arg("-C").arg(root).args(args).output().unwrap()
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = raw(root, args);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().into()
}

fn stored(root: &Path, branch: &str) -> Option<String> {
    let out = raw(root, &["config", "--local", "--get", &format!("branch.{branch}.teffNeverprune")]);
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

/// A temp repo on `main` with one commit and a branch `feat`; `None` when git cannot run here.
fn repo() -> Option<Env> {
    let env = Env::new();
    let output = match Command::new("git").arg("-C").arg(&env.root).args(["init", "-b", "main"]).output() {
        Ok(o) => o,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skip: git absent");
            return None;
        }
        Err(e) => panic!("git init: {e}"),
    };
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        if ["(NULL)", "1326", "denied", "Permission denied"].iter().any(|s| error.contains(s)) {
            eprintln!("default taken: git tests not run in sandbox: {error}");
            return None;
        }
        panic!("git init: {error}");
    }
    git(&env.root, &["config", "user.name", "Test"]);
    git(&env.root, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(env.root.join("initial.rs"), "initial\n").unwrap();
    git(&env.root, &["add", "initial.rs"]);
    git(&env.root, &["commit", "-m", "chore: initial"]);
    git(&env.root, &["branch", "feat"]);
    Some(env)
}

fn open(env: &Env) -> Git {
    Git::open(&env.root, &env.project()).expect("a git project")
}

fn refused(result: Result<impl std::fmt::Debug, GitError>) -> String {
    match result {
        Err(GitError::Refused(message)) => message,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn parse_hours_accepts_1_to_8760_and_rejects_the_rest() {
    assert_eq!(parse_hours("24h"), Ok(24));
    assert_eq!(parse_hours("1h"), Ok(1));
    assert_eq!(parse_hours("8760h"), Ok(8760));
    for bad in ["0h", "8761h", "24", "24d", "1.5h", "-3h", "h", "", "+4h", "024h", "24H", "99999999999h"] {
        assert_eq!(parse_hours(bad), Err(HOURS_USAGE.to_string()), "{bad:?}");
    }
}

#[tokio::test]
async fn mark_round_trips_forever_and_timed_in_local_git_config() {
    let Some(env) = repo() else { return };
    let git_ = open(&env);
    neverprune::set(&git_, "feat", Mark::Forever, "main").await.unwrap();
    assert_eq!(stored(&env.root, "feat").as_deref(), Some("true"));
    assert_eq!(neverprune::get(&git_, "feat", 5).await.unwrap(), Some(Mark::Forever));

    neverprune::set(&git_, "feat", Mark::Until(1_900_000_000), "main").await.unwrap();
    assert_eq!(stored(&env.root, "feat").as_deref(), Some("1900000000"));
    assert_eq!(neverprune::get(&git_, "feat", 5).await.unwrap(), Some(Mark::Until(1_900_000_000)));
    let all = neverprune::marks(&git_, 5).await.unwrap();
    assert_eq!(all.len(), 1);
    assert_eq!(all["feat"].expires(), Some(1_900_000_000));
    assert_eq!(neverprune::get(&git_, "main", 5).await.unwrap(), None);

    assert_eq!(Mark::parse("true"), Some(Mark::Forever));
    assert_eq!(Mark::parse("1900000000"), Some(Mark::Until(1_900_000_000)));
    for bad in ["", "false", "-5", "1.5", "12x"] {
        assert_eq!(Mark::parse(bad), None, "{bad:?}");
    }
    assert_eq!(Mark::Forever.render(), "true");
    assert_eq!(Mark::Until(42).render(), "42");
}

#[tokio::test]
async fn set_replaces_an_earlier_mark_and_clear_is_idempotent() {
    let Some(env) = repo() else { return };
    let git_ = open(&env);
    neverprune::set(&git_, "feat", Mark::Until(1_900_000_000), "main").await.unwrap();
    neverprune::set(&git_, "feat", Mark::Forever, "main").await.unwrap();
    assert_eq!(stored(&env.root, "feat").as_deref(), Some("true"));
    assert_eq!(git(&env.root, &["config", "--local", "--get-all", "branch.feat.teffNeverprune"]), "true");

    assert!(neverprune::clear(&git_, "feat").await.unwrap());
    assert_eq!(stored(&env.root, "feat"), None);
    assert!(!neverprune::clear(&git_, "feat").await.unwrap());
    assert!(!neverprune::clear(&git_, "never-marked").await.unwrap());
    assert!(neverprune::marks(&git_, 0).await.unwrap().is_empty());
}

#[tokio::test]
async fn expired_mark_is_hidden_and_sweep_unsets_it() {
    let Some(env) = repo() else { return };
    git(&env.root, &["branch", "keep"]);
    let git_ = open(&env);
    neverprune::set(&git_, "feat", Mark::Until(100), "main").await.unwrap();
    neverprune::set(&git_, "keep", Mark::Forever, "main").await.unwrap();

    assert_eq!(neverprune::get(&git_, "feat", 50).await.unwrap(), Some(Mark::Until(100)));
    assert_eq!(neverprune::get(&git_, "feat", 100).await.unwrap(), None);
    assert_eq!(neverprune::get(&git_, "feat", 200).await.unwrap(), None);
    let live: Vec<String> = neverprune::marks(&git_, 200).await.unwrap().into_keys().collect();
    assert_eq!(live, ["keep"]);
    assert_eq!(stored(&env.root, "feat").as_deref(), Some("100"), "reads do not delete");

    assert_eq!(neverprune::sweep(&git_, 200).await.unwrap(), ["feat"]);
    assert_eq!(stored(&env.root, "feat"), None);
    assert_eq!(stored(&env.root, "keep").as_deref(), Some("true"));
    assert!(neverprune::sweep(&git_, 200).await.unwrap().is_empty());
}

#[tokio::test]
async fn default_branch_detached_head_and_missing_branch_are_refused() {
    let Some(env) = repo() else { return };
    let git_ = open(&env);
    assert_eq!(
        refused(neverprune::set(&git_, "main", Mark::Forever, "main").await),
        "neverprune is refused on the default branch main; next: pick a branch other than main"
    );
    assert_eq!(refused(neverprune::set(&git_, "nope", Mark::Forever, "main").await), "no local branch nope");
    refused(neverprune::set(&git_, "origin/feat", Mark::Forever, "main").await);
    refused(neverprune::set(&git_, "-x", Mark::Forever, "main").await);
    refused(neverprune::clear(&git_, "bad name").await);
    let anything = raw(&env.root, &["config", "--local", "--get-regexp", "teffneverprune"]);
    assert!(String::from_utf8_lossy(&anything.stdout).trim().is_empty(), "nothing was written");

    git(&env.root, &["checkout", "--detach"]);
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;
    for name in ["neverprune-true", "neverprune-false", "neverprune-true-24h"] {
        let err = errors(&command(&mut front, name, "").await);
        assert_eq!(err, ["detached HEAD; name a branch"], "/{name}");
    }
    let missing = errors(&command(&mut front, "neverprune-true", "origin/feat").await);
    assert_eq!(missing, ["no local branch origin/feat"]);
    let on_base = errors(&command(&mut front, "neverprune-false", "main").await);
    assert_eq!(on_base, ["neverprune is refused on the default branch main; next: pick a branch other than main"]);
    finish(front, handle).await;
    let anything = raw(&env.root, &["config", "--local", "--get-regexp", "teffneverprune"]);
    assert!(String::from_utf8_lossy(&anything.stdout).trim().is_empty(), "nothing was written");
}

#[tokio::test]
async fn slash_commands_set_and_clear() {
    let Some(env) = repo() else { return };
    git(&env.root, &["switch", "feat"]);
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;

    let forever = findings(&command(&mut front, "neverprune-true", "").await);
    assert_eq!(forever, ["neverprune  feat  kept until cleared"]);
    assert_eq!(stored(&env.root, "feat").as_deref(), Some("true"));

    let timed = findings(&command(&mut front, "neverprune-true-24h", "").await);
    assert_eq!(timed.len(), 1);
    assert!(timed[0].starts_with("neverprune  feat  kept until "), "{timed:?}");
    assert!(timed[0].ends_with(" UTC (24h)"), "{timed:?}");
    let expiry: i64 = stored(&env.root, "feat").unwrap().parse().expect("decimal seconds");
    assert!((expiry - (now() + 86_400)).abs() <= 5, "expiry {expiry}");

    let spaced = findings(&command(&mut front, "neverprune-true", "2h feat").await);
    assert!(spaced[0].ends_with(" UTC (2h)"), "{spaced:?}");
    let expiry: i64 = stored(&env.root, "feat").unwrap().parse().unwrap();
    assert!((expiry - (now() + 7_200)).abs() <= 5);

    git(&env.root, &["switch", "main"]);
    let named = findings(&command(&mut front, "neverprune-true-3h", "feat").await);
    assert!(named[0].starts_with("neverprune  feat  kept until "), "{named:?}");
    assert!(named[0].ends_with(" UTC (3h)"), "{named:?}");
    let expiry: i64 = stored(&env.root, "feat").unwrap().parse().unwrap();
    assert!((expiry - (now() + 10_800)).abs() <= 5);
    assert_eq!(
        errors(&command(&mut front, "neverprune-true", "").await),
        ["neverprune is refused on the default branch main; next: pick a branch other than main"]
    );

    assert_eq!(findings(&command(&mut front, "neverprune-false", "feat").await), ["neverprune  feat  cleared"]);
    assert_eq!(stored(&env.root, "feat"), None);
    assert_eq!(findings(&command(&mut front, "neverprune-false", "feat").await), ["neverprune  feat  no mark"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn dash_suffix_form_only_applies_to_dash_args_commands() {
    let Some(env) = repo() else { return };
    git(&env.root, &["switch", "feat"]);
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;

    for name in ["neverprune-true-0h", "neverprune-true-8761h", "neverprune-true-24"] {
        assert_eq!(errors(&command(&mut front, name, "").await), [HOURS_USAGE], "/{name}");
    }
    assert_eq!(stored(&env.root, "feat"), None, "nothing was written");

    let model = errors(&command(&mut front, "model-x", "").await);
    assert_eq!(model.len(), 1);
    assert!(model[0].starts_with("unknown command /model-x"), "{model:?}");
    let other = errors(&command(&mut front, "neverprune-false-1h", "").await);
    assert!(other[0].starts_with("unknown command /neverprune-false-1h"), "{other:?}");
    let ambiguous = errors(&command(&mut front, "neverprune", "").await);
    assert_eq!(ambiguous, ["/neverprune fits several commands: /neverprune-false, /neverprune-true"]);
    finish(front, handle).await;

    let registry = Registry::new();
    registry.register(std::sync::Arc::new(neverprune::NeverpruneTrue::new(None)));
    registry.register(std::sync::Arc::new(neverprune::NeverpruneFalse::new(None)));
    assert_eq!(registry.canonical("neverprune-true-24h").as_deref(), Some("neverprune-true"));
    assert_eq!(registry.canonical("neverprune-true").as_deref(), Some("neverprune-true"));
    assert_eq!(registry.canonical("neverprune-false-24h"), None);
    assert_eq!(registry.canonical("neverprune-true-"), None);
    let specs = registry.specs();
    assert!(specs.iter().find(|s| s.name == "neverprune-true").unwrap().dash_args);
    assert!(!specs.iter().find(|s| s.name == "neverprune-false").unwrap().dash_args);
}

#[tokio::test]
async fn admin_runner_accepts_only_the_listed_shapes() {
    let format = "--format=%(refname:short)%09%(objectname:short)%09%(committerdate:unix)%09%(subject)";
    let accepted: Vec<Vec<&str>> = vec![
        vec!["config", "--local", "--get-regexp", r"^branch\..*\.teffneverprune$"],
        vec!["config", "--local", "--get-regexp", r"^branch\..*\.teffowner$"],
        vec!["config", "--local", "branch.feat/x.teffNeverprune", "true"],
        vec!["config", "--local", "branch.feat.teffNeverprune", "1900000000"],
        vec!["config", "--local", "branch.feat.teffOwner", "ses_1:a-b"],
        vec!["config", "--local", "--unset", "branch.feat.teffNeverprune"],
        vec!["config", "--local", "--unset", "branch.feat.teffOwner"],
        vec!["for-each-ref", format, "refs/heads/"],
        vec!["worktree", "list", "--porcelain"],
        vec!["rev-list", "--left-right", "--count", "main...feat"],
        vec!["branch", "--merged", "main", "--format=%(refname:short)"],
        vec!["rev-parse", "--verify", "--quiet", "refs/heads/feat"],
        vec!["branch", "-d", "feat"],
    ];
    for args in &accepted {
        assert!(allowed_admin(args), "{args:?}");
    }
    let long_owner = "x".repeat(81);
    let refused: Vec<Vec<&str>> = vec![
        vec!["branch", "-D", "x"],
        vec!["branch", "--delete", "x"],
        vec!["branch", "-d", "-x"],
        vec!["branch", "-d", "a b"],
        vec!["branch", "-d"],
        vec!["push"],
        vec!["push", "origin", "--delete", "x"],
        vec!["push", "-u", "origin", "x"],
        vec!["config", "--global", "--get-regexp", r"^branch\..*\.teffneverprune$"],
        vec!["config", "--global", "user.name", "x"],
        vec!["config", "--local", "core.x", "y"],
        vec!["config", "--local", "branch.feat.teffNeverprune", "yes"],
        vec!["config", "--local", "branch.feat.teffNeverprune", ""],
        vec!["config", "--local", "branch.feat.teffOwner", "has space"],
        vec!["config", "--local", "branch.feat.teffOwner", &long_owner],
        vec!["config", "--local", "branch.feat.other", "true"],
        vec!["config", "--local", "--unset", "core.editor"],
        vec!["config", "--local", "--get-regexp", "^core"],
        vec!["config", "--local", "branch.-x.teffNeverprune", "true"],
        vec!["reset", "--hard"],
        vec!["rev-list", "--left-right", "--count", "main..feat"],
        vec!["rev-list", "--left-right", "--count", "-x...feat"],
        vec!["rev-list", "--left-right", "--count", "main...fe at"],
        vec!["branch", "--merged", "-x", "--format=%(refname:short)"],
        vec!["rev-parse", "--verify", "--quiet", "refs/remotes/origin/x"],
        vec!["rev-parse", "--verify", "--quiet", "refs/heads/-x"],
        vec!["for-each-ref", "refs/heads/"],
        vec!["worktree", "remove", "x"],
        vec![],
    ];
    for args in &refused {
        assert!(!allowed_admin(args), "{args:?}");
    }

    let Some(env) = repo() else { return };
    let git_ = open(&env);
    for args in [&["branch", "-D", "feat"][..], &["branch", "--delete", "feat"], &["push"]] {
        refused_run(git_.run_admin(args).await);
    }
    assert_eq!(git(&env.root, &["rev-parse", "--verify", "--quiet", "refs/heads/feat"]).len(), 40);

    git_.run_admin(&["config", "--local", "branch.feat.teffOwner", "ses_1"]).await.unwrap();
    let owners = git_.run_admin(&["config", "--local", "--get-regexp", r"^branch\..*\.teffowner$"]).await.unwrap();
    assert!(owners.contains("ses_1"), "{owners:?}");
    git_.run_admin(&["branch", "-d", "feat"]).await.unwrap();
    assert!(!raw(&env.root, &["rev-parse", "--verify", "--quiet", "refs/heads/feat"]).status.success());
}

fn refused_run(result: Result<String, GitError>) {
    refused(result);
}

#[tokio::test]
async fn run_still_refuses_branch_delete_flags() {
    for args in [
        &["branch", "-d", "feat"][..],
        &["branch", "-D", "feat"],
        &["branch", "--delete", "feat"],
        &["config", "--local", "branch.feat.teffNeverprune", "true"],
        &["config", "--local", "--get-regexp", r"^branch\..*\.teffneverprune$"],
    ] {
        assert!(!allowed(args), "{args:?}");
    }
    let Some(env) = repo() else { return };
    let git_ = open(&env);
    for args in [&["branch", "-d", "feat"][..], &["branch", "-D", "feat"], &["branch", "--delete", "feat"]] {
        refused(git_.run(args).await);
    }
    assert_eq!(git(&env.root, &["rev-parse", "--verify", "--quiet", "refs/heads/feat"]).len(), 40);
}
