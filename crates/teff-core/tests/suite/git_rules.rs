use std::sync::Arc;

use serde_json::json;
use teff_core::git::{kind, runner, subject};
use teff_core::hooks::{HookBus, HookEvent, HookKind, HookReply};
use teff_core::protocol::{Role, SessionId};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_gate::ask::{Asker, Use};
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::protocol::{Answer, Decoded};

use crate::loop_common;
use loop_common::FnHook;

fn plan(paths: &[&str]) -> Plan {
    Plan {
        decisions: Vec::new(),
        understanding: "Add search support".into(),
        tasks: vec![TaskPlan {
            write_set: paths.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }],
    }
}

#[test]
fn command_allowlist_checks_each_shape_and_forbidden_item() {
    for args in [
        vec!["status", "--porcelain=v1", "-z"],
        vec!["status", "--porcelain=v1", "-z", "--untracked-files=all"],
        vec!["rev-parse", "--abbrev-ref", "HEAD"],
        vec!["rev-parse", "--verify", "HEAD"],
        vec![
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ],
        vec!["branch", "--list", "feat/search"],
        vec!["switch", "-c", "feat/search"],
        vec!["switch", "main"],
        vec!["stash", "push", "-u", "-m", "teff session"],
        vec!["add", "--", "a.rs"],
        vec!["commit", "-F", "message.txt"],
        vec!["push", "-u", "origin", "feat/search"],
        vec!["rev-list", "--count", "main..HEAD"],
        vec!["log", "-1", "--format=%B"],
    ] {
        assert!(runner::allowed(&args), "{args:?}");
    }
    for word in [
        "--force",
        "-f",
        "--force-with-lease",
        "--delete",
        "-d",
        "-D",
        "--amend",
        "reset",
        "rebase",
        "filter-branch",
    ] {
        assert!(!runner::allowed(&[word]), "{word}");
        assert!(
            !runner::allowed(&["push", "-u", "origin", "feature", word]),
            "{word}"
        );
    }
    for args in [
        vec!["fetch"],
        vec!["pull"],
        vec!["clean"],
        vec!["config"],
        vec!["init"],
        vec!["branch", "new"],
        vec!["switch", "--detach", "HEAD"],
        vec!["switch", "-C", "main"],
        vec!["add", "-A"],
        vec!["commit", "-m", "feat: change"],
        vec!["push", "other", "main"],
        vec!["rev-parse", "--output", "x"],
        vec!["log", "-1", "--format=%B", "--exec=x"],
    ] {
        assert!(!runner::allowed(&args), "{args:?}");
    }
}

