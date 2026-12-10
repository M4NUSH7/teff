//! Wave git flow (22/03): integration branch, ship merge, squash, pull request, wave tag, signing.

use crate::commands_common;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use commands_common::Env;
use futures_util::future::BoxFuture;
use teff_core::config::Git as GitCfg;
use teff_core::config::schema::Registry;
use teff_core::git::Git;
use teff_core::git::GitError;
use teff_core::git::waves::{DirtyAnswer, ShipMode, ShipOutcome, WaveGit, WaveGuard, WaveRefs};
use teff_core::repo::{PrRef, PrRequest, PrState, RepoClient, RepoError};
use teff_core::workflow::waves::Wave;

const LIMIT: Duration = Duration::from_secs(60);

fn raw(root: &Path, args: &[&str]) -> Output {
    Command::new("git").arg("-C").arg(root).args(args).output().unwrap()
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = raw(root, args);
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().into()
}

/// A repository on `main` with one commit; `None` when git cannot run here.
fn repo() -> Option<(Env, Git)> {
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
    for (key, value) in [
        ("user.name", "Test"),
        ("user.email", "test@example.invalid"),
        ("core.autocrlf", "false"),
        ("commit.gpgsign", "false"),
        ("tag.gpgsign", "false"),
    ] {
        git(&env.root, &["config", key, value]);
    }
    std::fs::write(env.root.join("initial.rs"), "initial\n").unwrap();
    git(&env.root, &["add", "initial.rs"]);
    git(&env.root, &["commit", "-m", "chore: initial"]);
    let handle = Git::open(&env.root, &env.project()).expect("a git project");
    Some((env, handle))
}

fn wave(id: &str) -> Wave {
    Wave { id: id.into(), ..Default::default() }
}

/// Adds a file on the current branch.
fn work(root: &Path, file: &str) {
    std::fs::write(root.join(file), format!("{file}\n")).unwrap();
    git(root, &["add", file]);
    git(root, &["commit", "-m", &format!("feat: add {file}")]);
}

async fn bounded<T>(f: impl Future<Output = T>) -> T {
    tokio::time::timeout(LIMIT, f).await.expect("timed out")
}

fn parents(root: &Path) -> usize {
    git(root, &["rev-list", "--parents", "-n", "1", "HEAD"]).split_whitespace().count() - 1
}

#[derive(Default)]
struct FakeRepo {
    requests: Mutex<Vec<PrRequest>>,
}

impl RepoClient for FakeRepo {
    fn provider(&self) -> &str {
        "fake"
    }

    fn open_pr<'a>(&'a self, req: &'a PrRequest) -> BoxFuture<'a, Result<PrRef, RepoError>> {
        self.requests.lock().unwrap().push(req.clone());
        Box::pin(async { Ok(PrRef { number: 7, url: "https://example.invalid/pull/7".into() }) })
    }

    fn pr_status<'a>(&'a self, _: &'a PrRef) -> BoxFuture<'a, Result<PrState, RepoError>> {
        Box::pin(async { Ok(PrState::Open) })
    }
}

