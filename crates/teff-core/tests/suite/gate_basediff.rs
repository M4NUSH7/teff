//! The review gate compares `git diff --name-only <task base>` with the recorded edits
//! (19/09 behaviour 4-7).
use crate::loop_common;
use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::gate::GateBridge;
use teff_core::hooks::{Hook, HookEvent};
use teff_core::gate::basediff::{BaseDiff, Diff};
use teff_core::git::runner::allowed;
use teff_core::session::Approvals;
use teff_core::testing::ScriptedProvider;
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::{Attempt, GateResult};

/// What happens between a task's start and its review.
#[derive(Clone)]
enum Act {
    Write(&'static str),
    Commit,
    Shell(&'static str),
    /// A hook event of another session binds the bridge to it before the task starts.
    Rebind,
}

struct Run {
    root: PathBuf,
    tasks: Vec<(TaskPlan, Vec<Act>)>,
    out: Arc<Mutex<Vec<GateResult>>>,
}

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn shell(root: &Path, command: &str) {
    #[cfg(windows)]
    let mut cmd = {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", command]);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", command]);
        c
    };
    assert!(cmd.current_dir(root).output().expect("shell runs").status.success(), "{command}");
}

impl Pipeline for Run {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let gate = t.get::<GateBridge>().unwrap();
            let all: Vec<TaskPlan> = self.tasks.iter().map(|(t, _)| t.clone()).collect();
            gate.plan(t, &prompt, &Plan { decisions: Vec::new(), understanding: prompt.clone(), tasks: all }, Attempt::default()).await;
            for (task, acts) in &self.tasks {
                if acts.iter().any(|a| matches!(a, Act::Rebind)) {
                    let other = HookEvent::TurnEnd { session: "subagent-session".into(), turn: 1 };
                    gate.run(&other).await;
                }
                gate.begin_task(&task.id).await;
                for act in acts {
                    match act {
                        Act::Rebind => {}
                        Act::Write(name) => std::fs::write(self.root.join(name), "changed").unwrap(),
                        Act::Commit => {
                            git(&self.root, &["add", "-A"]);
                            git(&self.root, &["commit", "-m", "step"]);
                        }
                        Act::Shell(command) => shell(&self.root, command),
                    }
                }
                let result = gate.review(t, task, Attempt::default()).await;
                self.out.lock().unwrap().push(result);
            }
            Ok(())
        })
    }
}

fn task(id: &str) -> TaskPlan {
    TaskPlan {
        id: id.into(),
        title: "component".into(),
        steps: vec!["update a component".into()],
        write_set: vec!["a.txt".into()],
        requirements: vec!["a component".into()],
        files: vec!["a.txt".into()],
        est_lines: 20,
        ..Default::default()
    }
}

fn configure(env: &Env, review: Value) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[local]\n[plan]\nenforce=false\n[permissions]\nmode='auto'\nask=[]\n").unwrap();
    std::fs::write(env.home().join("workflow.json"), json!({"review": review}).to_string()).unwrap();
}

fn repo(env: &Env) {
    git(&env.root, &["init", "-q"]);
    std::fs::write(env.root.join("a.txt"), "first").unwrap();
    git(&env.root, &["add", "-A"]);
    git(&env.root, &["commit", "-m", "base"]);
}

async fn run(env: &Env, tasks: Vec<(TaskPlan, Vec<Act>)>) -> Vec<GateResult> {
    let out = Arc::new(Mutex::new(vec![]));
    let (mut front, handle) = teff_core::testing::engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::DenyAll,
        {
            let (root, got) = (env.root.clone(), out.clone());
            move |b| { b.pipeline(Arc::new(Run { root, tasks, out: got })); }
        },
    );
    started(&mut front).await;
    run_turn(&mut front, "component").await;
    finish(front, handle).await;
    out.lock().unwrap().clone()
}

fn notes(r: &GateResult) -> String {
    r.notes.join("\n")
}

fn failures(r: &GateResult) -> String {
    let hard = r.hard.iter().filter(|c| !c.passed).map(|c| format!("{} {}", c.name, c.detail));
    r.missing.iter().map(|m| format!("{} {}", m.check, m.detail)).chain(hard).collect::<Vec<_>>().join("\n")
}

#[tokio::test]
async fn warn_names_a_changed_file_with_no_recorded_edit_and_not_an_explained_one() {
    let env = Env::new();
    configure(&env, json!({}));
    repo(&env);
    let mut gen_task = task("T1");
    gen_task.commands = vec!["python gen.py".into()];
    gen_task.write_set = vec!["gen.txt".into()];
    let results = run(&env, vec![(gen_task, vec![Act::Write("gen.txt"), Act::Write("rogue.txt")])]).await;
    let text = notes(&results[0]);
    assert!(text.contains("rogue.txt"), "{text}");
    assert!(!text.contains("gen.txt"), "a write-set file of a declared command is explained: {text}");
    assert!(!failures(&results[0]).contains("rogue.txt"), "warn does not fail the task: {}", failures(&results[0]));
}