#[test]
fn memory_read_shapes_accept_only_bounded_log_and_blame_arguments() {
    let prefix = [
        "log",
        "--no-ext-diff",
        "--no-textconv",
        "-n20",
        "--format=%h %cs %s",
    ];
    for filter in ["--grep=copper", "-Scopper", "-Gcopper", "--follow"] {
        let mut args = prefix.to_vec();
        args.extend([
            "--name-only",
            "--since=2026-01-01",
            filter,
            "--",
            "src/lib.rs",
        ]);
        assert!(runner::allowed(&args), "{args:?}");
    }
    let history = [
        "log",
        "--no-ext-diff",
        "--no-textconv",
        "--format=%x1e%H%x00%ct%x00%s",
        "--name-only",
        "-z",
    ];
    let sha = "a".repeat(40);
    for range in ["HEAD".to_string(), format!("{sha}..HEAD")] {
        let mut args = history.to_vec();
        args.push(&range);
        assert!(runner::allowed(&args));
    }
    for range in ["main..HEAD", "--all", "HEAD;touch", "../HEAD", "aaaa..HEAD"] {
        let mut args = history.to_vec();
        args.push(range);
        assert!(!runner::allowed(&args));
    }
    for range in [":copper:src/lib.rs", "1,20:src/lib.rs", "10,29:src/lib.rs"] {
        let mut args = prefix.to_vec();
        args.extend(["--since=2026-01-01", "-L", range]);
        assert!(runner::allowed(&args));
    }
    assert!(runner::allowed(&[
        "blame",
        "-L",
        "1,20",
        "--",
        "src/lib.rs"
    ]));
    for (since, filter, path) in [
        ("--since=", "-Scopper", "src/lib.rs"),
        ("--since=2026\n01", "-Scopper", "src/lib.rs"),
        ("--since=2026", "--output=result", "src/lib.rs"),
        ("--since=2026", "--grep=", "src/lib.rs"),
        ("--since=2026", "-Gbad\nregex", "src/lib.rs"),
        ("--since=2026", "-Scopper", "../outside.rs"),
        ("--since=2026", "--follow", ".git/config"),
    ] {
        let mut args = prefix.to_vec();
        args.extend(["--name-only", since, filter, "--", path]);
        assert!(!runner::allowed(&args), "{args:?}");
    }
    for range in ["0,20", "1,21", "20,1", "1,-1", "--output=x"] {
        assert!(!runner::allowed(&[
            "blame",
            "-L",
            range,
            "--",
            "src/lib.rs"
        ]));
    }
    for range in [
        ":bad.*:src/lib.rs",
        ":copper:../outside.rs",
        "1,21:src/lib.rs",
        "1,20:.git/config",
    ] {
        let mut args = prefix.to_vec();
        args.extend(["--since=2026", "-L", range]);
        assert!(!runner::allowed(&args));
    }
    let mut follow = prefix.to_vec();
    follow.extend(["--name-only", "--since=2026", "--follow", "--"]);
    assert!(!runner::allowed(&follow));
    assert!(!runner::allowed(&[
        "blame",
        "--contents",
        "outside",
        "--",
        "src/lib.rs"
    ]));
}

#[test]
fn history_shapes_read_a_page_of_commits_and_one_heads_reach() {
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let range = format!("{sha}..HEAD");
    let head = ["log", "--no-ext-diff", "--no-textconv", "--raw", "--numstat", "-M", "-z", "--no-abbrev", runner::LOG_FORMAT];
    let log = |tail: &[&str]| {
        let mut args = head.to_vec();
        args.extend_from_slice(tail);
        runner::allowed(&args)
    };
    assert!(log(&["--max-count=200", "HEAD"]));
    assert!(log(&["--max-count=200", "--skip=400", sha]));
    assert!(log(&["--max-count=1", &range]));
    for tail in [
        vec!["HEAD"],
        vec!["--max-count=201", "HEAD"],
        vec!["--max-count=0", "HEAD"],
        vec!["--max-count=200", "--all"],
        vec!["--max-count=200", "main"],
        vec!["--max-count=200", "--skip=-1", "HEAD"],
        vec!["--max-count=200", "HEAD", "--output=x"],
    ] {
        assert!(!log(&tail), "{tail:?}");
    }
    assert!(runner::allowed(&["rev-list", "HEAD"]));
    assert!(runner::allowed(&["rev-list", sha]));
    assert!(!runner::allowed(&["rev-list", "--all"]));
    assert!(!runner::allowed(&["rev-list", "main"]));
}

#[test]
fn history_content_shapes_take_ids_and_a_path_inside_the_tree() {
    let old = "0123456789abcdef0123456789abcdef01234567";
    let new = "89abcdef0123456789abcdef0123456789abcdef";
    let diff = |a: &str, b: &str, path: &str| runner::allowed(&["diff", "--no-color", "--no-ext-diff", "--unified=3", a, b, "--", path]);
    assert!(diff(old, new, "src/lib.rs"));
    assert!(!diff("HEAD", new, "src/lib.rs"));
    assert!(!diff(old, "main", "src/lib.rs"));
    assert!(!diff(&old[..12], new, "src/lib.rs"));
    assert!(!diff(old, new, "../secret"));
    assert!(!diff(old, new, "--output=x:y"));
    assert!(runner::allowed(&["cat-file", "blob", old]));
    assert!(!runner::allowed(&["cat-file", "blob", "HEAD"]));
    assert!(!runner::allowed(&["cat-file", "blob", &old[..39]]));
    assert!(!runner::allowed(&["cat-file", "commit", old]));
    assert!(!runner::allowed(&["cat-file", "-p", old]));
}