#[tokio::test]
async fn two_waves_merge_with_two_parents_the_wave_subject_and_tags() {
    let Some((env, handle)) = repo() else { return };
    let cfg = GitCfg::default();
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let mut shas = Vec::new();
    for (id, file) in [("W1", "one.rs"), ("W2", "two.rs")] {
        let refs = bounded(waves.start_wave(&wave(id))).await.unwrap();
        assert_eq!(refs, WaveRefs { integ: format!("integ/p1-{id}"), base: "main".into(), tag: format!("wave-p1-{id}") });
        assert_eq!(git(&env.root, &["branch", "--show-current"]), refs.integ);
        work(&env.root, file);
        let out = bounded(waves.ship(&refs, ShipMode::MergeNoFf)).await.unwrap();
        let ShipOutcome::Merged { sha, tag } = out else { panic!("{out:?}") };
        assert_eq!(tag, refs.tag);
        assert_eq!(git(&env.root, &["rev-parse", "HEAD"]), sha);
        assert_eq!(git(&env.root, &["rev-parse", &format!("{tag}^{{commit}}")]), sha);
        assert_eq!(git(&env.root, &["branch", "--show-current"]), "main");
        assert_eq!(parents(&env.root), 2, "{id}: a no-ff merge commit has two parents");
        assert_eq!(git(&env.root, &["log", "-1", "--format=%s"]), format!("chore(wave): merge {id} p1"));
        assert!(env.root.join(file).exists());
        shas.push(sha);
    }
    assert_ne!(shas[0], shas[1]);
    assert_eq!(git(&env.root, &["rev-list", "--merges", "--count", "main"]), "2");
    assert_eq!(git(&env.root, &["tag", "--list"]).lines().collect::<Vec<_>>(), ["wave-p1-W1", "wave-p1-W2"]);
}

#[tokio::test]
async fn empty_tag_template_sets_no_tag_and_templates_follow_the_config() {
    let Some((env, handle)) = repo() else { return };
    let cfg = GitCfg { wave_tag: String::new(), integ_branch: "release/${plan.id}/${wave.id}".into(), ..GitCfg::default() };
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let refs = bounded(waves.start_wave(&wave("W3"))).await.unwrap();
    assert_eq!((refs.integ.as_str(), refs.tag.as_str()), ("release/p1/W3", ""));
    work(&env.root, "three.rs");
    let out = bounded(waves.ship(&refs, ShipMode::MergeNoFf)).await.unwrap();
    assert!(matches!(&out, ShipOutcome::Merged { tag, .. } if tag.is_empty()), "{out:?}");
    assert_eq!(git(&env.root, &["tag", "--list"]), "");
    assert_eq!(git(&env.root, &["log", "-1", "--format=%s"]), "chore(wave): merge W3 p1");
}

#[tokio::test]
async fn a_template_with_an_unknown_variable_or_a_bad_ref_is_refused() {
    let Some((env, handle)) = repo() else { return };
    for (integ, tag) in [("integ/${unit.id}", "t"), ("integ/${nope}", "t"), ("integ/${plan.id", "t"), ("integ/ ${wave.id}", "t"), ("integ/${wave.id}", "bad tag")] {
        let cfg = GitCfg { integ_branch: integ.into(), wave_tag: tag.into(), ..GitCfg::default() };
        let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
        let err = bounded(waves.start_wave(&wave("W1"))).await.unwrap_err();
        assert!(matches!(err, GitError::Refused(_)), "{integ} {tag}: {err}");
        assert_eq!(git(&env.root, &["branch", "--show-current"]), "main");
    }
}

#[tokio::test]
async fn start_wave_follows_the_dirty_tree_rule() {
    let Some((env, handle)) = repo() else { return };
    std::fs::write(env.root.join("loose.txt"), "loose\n").unwrap();
    let ask = GitCfg::default();
    let waves = WaveGit { git: &handle, cfg: &ask, plan_id: "p1", repo: None };
    let err = bounded(waves.start_wave(&wave("W1"))).await.unwrap_err();
    assert!(matches!(&err, GitError::Refused(m) if m.contains("uncommitted")), "{err}");
    assert_eq!(git(&env.root, &["branch", "--show-current"]), "main");

    let keep = GitCfg { dirty_tree: "continue".into(), ..GitCfg::default() };
    let waves = WaveGit { git: &handle, cfg: &keep, plan_id: "p1", repo: None };
    bounded(waves.start_wave(&wave("W1"))).await.unwrap();
    assert!(env.root.join("loose.txt").exists());

    git(&env.root, &["switch", "main"]);
    let stash = GitCfg { dirty_tree: "stash".into(), ..GitCfg::default() };
    let waves = WaveGit { git: &handle, cfg: &stash, plan_id: "p1", repo: None };
    bounded(waves.start_wave(&wave("W2"))).await.unwrap();
    assert!(!env.root.join("loose.txt").exists());
    assert_eq!(git(&env.root, &["branch", "--show-current"]), "integ/p1-W2");
}