#[tokio::test]
async fn a_file_written_by_a_shell_command_is_named() {
    let env = Env::new();
    configure(&env, json!({}));
    repo(&env);
    let results = run(&env, vec![(task("T1"), vec![Act::Shell("echo hi > from_shell.txt")])]).await;
    assert!(notes(&results[0]).contains("from_shell.txt"), "{}", notes(&results[0]));
}

#[tokio::test]
async fn a_modified_tracked_file_is_named_too() {
    let env = Env::new();
    configure(&env, json!({}));
    repo(&env);
    std::fs::write(env.root.join("other.txt"), "x").unwrap();
    git(&env.root, &["add", "-A"]);
    git(&env.root, &["commit", "-m", "other"]);
    let results = run(&env, vec![(task("T1"), vec![Act::Write("other.txt")])]).await;
    assert!(notes(&results[0]).contains("other.txt"), "{}", notes(&results[0]));
}

#[tokio::test]
async fn block_fails_the_task_naming_the_files() {
    let env = Env::new();
    configure(&env, json!({"diff_check": "block"}));
    repo(&env);
    let results = run(&env, vec![(task("T1"), vec![Act::Write("rogue.txt")])]).await;
    assert_ne!(results[0].verdict, teff_gate::GateVerdict::Yes);
    assert!(failures(&results[0]).contains("rogue.txt"), "{}", failures(&results[0]));
}

#[tokio::test]
async fn a_hook_of_another_session_does_not_move_the_task_base() {
    let env = Env::new();
    configure(&env, json!({"diff_check": "block"}));
    repo(&env);
    let results = run(&env, vec![(task("T1"), vec![Act::Rebind, Act::Write("rogue.txt")])]).await;
    assert_ne!(results[0].verdict, teff_gate::GateVerdict::Yes);
    assert!(failures(&results[0]).contains("rogue.txt"), "the base is under the plan's session: {}", failures(&results[0]));
}

#[tokio::test]
async fn off_checks_nothing() {
    let env = Env::new();
    configure(&env, json!({"diff_check": "off"}));
    repo(&env);
    let results = run(&env, vec![(task("T1"), vec![Act::Write("rogue.txt")])]).await;
    assert!(!notes(&results[0]).contains("rogue.txt"), "{}", notes(&results[0]));
    assert!(!failures(&results[0]).contains("rogue.txt"), "{}", failures(&results[0]));
}

#[tokio::test]
async fn lockfiles_and_target_are_ignored_by_default_and_the_globs_are_configurable() {
    let env = Env::new();
    configure(&env, json!({}));
    repo(&env);
    std::fs::create_dir_all(env.root.join("target")).unwrap();
    std::fs::write(env.root.join("target/out.bin"), "x").unwrap();
    let results = run(&env, vec![(task("T1"), vec![Act::Write("Cargo.lock"), Act::Write("rogue.txt")])]).await;
    let text = notes(&results[0]);
    assert!(text.contains("rogue.txt"), "{text}");
    assert!(!text.contains("Cargo.lock") && !text.contains("out.bin"), "{text}");

    let env = Env::new();
    configure(&env, json!({"diff_ignore": ["docs/**"]}));
    repo(&env);
    std::fs::create_dir_all(env.root.join("docs")).unwrap();
    std::fs::write(env.root.join("docs/x.md"), "x").unwrap();
    let results = run(&env, vec![(task("T1"), vec![Act::Write("Cargo.lock")])]).await;
    let text = notes(&results[0]);
    assert!(text.contains("Cargo.lock"), "a configured list replaces the default: {text}");
    assert!(!text.contains("x.md"), "{text}");
}

#[tokio::test]
async fn files_dirty_before_the_task_are_left_out_unless_the_task_changed_them() {
    let env = Env::new();
    configure(&env, json!({}));
    repo(&env);
    std::fs::write(env.root.join("notes.txt"), "scratch").unwrap();
    std::fs::write(env.root.join("a.txt"), "edited before the task").unwrap();
    let results = run(&env, vec![(task("T1"), vec![Act::Write("rogue.txt")])]).await;
    let text = notes(&results[0]);
    assert!(text.contains("rogue.txt"), "{text}");
    assert!(!text.contains("notes.txt") && !text.contains("a.txt"), "already dirty before the task: {text}");

    let env = Env::new();
    configure(&env, json!({}));
    repo(&env);
    std::fs::write(env.root.join("notes.txt"), "scratch").unwrap();
    let results = run(&env, vec![(task("T1"), vec![Act::Write("notes.txt")])]).await;
    assert!(notes(&results[0]).contains("notes.txt"), "content changed after the snapshot: {}", notes(&results[0]));
}

