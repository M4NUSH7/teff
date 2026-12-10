//! Snapshots over a real repository, the skipped audit and two writers side by side (phase 15 unit 05, acceptance 1, 9, 10).

use std::path::Path;
use std::process::Command;

use teff_core::contract::Contract;
use teff_core::git::Git;
use teff_core::protocol::{AgentId, SessionId, TaskId};
use teff_core::run_audit::{AuditInput, IssueKind, Severity, Snapshot, StepJudge, audit};
use teff_core::subagents::Leases;
use teff_core::tool::WriteSet;
use teff_gate::plan::TaskPlan;
use teff_store::ProjectRef;

const HELLO: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

fn git_in(root: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(status.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&status.stderr));
}

fn repo(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    git_in(dir.path(), &["init", "-q"]);
    git_in(dir.path(), &["config", "core.autocrlf", "false"]);
    for (name, text) in files {
        write(dir.path(), name, text);
    }
    git_in(dir.path(), &["add", "-A"]);
    git_in(dir.path(), &["commit", "-q", "-m", "base"]);
    dir
}

fn write(root: &Path, name: &str, text: &str) {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn open(root: &Path) -> Git {
    let project = ProjectRef { id: "t".into(), name: "t".into(), root: root.to_path_buf(), is_git: true };
    Git::open(root, &project).expect("a git project")
}

struct NoSteps;

impl StepJudge for NoSteps {
    fn carried_out(&self, _step: &str, _actions: &[teff_core::run_audit::ActionRow]) -> Option<bool> {
        None
    }
}

fn contract(agent: &str, write_set: &[&str]) -> Contract {
    Contract {
        agent: AgentId(agent.into()),
        session: SessionId("orch".into()),
        task: Some(TaskId("T1".into())),
        intent: "work".into(),
        write_set: write_set.iter().map(|s| s.to_string()).collect(),
        tools: vec!["edit".into()],
        acceptance: Vec::new(),
        grants: Vec::new(),
        resolved: None,
        deviation: None,
    }
}

#[tokio::test]
async fn a_snapshot_lists_dirty_files_with_hashes_and_reports_what_changed() {
    let dir = repo(&[("clean.txt", "clean\n"), ("mod.txt", "base\n"), ("del.txt", "del\n")]);
    let root = dir.path();
    write(root, "mod.txt", "changed\n");
    write(root, "new.txt", "hello");
    std::fs::remove_file(root.join("del.txt")).unwrap();
    let git = open(root);

    let before = Snapshot::take(Some(&git), root).await;
    assert!(before.git);
    assert_eq!(before.files.keys().collect::<Vec<_>>(), ["del.txt", "mod.txt", "new.txt"], "the clean file is not listed");
    assert_eq!(before.files["del.txt"], "gone");
    assert_eq!(before.files["new.txt"], HELLO);
    assert_eq!(before.files["mod.txt"].len(), 64);
    assert!(before.changed_since(&before).is_empty());

    write(root, "mod.txt", "changed again\n");
    write(root, "other.txt", "x");
    write(root, "del.txt", "del\n");
    let after = Snapshot::take(Some(&git), root).await;
    assert_ne!(after.files["mod.txt"], before.files["mod.txt"], "a file dirty both times with new content");
    assert_eq!(
        after.changed_since(&before),
        ["del.txt", "mod.txt", "other.txt"],
        "new.txt is unchanged; del.txt is clean again, which is a change"
    );
}

#[tokio::test]
async fn no_repository_gives_an_unavailable_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let none = Snapshot::take(None, dir.path()).await;
    assert!(!none.git && none.files.is_empty());
    assert!(none.changed_since(&Snapshot::default()).is_empty());
}

#[tokio::test]
async fn a_failing_git_call_or_hash_read_gives_one_skipped_warning_and_a_passing_audit() {
    // `git status` fails in a folder that is not a repository.
    let plain = tempfile::tempdir().unwrap();
    let failed = Snapshot::take(Some(&open(plain.path())), plain.path()).await;
    assert!(!failed.git);

    // A file that cannot be read makes the whole snapshot unavailable.
    let dir = tempfile::tempdir().unwrap();
    let locked = dir.path().join("locked.txt");
    std::fs::write(&locked, "x").unwrap();
    let _guard = lock(&locked);
    let unreadable = std::fs::read(&locked).is_err();
    if unreadable {
        assert!(!Snapshot::of_paths(dir.path(), &["locked.txt".to_string()]).git);
    }

    let contract = contract("worker-1", &["src/"]);
    let task = TaskPlan { id: "T1".into(), ..Default::default() };
    let readable = Snapshot::of_paths(dir.path(), &[]);
    let held = |_: &str| false;
    for (before, after) in [(&failed, &readable), (&readable, &failed)] {
        let input = AuditInput {
            contract: &contract,
            task: &task,
            before,
            after,
            claimed: &[],
            deviations: &[],
            actions: &[],
            gate: None,
            held_by_other: &held,
            agent_display: "",
            unapproved: &[],
            halt: None,
        };
        let report = audit(&input, &NoSteps);
        assert!(report.ok);
        assert_eq!(report.issues.len(), 1, "{:?}", report.issues);
        assert_eq!((report.issues[0].severity, report.issues[0].kind), (Severity::Warn, IssueKind::AuditSkipped));
    }
}

#[cfg(windows)]
fn lock(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().read(true).write(true).share_mode(0).open(path).unwrap()
}

#[cfg(unix)]
fn lock(path: &Path) -> std::fs::Permissions {
    use std::os::unix::fs::PermissionsExt;
    let permissions = std::fs::metadata(path).unwrap().permissions();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
    permissions
}

#[tokio::test]
async fn two_writers_with_disjoint_sets_each_pass_and_neither_owns_the_others_files() {
    let dir = repo(&[("a/x.txt", "1\n"), ("b/y.txt", "1\n")]);
    let root = dir.path();
    let git = open(root);
    let leases = Leases::new();
    let (a, b) = (AgentId("worker-1".into()), AgentId("worker-2".into()));
    assert!(leases.try_acquire(&a, &WriteSet { entries: vec!["a/".into()] }));
    assert!(leases.try_acquire(&b, &WriteSet { entries: vec!["b/".into()] }));
    assert_eq!(leases.holder_of("b/y.txt"), Some(b.clone()));
    assert_eq!(leases.holder_of("c/z.txt"), None);

    let before = Snapshot::take(Some(&git), root).await;
    write(root, "a/x.txt", "2\n");
    write(root, "b/y.txt", "2\n");
    let after = Snapshot::take(Some(&git), root).await;

    let task = TaskPlan { id: "T1".into(), ..Default::default() };
    for (me, name, own) in [(&a, "worker-1", "a/x.txt"), (&b, "worker-2", "b/y.txt")] {
        let contract = contract(name, &[if name == "worker-1" { "a/" } else { "b/" }]);
        let held = |p: &str| leases.holder_of(p).is_some_and(|who| who != *me);
        let input = AuditInput {
            contract: &contract,
            task: &task,
            before: &before,
            after: &after,
            claimed: &[],
            deviations: &[],
            actions: &[],
            gate: None,
            held_by_other: &held,
            agent_display: "",
            unapproved: &[],
            halt: None,
        };
        let report = audit(&input, &NoSteps);
        assert!(report.ok && report.issues.is_empty(), "{name}: {:?}", report.issues);
        assert_eq!(report.touched, [own], "{name} owns only its own file");
    }
}