#[tokio::test]
async fn squash_makes_one_parent_commit_with_the_wave_subject_and_a_tag() {
    let Some((env, handle)) = repo() else { return };
    let cfg = GitCfg::default();
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let refs = bounded(waves.start_wave(&wave("W1"))).await.unwrap();
    work(&env.root, "one.rs");
    work(&env.root, "two.rs");
    let out = bounded(waves.ship(&refs, ShipMode::Squash)).await.unwrap();
    let ShipOutcome::Merged { sha, tag } = out else { panic!("{out:?}") };
    assert_eq!(parents(&env.root), 1);
    assert_eq!(git(&env.root, &["rev-parse", "HEAD"]), sha);
    assert_eq!(git(&env.root, &["log", "-1", "--format=%s"]), "chore(wave): merge W1 p1");
    assert_eq!(git(&env.root, &["rev-parse", &format!("{tag}^{{commit}}")]), sha);
    assert!(env.root.join("one.rs").exists() && env.root.join("two.rs").exists());
    assert_eq!(git(&env.root, &["rev-list", "--count", "main"]), "2");
    assert_eq!(git(&env.root, &["status", "--porcelain"]), "");
}

#[tokio::test]
async fn off_leaves_the_integration_branch_untouched() {
    let Some((env, handle)) = repo() else { return };
    let cfg = GitCfg::default();
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let refs = bounded(waves.start_wave(&wave("W1"))).await.unwrap();
    work(&env.root, "one.rs");
    let main = git(&env.root, &["rev-parse", "main"]);
    let out = bounded(waves.ship(&refs, ShipMode::Off)).await.unwrap();
    assert!(matches!(out, ShipOutcome::Left { .. }), "{out:?}");
    assert_eq!(git(&env.root, &["rev-parse", "main"]), main);
    assert_eq!(git(&env.root, &["branch", "--show-current"]), "integ/p1-W1");
    assert_eq!(git(&env.root, &["tag", "--list"]), "");
}

#[tokio::test]
async fn a_protected_base_asks_first_and_ships_once_approved() {
    let Some((env, handle)) = repo() else { return };
    let cfg = GitCfg { protect_default: true, ..GitCfg::default() };
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let refs = bounded(waves.start_wave(&wave("W1"))).await.unwrap();
    work(&env.root, "one.rs");
    let main = git(&env.root, &["rev-parse", "main"]);
    for mode in [ShipMode::MergeNoFf, ShipMode::Squash] {
        let out = bounded(waves.ship(&refs, mode)).await.unwrap();
        assert!(matches!(&out, ShipOutcome::Left { reason } if reason.contains("protect_default")), "{out:?}");
        assert_eq!(git(&env.root, &["rev-parse", "main"]), main);
        assert_eq!(git(&env.root, &["branch", "--show-current"]), "integ/p1-W1");
    }
    let out = bounded(waves.ship_approved(&refs, ShipMode::MergeNoFf)).await.unwrap();
    assert!(matches!(out, ShipOutcome::Merged { .. }), "{out:?}");
    assert_eq!(parents(&env.root), 2);
}