#[tokio::test]
async fn task_bases_are_keyed_by_session_and_task() {
    let env = Env::new();
    repo(&env);
    let diff = BaseDiff::default();
    diff.begin(&env.root, "s1", "t1").await;
    std::fs::write(env.root.join("one.txt"), "x").unwrap();
    git(&env.root, &["add", "-A"]);
    git(&env.root, &["commit", "-m", "later"]);
    diff.begin(&env.root, "s2", "t1").await;
    let first = diff.check(&env.root, "s1", "t1", &[], &[], &[]).await;
    assert_eq!(first, Diff::Unexplained(vec!["one.txt".into()]), "s1 keeps its own base");
    assert_eq!(diff.check(&env.root, "s2", "t1", &[], &[], &[]).await, Diff::Clean);
}

#[tokio::test]
async fn the_base_is_taken_at_each_task_start() {
    let env = Env::new();
    configure(&env, json!({}));
    repo(&env);
    let tasks = vec![
        (task("T1"), vec![Act::Write("one.txt"), Act::Commit]),
        (task("T2"), vec![Act::Write("two.txt")]),
    ];
    let results = run(&env, tasks).await;
    assert!(notes(&results[0]).contains("one.txt"), "a commit after the base is still in the diff: {}", notes(&results[0]));
    let second = notes(&results[1]);
    assert!(second.contains("two.txt"), "{second}");
    assert!(!second.contains("one.txt"), "T1 was committed before T2 started: {second}");
}

#[tokio::test]
async fn outside_a_git_repository_the_check_is_skipped_with_one_note() {
    let env = Env::new();
    configure(&env, json!({}));
    let results = run(&env, vec![(task("T1"), vec![Act::Write("rogue.txt")]), (task("T2"), vec![Act::Write("more.txt")])]).await;
    assert!(notes(&results[0]).contains("not a git repository"), "{}", notes(&results[0]));
    assert!(!notes(&results[0]).contains("rogue.txt"));
    assert!(!notes(&results[1]).contains("not a git repository"), "one note per session: {}", notes(&results[1]));
}

#[test]
fn the_git_runner_allows_exactly_the_two_read_only_shapes() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    assert!(allowed(&["diff", "--name-only", sha]));
    assert!(allowed(&["ls-files", "--others", "--exclude-standard"]));
    assert!(allowed(&["rev-parse", "--verify", "HEAD"]));
    for refused in [
        vec!["diff", "--name-only"],
        vec!["diff", "--name-only", "--output=x"],
        vec!["diff", "--name-only", "main"],
        vec!["diff", sha],
        vec!["diff", "--name-only", sha, "--", "a"],
        vec!["ls-files"],
        vec!["ls-files", "--others"],
        vec!["ls-files", "--others", "--exclude-standard", "-z"],
    ] {
        assert!(!allowed(&refused), "{refused:?}");
    }
}

#[tokio::test]
async fn a_non_ascii_path_that_a_command_task_declared_is_explained() {
    let env = Env::new();
    configure(&env, json!({"diff_check": "block"}));
    repo(&env);
    let mut gen_task = task("T1");
    gen_task.commands = vec!["python gen.py".into()];
    gen_task.write_set = vec!["caf\u{e9}.txt".into()];
    let results = run(&env, vec![(gen_task, vec![Act::Write("caf\u{e9}.txt"), Act::Write("rogue.txt")])]).await;
    let text = failures(&results[0]);
    assert!(text.contains("rogue.txt"), "{text}");
    assert!(!text.contains("caf"), "git prints the name C-quoted; it still matches the declared file: {text}");
}

#[tokio::test]
async fn a_write_set_directory_covers_its_files_with_or_without_a_trailing_slash() {
    for entry in ["gen", "gen/"] {
        let env = Env::new();
        configure(&env, json!({"diff_check": "block"}));
        repo(&env);
        std::fs::create_dir_all(env.root.join("gen")).unwrap();
        let mut gen_task = task("T1");
        gen_task.commands = vec!["python gen.py".into()];
        gen_task.write_set = vec![entry.into()];
        let results = run(&env, vec![(gen_task, vec![Act::Write("gen/out.txt"), Act::Write("rogue.txt")])]).await;
        let text = failures(&results[0]);
        assert!(text.contains("rogue.txt"), "{entry}: {text}");
        assert!(!text.contains("out.txt"), "{entry}: generated files below the directory are explained: {text}");
    }
}