#[test]
fn wave_shapes_are_exact_and_nothing_else_is_added() {
    let message = "chore(wave): merge W1 p1";
    for args in [
        vec!["switch", "-c", "integ/p1-W1", "main"],
        vec!["merge", "--no-ff", "--no-edit", "-m", message, "integ/p1-W1"],
        vec!["merge", "-S", "--no-ff", "--no-edit", "-m", message, "integ/p1-W1"],
        vec!["merge", "--squash", "integ/p1-W1"],
        vec!["tag", "wave-p1-W1"],
        vec!["commit", "-S", "-F", "message.txt"],
        vec!["merge", "--abort"],
        vec!["switch", "--discard-changes", "integ/p1-W1"],
    ] {
        assert!(runner::allowed(&args), "{args:?}");
    }
    for args in [
        vec!["switch", "-c", "integ/p1-W1", "main", "extra"],
        vec!["switch", "-c", "integ/p1-W1", "--main"],
        vec!["switch", "-c", "integ/p1-W1", "a..b"],
        vec!["merge", "--abort", "--quit"],
        vec!["merge", "--continue"],
        vec!["switch", "--discard-changes"],
        vec!["switch", "--discard-changes", "a..b"],
        vec!["switch", "--discard-changes", "integ/p1-W1", "extra"],
        vec!["merge", "integ/p1-W1"],
        vec!["merge", "--no-ff", "integ/p1-W1"],
        vec!["merge", "--ff-only", "integ/p1-W1"],
        vec!["merge", "--no-ff", "--no-edit", "-m", "two\nlines", "integ/p1-W1"],
        vec!["merge", "--no-ff", "--no-edit", "-m", "", "integ/p1-W1"],
        vec!["merge", "--no-ff", "--no-edit", "-m", message, "-s"],
        vec!["merge", "--no-ff", "--no-edit", "-m", message, "integ/p1-W1", "--force"],
        vec!["merge", "--squash", "integ/p1-W1", "other"],
        vec!["merge", "--squash", "--abort"],
        vec!["tag", "-d", "wave-p1-W1"],
        vec!["tag", "-f", "wave-p1-W1"],
        vec!["tag", "-a", "wave-p1-W1"],
        vec!["tag", "wave-p1-W1", "HEAD"],
        vec!["tag", "bad tag"],
        vec!["commit", "-S"],
        vec!["commit", "-S", "-m", "feat: x"],
        vec!["commit", "-S", "-F", "--amend"],
        vec!["commit", "-S", "--amend", "-F", "message.txt"],
        vec!["push", "origin", "--tags"],
        vec!["branch", "-d", "integ/p1-W1"],
    ] {
        assert!(!runner::allowed(&args), "{args:?}");
    }
    assert!(!runner::allowed_admin(&["tag", "wave-p1-W1"]));
}