#[tokio::test]
async fn pr_mode_opens_a_request_through_the_repo_client_and_keeps_the_base() {
    let Some((env, handle)) = repo() else { return };
    let cfg = GitCfg::default();
    let fake = FakeRepo::default();
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: Some(&fake) };
    let refs = bounded(waves.start_wave(&wave("W1"))).await.unwrap();
    work(&env.root, "one.rs");
    let main = git(&env.root, &["rev-parse", "main"]);
    let out = bounded(waves.ship(&refs, ShipMode::Pr)).await.unwrap();
    assert_eq!(out, ShipOutcome::PullRequest(PrRef { number: 7, url: "https://example.invalid/pull/7".into() }));
    let seen = fake.requests.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!((seen[0].head.as_str(), seen[0].base.as_str()), ("integ/p1-W1", "main"));
    assert_eq!(seen[0].title, "chore(wave): merge W1 p1");
    assert_eq!(git(&env.root, &["rev-parse", "main"]), main);
    assert_eq!(git(&env.root, &["tag", "--list"]), "");

    let bare = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let out = bounded(bare.ship(&refs, ShipMode::Pr)).await.unwrap();
    assert!(matches!(out, ShipOutcome::Left { .. }), "{out:?}");
}

#[tokio::test]
async fn required_steps_must_have_passed() {
    let Some((_env, handle)) = repo() else { return };
    let cfg = GitCfg::default();
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    assert_eq!(waves.required_failed(&["gate", "review", "ci"]), None);
    assert!(waves.required_failed(&["gate", "review"]).is_some_and(|m| m.contains("ci")));
    let relaxed = GitCfg { ship_requires: vec!["gate".into()], ..GitCfg::default() };
    let waves = WaveGit { git: &handle, cfg: &relaxed, plan_id: "p1", repo: None };
    assert_eq!(waves.required_failed(&["gate"]), None);
    assert!(waves.required_failed(&[]).is_some());
    assert_eq!(ShipMode::parse("merge-no-ff"), Some(ShipMode::MergeNoFf));
    assert_eq!(ShipMode::parse("squash"), Some(ShipMode::Squash));
    assert_eq!(ShipMode::parse("pr"), Some(ShipMode::Pr));
    assert_eq!(ShipMode::parse("off"), Some(ShipMode::Off));
    assert_eq!(ShipMode::parse("rebase"), None);
}

#[tokio::test]
async fn signing_passes_dash_s_to_merges_squashes_and_commits() {
    let Some((env, handle)) = repo() else { return };
    // A signer that cannot run makes any `-S` command fail, so a failure shows the flag was passed.
    git(&env.root, &["config", "gpg.program", "teff-no-such-signer"]);
    let main = git(&env.root, &["rev-parse", "main"]);

    let plain = GitCfg::default();
    let signed = GitCfg { sign_commits: true, ..GitCfg::default() };
    let waves = WaveGit { git: &handle, cfg: &signed, plan_id: "p1", repo: None };
    let refs = bounded(waves.start_wave(&wave("W1"))).await.unwrap();
    work(&env.root, "one.rs");

    let err = bounded(waves.ship(&refs, ShipMode::MergeNoFf)).await.unwrap_err();
    assert!(matches!(err, GitError::Failed(_)), "{err}");
    assert_eq!(git(&env.root, &["rev-parse", "main"]), main);
    git(&env.root, &["reset", "--hard", "HEAD"]);
    let _ = raw(&env.root, &["merge", "--abort"]);
    git(&env.root, &["switch", &refs.integ]);

    let err = bounded(waves.ship(&refs, ShipMode::Squash)).await.unwrap_err();
    assert!(matches!(err, GitError::Failed(_)), "{err}");
    assert_eq!(git(&env.root, &["rev-parse", "main"]), main);
    git(&env.root, &["reset", "--hard", "HEAD"]);
    git(&env.root, &["switch", &refs.integ]);

    // The same ship without the flag succeeds.
    let waves = WaveGit { git: &handle, cfg: &plain, plan_id: "p1", repo: None };
    let out = bounded(waves.ship(&refs, ShipMode::MergeNoFf)).await.unwrap();
    assert!(matches!(out, ShipOutcome::Merged { .. }), "{out:?}");

    // Task commits: `commit_with(.., true)` signs, `commit` does not.
    std::fs::write(env.root.join("task.rs"), "task\n").unwrap();
    let files = vec!["task.rs".to_string()];
    let err = bounded(handle.commit_with(&files, "feat: add task", true)).await.unwrap_err();
    assert!(matches!(err, GitError::Failed(_)), "{err}");
    bounded(handle.commit(&files, "feat: add task")).await.unwrap();
    assert_eq!(git(&env.root, &["log", "-1", "--format=%s"]), "feat: add task");
}

/// The session's side of the flow, recorded: hooks, the dirty-tree question and the pushes.
struct Guard {
    root: PathBuf,
    log: Arc<Mutex<Vec<String>>>,
    dirty: Option<DirtyAnswer>,
    /// `(action, reason)`: the hook that denies the action.
    deny: Option<(&'static str, &'static str)>,
    /// What a push reports as not pushed.
    skipped: Vec<String>,
}

impl Guard {
    fn new(root: &Path, log: &Arc<Mutex<Vec<String>>>) -> Self {
        Guard { root: root.to_path_buf(), log: log.clone(), dirty: None, deny: None, skipped: Vec::new() }
    }
}

impl WaveGuard for Guard {
    fn before<'a>(&'a self, action: &'a str, _args: &'a [&'a str]) -> BoxFuture<'a, Result<(), String>> {
        self.log.lock().unwrap().push(format!("before {action}"));
        let denied = self.deny.filter(|(a, _)| *a == action).map(|(_, reason)| reason.to_string());
        Box::pin(async move { denied.map_or(Ok(()), Err) })
    }

    fn ask_dirty<'a>(&'a self, files: usize) -> BoxFuture<'a, Option<DirtyAnswer>> {
        self.log.lock().unwrap().push(format!("ask {files}"));
        Box::pin(async move { self.dirty })
    }

    fn push<'a>(&'a self, branches: &'a [String], tag: &'a str) -> BoxFuture<'a, Result<Vec<String>, String>> {
        let (head, tags) = (git(&self.root, &["branch", "--show-current"]), git(&self.root, &["tag", "--list"]));
        self.log.lock().unwrap().push(format!("push {} {tag} on={head} tags={tags}", branches.join(",")));
        Box::pin(async move { Ok(self.skipped.clone()) })
    }
}

struct LoggedRepo(Arc<Mutex<Vec<String>>>);

impl RepoClient for LoggedRepo {
    fn provider(&self) -> &str {
        "fake"
    }

    fn open_pr<'a>(&'a self, req: &'a PrRequest) -> BoxFuture<'a, Result<PrRef, RepoError>> {
        self.0.lock().unwrap().push(format!("open_pr {}", req.head));
        Box::pin(async { Ok(PrRef { number: 7, url: "https://example.invalid/pull/7".into() }) })
    }

    fn pr_status<'a>(&'a self, _: &'a PrRef) -> BoxFuture<'a, Result<PrState, RepoError>> {
        Box::pin(async { Ok(PrState::Open) })
    }
}

fn lines(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    log.lock().unwrap().clone()
}

#[tokio::test]
async fn a_wave_after_a_pull_request_or_off_ship_is_stacked_on_the_previous_wave() {
    for (ship, mode) in [("pr", ShipMode::Pr), ("off", ShipMode::Off)] {
        let Some((env, handle)) = repo() else { return };
        let cfg = GitCfg { ship: ship.into(), ..GitCfg::default() };
        let fake = FakeRepo::default();
        let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: Some(&fake) };
        let first = bounded(waves.start_wave(&wave("W1"))).await.unwrap();
        work(&env.root, "one.rs");
        bounded(waves.ship(&first, mode)).await.unwrap();
        let second = bounded(waves.start_wave(&wave("W2"))).await.unwrap();
        assert_eq!(second.base, "main", "{ship}: the pull request still targets the base");
        assert!(env.root.join("one.rs").exists(), "{ship}: W2 starts from W1's work");
        assert_eq!(raw(&env.root, &["merge-base", "--is-ancestor", &first.integ, &second.integ]).status.code(), Some(0), "{ship}");
    }

    // After a local merge the next wave starts from the base.
    let Some((env, handle)) = repo() else { return };
    let cfg = GitCfg::default();
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let first = bounded(waves.start_wave(&wave("W1"))).await.unwrap();
    work(&env.root, "one.rs");
    bounded(waves.ship(&first, ShipMode::MergeNoFf)).await.unwrap();
    let second = bounded(waves.start_wave(&wave("W2"))).await.unwrap();
    assert_eq!(git(&env.root, &["rev-parse", "main"]), git(&env.root, &["rev-parse", &second.integ]));
}