#[test]
fn worktree_shapes_are_exact_and_force_stays_admin() {
    for args in [
        vec!["worktree", "add", "/tmp/wt/p1-W1-T1", "-b", "u/W1/T1", "integ/p1-W1"],
        vec!["worktree", "add", "C:/lib/with space/p1-W1-T1", "-b", "u/W1/T1", "integ/p1-W1"],
        vec!["worktree", "remove", "/tmp/wt/p1-W1-T1"],
        vec!["worktree", "list", "--porcelain"],
    ] {
        assert!(runner::allowed(&args), "{args:?}");
    }
    for args in [
        vec!["worktree"],
        vec!["worktree", "add", "/tmp/wt", "u/W1/T1"],
        vec!["worktree", "add", "/tmp/wt", "-b", "u/W1/T1"],
        vec!["worktree", "add", "-f", "/tmp/wt", "-b", "u/W1/T1", "integ/p1-W1"],
        vec!["worktree", "add", "--detach", "/tmp/wt", "-b", "u/W1/T1", "integ/p1-W1"],
        vec!["worktree", "add", "/tmp/wt", "-b", "u/W1/T1", "a..b"],
        vec!["worktree", "add", "/tmp/wt", "-b", "bad name", "integ/p1-W1"],
        vec!["worktree", "add", "/tmp/wt", "-b", "u/W1/T1", "integ/p1-W1", "extra"],
        vec!["worktree", "add", "--lock", "-b", "u/W1/T1", "integ/p1-W1"],
        vec!["worktree", "add", "", "-b", "u/W1/T1", "integ/p1-W1"],
        vec!["worktree", "remove"],
        vec!["worktree", "remove", "--force", "/tmp/wt"],
        vec!["worktree", "remove", "-f", "/tmp/wt"],
        vec!["worktree", "remove", "--", "/tmp/wt"],
        vec!["worktree", "remove", "/tmp/wt", "extra"],
        vec!["worktree", "remove", "/tmp/wt\nx"],
        vec!["worktree", "prune"],
        vec!["worktree", "move", "/tmp/a", "/tmp/b"],
        vec!["worktree", "lock", "/tmp/wt"],
        vec!["worktree", "list"],
        vec!["worktree", "list", "--porcelain", "-z"],
    ] {
        assert!(!runner::allowed(&args), "{args:?}");
    }
    assert!(runner::allowed_admin(&["worktree", "remove", "--force", "/tmp/wt/p1-W1-T1"]));
    for args in [
        vec!["worktree", "remove", "--force"],
        vec!["worktree", "remove", "--force", "--force", "/tmp/wt"],
        vec!["worktree", "remove", "--force", "-x"],
        vec!["worktree", "remove", "--force", ""],
        vec!["worktree", "add", "/tmp/wt", "-b", "u/W1/T1", "integ/p1-W1"],
        vec!["worktree", "prune"],
    ] {
        assert!(!runner::allowed_admin(&args), "{args:?}");
    }
}

#[test]
fn deleting_a_unit_branch_is_one_exact_admin_shape() {
    assert!(runner::allowed_admin(&["branch", "-D", "u/W1/T1"]));
    for args in [
        vec!["branch", "-D", "main"],
        vec!["branch", "-D", "integ/p1-W1"],
        vec!["branch", "-D", "feature/x"],
        vec!["branch", "-D", "u"],
        vec!["branch", "-D", "u/"],
        vec!["branch", "-D", "u/bad name"],
        vec!["branch", "-D", "u/a..b"],
        vec!["branch", "-D"],
        vec!["branch", "-D", "u/W1/T1", "u/W1/T2"],
        vec!["branch", "-D", "-r", "u/W1/T1"],
        vec!["branch", "-D", "origin/u/W1/T1"],
        vec!["branch", "--delete", "--force", "u/W1/T1"],
        vec!["branch", "-d", "-f", "u/W1/T1"],
        vec!["branch", "-M", "u/W1/T1", "main"],
    ] {
        assert!(!runner::allowed_admin(&args), "{args:?}");
    }
    // The plain runner never deletes a branch.
    assert!(!runner::allowed(&["branch", "-D", "u/W1/T1"]));
}