#[tokio::test]
async fn a_conflicting_merge_is_aborted_and_the_checkout_returns_to_the_integration_branch() {
    for mode in [ShipMode::MergeNoFf, ShipMode::Squash] {
        let Some((env, handle)) = repo() else { return };
        let cfg = GitCfg::default();
        let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
        let refs = bounded(waves.start_wave(&wave("W1"))).await.unwrap();
        work(&env.root, "shared.rs");
        git(&env.root, &["switch", "main"]);
        std::fs::write(env.root.join("shared.rs"), "main's own\n").unwrap();
        git(&env.root, &["add", "shared.rs"]);
        git(&env.root, &["commit", "-m", "feat: main adds shared"]);
        git(&env.root, &["switch", &refs.integ]);
        let main = git(&env.root, &["rev-parse", "main"]);

        let err = bounded(waves.ship(&refs, mode)).await.unwrap_err();
        assert!(matches!(&err, GitError::Failed(m) if m.contains("shared.rs")), "{mode:?}: the conflicting path is named: {err}");
        assert_eq!(git(&env.root, &["branch", "--show-current"]), refs.integ, "{mode:?}");
        assert_eq!(git(&env.root, &["status", "--porcelain"]), "", "{mode:?}: nothing half-merged is left");
        assert_ne!(raw(&env.root, &["rev-parse", "--verify", "-q", "MERGE_HEAD"]).status.code(), Some(0), "{mode:?}");
        assert_eq!(git(&env.root, &["rev-parse", "main"]), main, "{mode:?}: the base did not move");
        assert_eq!(git(&env.root, &["tag", "--list"]), "", "{mode:?}");
    }
}

#[tokio::test]
async fn the_dirty_tree_question_goes_to_the_session_and_the_answer_decides() {
    for (answer, stashed) in [(Some(DirtyAnswer::Continue), false), (Some(DirtyAnswer::Stash), true)] {
        let Some((env, handle)) = repo() else { return };
        std::fs::write(env.root.join("loose.txt"), "loose\n").unwrap();
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut guard = Guard::new(&env.root, &log);
        guard.dirty = answer;
        let cfg = GitCfg::default();
        let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
        bounded(waves.start_wave_with(&wave("W1"), &guard)).await.unwrap();
        assert_eq!(env.root.join("loose.txt").exists(), !stashed, "{answer:?}");
        assert_eq!(git(&env.root, &["branch", "--show-current"]), "integ/p1-W1");
        assert_eq!(lines(&log).first().map(String::as_str), Some("ask 1"), "{:?}", lines(&log));
    }

    // Nobody to ask, or a no: the wave is refused as before.
    let Some((env, handle)) = repo() else { return };
    std::fs::write(env.root.join("loose.txt"), "loose\n").unwrap();
    let log = Arc::new(Mutex::new(Vec::new()));
    let guard = Guard::new(&env.root, &log);
    let cfg = GitCfg::default();
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let err = bounded(waves.start_wave_with(&wave("W1"), &guard)).await.unwrap_err();
    assert!(matches!(&err, GitError::Refused(m) if m.contains("uncommitted")), "{err}");
    assert_eq!(git(&env.root, &["branch", "--show-current"]), "main");
    assert_eq!(lines(&log), ["ask 1"]);
}

#[tokio::test]
async fn pre_git_hooks_apply_to_the_wave_start_and_a_denied_ship_changes_nothing() {
    let Some((env, handle)) = repo() else { return };
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut guard = Guard::new(&env.root, &log);
    guard.deny = Some(("branch", "no new branches today"));
    let cfg = GitCfg::default();
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let err = bounded(waves.start_wave_with(&wave("W1"), &guard)).await.unwrap_err();
    assert!(matches!(&err, GitError::Refused(m) if m.contains("no new branches today")), "{err}");
    assert_eq!(git(&env.root, &["branch", "--show-current"]), "main");

    guard.deny = None;
    let refs = bounded(waves.start_wave_with(&wave("W1"), &guard)).await.unwrap();
    work(&env.root, "one.rs");
    let main = git(&env.root, &["rev-parse", "main"]);
    guard.deny = Some(("merge", "merges into main need review"));
    log.lock().unwrap().clear();
    let err = bounded(waves.ship_with(&refs, ShipMode::MergeNoFf, &guard)).await.unwrap_err();
    assert!(matches!(&err, GitError::Refused(m) if m.contains("merges into main need review")), "{err}");
    assert_eq!(git(&env.root, &["rev-parse", "main"]), main);
    assert_eq!(git(&env.root, &["branch", "--show-current"]), refs.integ, "a denied merge leaves the checkout where it was");
    assert!(lines(&log).contains(&"before merge".to_string()), "{:?}", lines(&log));

    guard.deny = Some(("tag", "no tags"));
    let err = bounded(waves.ship_with(&refs, ShipMode::MergeNoFf, &guard)).await.unwrap_err();
    assert!(matches!(&err, GitError::Refused(m) if m.contains("no tags")), "{err}");
    assert_eq!(git(&env.root, &["rev-parse", "main"]), main, "the tag hook is asked before the merge is made");

    guard.deny = None;
    log.lock().unwrap().clear();
    bounded(waves.ship_with(&refs, ShipMode::MergeNoFf, &guard)).await.unwrap();
    let seen = lines(&log);
    let at = |what: &str| seen.iter().position(|l| l.starts_with(what)).unwrap_or_else(|| panic!("`{what}` not in {seen:?}"));
    assert!(at("before branch") < at("before merge") && at("before merge") < at("before tag"), "{seen:?}");
}