#[test]
fn docs_rule_beats_choice_and_unknown_is_feature() {
    let ask = Asker::scripted(Arc::new(|use_, card, qs| {
        assert_eq!(use_, Use::GitKind);
        assert!(card.text.contains("understanding:") && card.text.contains("paths:"));
        assert_eq!(
            qs[0].options,
            [
                "feature: new behaviour",
                "fix: corrects a bug",
                "refactor: restructures code without changing behaviour",
                "docs: documentation only",
                "chore: build, config, dependencies or tooling",
            ]
        );
        vec![Answer {
            probabilities: vec![],
            decoded: Decoded::Choice(1),
            checkpoint: "fixture".into(),
            cached: false,
        }]
    }));
    assert_eq!(
        kind::decide(
            Some(&ask),
            &plan(&["docs/api.rs", "notes.md", "a.rst", "b.adoc", "c.txt"])
        ),
        "docs"
    );
    assert_eq!(kind::decide(Some(&ask), &plan(&["src/lib.rs"])), "fix");
    assert_eq!(kind::decide(None, &plan(&["src/lib.rs"])), "feature");
    assert_eq!(kind::decide(None, &plan(&[])), "feature");
}

#[test]
fn slug_is_ascii_bounded_and_nonempty() {
    assert_eq!(kind::slug("  Add SEARCH / support! "), "add-search-support");
    assert_eq!(kind::slug("你好"), "change");
    let slug = kind::slug(&"Word - ".repeat(30));
    assert!(slug.len() <= 40 && !slug.ends_with('-'));
    assert!(
        slug.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    );
}

#[test]
fn subjects_validate_format_attribution_and_session_ids() {
    let ids = vec!["vendor-id".into(), "model-id".into()];
    for good in [
        "feat: add search",
        "fix(parser): handle empty input",
        "refactor: simplify",
        "docs: explain",
        "chore: update",
    ] {
        assert!(subject::valid(good, &ids), "{good}");
    }
    for bad in [
        "feature: add",
        "feat(): add",
        "feat: ",
        "feat: Co-Authored x",
        "fix: SIGNED-OFF x",
        "docs: generated",
        "chore: teff",
        "feat: MODEL-ID",
        "feat: vendor-ID",
        "fix: a\ntrailer",
        "fix: a\rtrailer",
    ] {
        assert!(!subject::valid(bad, &ids), "{bad}");
    }
    assert!(!subject::valid(&format!("feat: {}", "x".repeat(67)), &ids));
    assert_eq!(
        subject::fallback("feature", "add search", &ids),
        "feat: add search"
    );
    assert!(subject::valid(
        &subject::fallback("fix", "generated by model-id", &ids),
        &ids
    ));
}

#[tokio::test]
async fn subject_retries_once_then_falls_back_and_cuts_first_line() {
    for (replies, expected) in [
        (vec!["bad", "fix: valid\nCo-Authored trailer"], "fix: valid"),
        (vec!["generated", "feat: teff"], "feat: task title"),
    ] {
        let provider = ScriptedProvider::new(replies.into_iter().map(text_reply).collect());
        let models = StaticModels::new(Arc::new(provider.clone()));
        let got = subject::generate(
            &models,
            "feature",
            "understanding",
            "task title",
            &["a.rs".into()],
            &[],
            None,
        )
        .await;
        assert_eq!(got, expected);
        assert_eq!(provider.requests().len(), 2);
        assert_eq!(provider.remaining(), 0);
        assert!(provider.requests().iter().all(|r| r.max_output.is_some()));
        let _ = Role::Utility;
    }
}

#[tokio::test]
async fn pre_git_rewrites_merge_and_later_hook_sees_message() {
    let first = FnHook::new("first", &[HookKind::PreGit], |_| HookReply {
        input: Some(json!({"message":"feat: first", "branch":"feat/first"})),
        ..Default::default()
    });
    let second = FnHook::new("second", &[HookKind::PreGit], |ev| {
        assert!(matches!(ev, HookEvent::PreGit { message: Some(m), .. } if m == "feat: first"));
        HookReply {
            input: Some(json!({"message":"feat: second"})),
            ..Default::default()
        }
    });
    let bus = HookBus::new(vec![first, second], None);
    let out = bus
        .fire(&HookEvent::PreGit {
            session: SessionId("test".into()),
            action: "commit".into(),
            args: vec![],
            message: Some("feat: original".into()),
        })
        .await;
    assert_eq!(
        out.input,
        Some(json!({"message":"feat: second", "branch":"feat/first"}))
    );
}