#[tokio::test]
async fn ship_pushes_through_the_guard_before_the_pull_request_and_after_the_merge_and_tag() {
    // Pull request: the integration branch first, then the request.
    let Some((env, handle)) = repo() else { return };
    let log = Arc::new(Mutex::new(Vec::new()));
    let guard = Guard::new(&env.root, &log);
    let repo_client = LoggedRepo(log.clone());
    let cfg = GitCfg { ship: "pr".into(), ..GitCfg::default() };
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: Some(&repo_client) };
    let refs = bounded(waves.start_wave(&wave("W1"))).await.unwrap();
    work(&env.root, "one.rs");
    bounded(waves.ship_with(&refs, ShipMode::Pr, &guard)).await.unwrap();
    let seen = lines(&log);
    let pushed = seen.iter().position(|l| l.starts_with("push integ/p1-W1 ")).unwrap_or_else(|| panic!("{seen:?}"));
    assert!(seen.iter().position(|l| l == "open_pr integ/p1-W1").is_some_and(|open| pushed < open), "{seen:?}");

    // Push kinds that refuse the integration branch fail the ship before any request is made.
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut guard = Guard::new(&env.root, &log);
    guard.skipped = vec!["integ/p1-W1: workflow.git.push_kinds.integ is false".into()];
    let repo_client = LoggedRepo(log.clone());
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: Some(&repo_client) };
    let err = bounded(waves.ship_with(&refs, ShipMode::Pr, &guard)).await.unwrap_err();
    assert!(err.to_string().contains("push_kinds.integ"), "{err}");
    assert!(!lines(&log).iter().any(|l| l.starts_with("open_pr")), "{:?}", lines(&log));

    // A local merge: the base and the tag, once both exist.
    let Some((env, handle)) = repo() else { return };
    let log = Arc::new(Mutex::new(Vec::new()));
    let guard = Guard::new(&env.root, &log);
    let cfg = GitCfg::default();
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let refs = bounded(waves.start_wave(&wave("W1"))).await.unwrap();
    work(&env.root, "one.rs");
    bounded(waves.ship_with(&refs, ShipMode::MergeNoFf, &guard)).await.unwrap();
    assert_eq!(lines(&log).iter().filter(|l| l.starts_with("push")).cloned().collect::<Vec<_>>(), ["push main wave-p1-W1 on=main tags=wave-p1-W1"]);

    // `off` pushes nothing.
    let Some((env, handle)) = repo() else { return };
    let log = Arc::new(Mutex::new(Vec::new()));
    let guard = Guard::new(&env.root, &log);
    let waves = WaveGit { git: &handle, cfg: &cfg, plan_id: "p1", repo: None };
    let refs = bounded(waves.start_wave(&wave("W1"))).await.unwrap();
    work(&env.root, "one.rs");
    bounded(waves.ship_with(&refs, ShipMode::Off, &guard)).await.unwrap();
    assert!(!lines(&log).iter().any(|l| l.starts_with("push")), "{:?}", lines(&log));
}

#[tokio::test]
async fn the_runner_refuses_every_shape_the_wave_flow_does_not_use() {
    let Some((_env, handle)) = repo() else { return };
    for args in [
        vec!["merge", "--abort", "--quit"],
        vec!["merge", "--no-ff", "integ/p1-W1"],
        vec!["merge", "--ff-only", "integ/p1-W1"],
        vec!["tag", "-d", "wave-p1-W1"],
        vec!["tag", "-f", "wave-p1-W1"],
        vec!["tag", "wave-p1-W1", "HEAD~1"],
        vec!["switch", "-C", "integ/p1-W1", "main"],
        vec!["switch", "-c", "integ/p1-W1", "--force"],
        vec!["push", "origin", "--tags"],
        vec!["branch", "-d", "integ/p1-W1"],
        vec!["commit", "-S", "-m", "feat: x"],
        vec!["reset", "--hard", "HEAD"],
    ] {
        let err = handle.run(&args).await.unwrap_err();
        assert!(matches!(err, GitError::Refused(_)), "{args:?}: {err}");
    }
}

#[test]
fn every_wave_key_has_a_row_with_the_struct_default() {
    let cfg = GitCfg::default();
    let registry = Registry::builtin();
    let text = |s: &str| toml::Value::String(s.into());
    for (path, template, default) in [
        ("workflow.git.mode", false, text(&cfg.mode)),
        ("workflow.git.isolation", false, text(&cfg.isolation)),
        ("workflow.git.worktree_dir", true, text(&cfg.worktree_dir)),
        ("workflow.git.integ_branch", true, text(&cfg.integ_branch)),
        ("workflow.git.unit_branch", true, text(&cfg.unit_branch)),
        ("workflow.git.wave_tag", true, text(&cfg.wave_tag)),
        ("workflow.git.ship", false, text(&cfg.ship)),
        ("workflow.git.ship_requires", false, toml::Value::Array(cfg.ship_requires.iter().map(|s| text(s)).collect())),
        ("workflow.git.sign_commits", false, toml::Value::Boolean(cfg.sign_commits)),
    ] {
        let key = registry.get(path).unwrap_or_else(|| panic!("no row for {path}"));
        assert_eq!(key.template, template, "{path}");
        assert_eq!(key.default, Some(default), "{path}");
    }
}
