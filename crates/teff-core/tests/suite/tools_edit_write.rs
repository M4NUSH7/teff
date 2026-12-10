//! `edit`, `write` and the hard path guard.

use crate::tools_common;

use serde_json::json;
use teff_core::protocol::ToolStatus;
use teff_core::tool::{ActionKind, Change};
use tools_common::*;

#[tokio::test]
async fn tools_edit_replaces_a_unique_match() {
    let env = Env::new();
    let p = env.write("src/a.rs", "fn one() {}\nfn two() {}\n");
    let edit = tool(&session_tools(&env), "edit");
    let out = run(&edit, json!({"path": "src/a.rs", "old": "fn two() {}", "new": "fn two() {\n    1\n}"}), &env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert_eq!(out.content, "edited src/a.rs (+3 -1 lines)");
    assert_eq!(read_to_string(&p), "fn one() {}\nfn two() {\n    1\n}\n");
    assert_eq!(out.touched.len(), 1);
    assert_eq!(out.touched[0].path, "src/a.rs");
    assert_eq!(out.touched[0].change, Change::Modified);
    assert_eq!(out.diffs.len(), 1);
    assert_eq!(out.diffs[0].path, "src/a.rs");
    assert_eq!(out.diffs[0].old, "fn one() {}\nfn two() {}\n");
    assert_eq!(out.diffs[0].new, "fn one() {}\nfn two() {\n    1\n}\n");
}

#[tokio::test]
async fn tools_edit_reports_the_count_when_not_unique() {
    let env = Env::new();
    let p = env.write("a.txt", "x\nx\nx\n");
    let edit = tool(&session_tools(&env), "edit");

    let many = run(&edit, json!({"path": "a.txt", "old": "x", "new": "y"}), &env.cx("c1")).await;
    assert_eq!(many.status, ToolStatus::Failed);
    assert!(many.content.contains("3 times"), "{}", many.content);
    let none = run(&edit, json!({"path": "a.txt", "old": "q", "new": "y"}), &env.cx("c2")).await;
    assert_eq!(none.status, ToolStatus::Failed);
    assert!(none.content.contains("0 matches"), "{}", none.content);
    assert_eq!(read_to_string(&p), "x\nx\nx\n", "a failed edit changes nothing");

    let all = run(&edit, json!({"path": "a.txt", "old": "x", "new": "y", "replace_all": true}), &env.cx("c3")).await;
    assert_eq!(all.content, "edited a.txt (+3 -3 lines)");
    assert_eq!(read_to_string(&p), "y\ny\ny\n");
}

#[tokio::test]
async fn tools_edit_rejects_same_text_empty_old_and_missing_files() {
    let env = Env::new();
    env.write("a.txt", "x\n");
    let edit = tool(&session_tools(&env), "edit");
    for input in [
        json!({"path": "a.txt", "old": "x", "new": "x"}),
        json!({"path": "a.txt", "old": "", "new": "x"}),
        json!({"path": "missing.txt", "old": "x", "new": "y"}),
        json!({"path": "a.txt", "old": "x"}),
    ] {
        let out = run(&edit, input.clone(), &env.cx("c1")).await;
        assert_eq!(out.status, ToolStatus::Failed, "{input}");
    }
}

#[tokio::test]
async fn tools_edit_keeps_crlf_line_endings() {
    let env = Env::new();
    let p = env.write("w.txt", "one\r\ntwo\r\nthree\r\n");
    let edit = tool(&session_tools(&env), "edit");
    let out = run(&edit, json!({"path": "w.txt", "old": "one\ntwo", "new": "uno\ndos\ndos2"}), &env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert_eq!(std::fs::read(&p).unwrap(), b"uno\r\ndos\r\ndos2\r\nthree\r\n");

    // An LF file stays LF.
    let q = env.write("u.txt", "one\ntwo\n");
    run(&edit, json!({"path": "u.txt", "old": "one\ntwo", "new": "a\nb"}), &env.cx("c2")).await;
    assert_eq!(std::fs::read(&q).unwrap(), b"a\nb\n");
}

#[tokio::test]
async fn tools_write_creates_parents_and_marks_created_then_modified() {
    let env = Env::new();
    let write = tool(&session_tools(&env), "write");
    let p = env.root.join("deep/er/new.txt");

    let out = run(&write, json!({"path": "deep/er/new.txt", "content": "a\nb\n"}), &env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert_eq!(out.content, "wrote deep/er/new.txt (2 lines)");
    assert_eq!(read_to_string(&p), "a\nb\n");
    assert_eq!(out.touched[0].change, Change::Created);
    assert_eq!(out.touched[0].path, "deep/er/new.txt");
    assert_eq!(out.diffs[0].old, "");
    assert_eq!(out.diffs[0].new, "a\nb\n");

    let again = run(&write, json!({"path": "deep/er/new.txt", "content": "c\n"}), &env.cx("c2")).await;
    assert_eq!(again.touched[0].change, Change::Modified);
    assert_eq!(again.diffs[0].old, "a\nb\n");
    assert_eq!(read_to_string(&p), "c\n");
}

#[tokio::test]
async fn tools_write_goes_through_a_temporary_file_and_leaves_none() {
    let env = Env::new();
    let write = tool(&session_tools(&env), "write");
    run(&write, json!({"path": "a.txt", "content": "1"}), &env.cx("c1")).await;
    run(&write, json!({"path": "a.txt", "content": "2"}), &env.cx("c2")).await;
    let names: Vec<String> = std::fs::read_dir(&env.root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["a.txt"]);
    assert!(run(&write, json!({"path": ".", "content": "x"}), &env.cx("c3")).await.status == ToolStatus::Failed);
}

#[test]
fn tools_write_actions_are_one_write_of_the_absolute_path() {
    let env = Env::new();
    let tools = session_tools(&env);
    for (name, input) in [
        ("write", json!({"path": "a/b.txt", "content": "x"})),
        ("edit", json!({"path": "a/b.txt", "old": "x", "new": "y"})),
    ] {
        let a = tool(&tools, name).actions(&input, &env.cx("c1")).unwrap();
        assert_eq!((a.len(), a[0].kind), (1, ActionKind::Write));
        assert_eq!(a[0].paths, [env.root.join("a/b.txt")]);
    }
}

fn refused(env: &Env, input: serde_json::Value) -> String {
    let tools = session_tools(env);
    for name in ["write", "edit"] {
        let mut i = input.clone();
        i["content"] = json!("x");
        i["old"] = json!("a");
        i["new"] = json!("b");
        let err = tool(&tools, name).actions(&i, &env.cx("c1")).map_err(refusal).expect_err(&format!("{name} {i}"));
        assert!(err.contains("off limits"), "{name}: {err}");
    }
    "ok".into()
}

#[tokio::test]
async fn tools_guard_refuses_the_git_folder_in_actions_and_in_call() {
    let env = Env::new();
    env.write(".git/config", "[core]\n");
    refused(&env, json!({"path": ".git/config"}));
    refused(&env, json!({"path": ".git/hooks/pre-commit"}));
    refused(&env, json!({"path": ".git"}));
    refused(&env, json!({"path": "src/../.git/config"}));
    refused(&env, json!({"path": "./.git/./config"}));
    refused(&env, json!({"path": env.root.join(".git").join("config").to_string_lossy()}));

    // `call` repeats the check for an input that skipped `actions`.
    let out = tool(&session_tools(&env), "write")
        .call(json!({"path": ".git/config", "content": "pwned"}), &env.cx("c2"))
        .await;
    assert_eq!(out.status, ToolStatus::Failed);
    assert_eq!(read_to_string(&env.root.join(".git/config")), "[core]\n");
    // Files that merely start with the name are fine.
    let tools = session_tools(&env);
    assert!(tool(&tools, "write").actions(&json!({"path": ".gitignore", "content": "x"}), &env.cx("c3")).is_ok());
    assert!(tool(&tools, "write").actions(&json!({"path": "sub/.github/x.yml", "content": "x"}), &env.cx("c3")).is_ok());
}

#[test]
fn tools_guard_follows_a_git_file_to_the_real_git_folder() {
    let env = Env::new();
    let real = env.tmp.path().join("main-repo/.git/worktrees/wt");
    std::fs::create_dir_all(&real).unwrap();
    std::fs::write(real.join("commondir"), "../..\n").unwrap();
    env.write(".git", &format!("gitdir: {}\n", real.display()));
    let tools = session_tools(&env);
    let write = tool(&tools, "write");

    for target in [real.join("HEAD"), real.join("../../config")] {
        let err = write
            .actions(&json!({"path": target.to_string_lossy(), "content": "x"}), &env.cx("c1"))
            .map_err(refusal).expect_err(&target.display().to_string());
        assert!(err.contains("off limits"), "{err}");
    }
    // The `.git` file itself is under `<root>/.git`.
    assert!(write.actions(&json!({"path": ".git", "content": "x"}), &env.cx("c2")).is_err());
}

#[test]
fn tools_guard_refuses_the_teff_home_and_sot_toml() {
    let env = Env::new();
    let tools = session_tools(&env);
    let write = tool(&tools, "write");
    for target in [
        env.home.join("config.toml"),
        env.home.join("library/x/teff.db"),
        env.home.join("../teff-home/./hooks/x.sh"),
    ] {
        let err = write
            .actions(&json!({"path": target.to_string_lossy(), "content": "x"}), &env.cx("c1"))
            .map_err(refusal).expect_err(&target.display().to_string());
        assert!(err.contains("off limits"), "{err}");
    }
    let err = write.actions(&json!({"path": ".teff/sot.toml", "content": "x"}), &env.cx("c2")).map_err(refusal).unwrap_err();
    assert!(err.contains("sot.toml"), "{err}");
    assert!(write.actions(&json!({"path": "a/../.teff/sot.toml", "content": "x"}), &env.cx("c2")).is_err());
    // Other files in `.teff` are not covered by this guard.
    assert!(write.actions(&json!({"path": ".teff/other.toml", "content": "x"}), &env.cx("c3")).is_ok());
}

#[cfg(windows)]
#[test]
fn tools_guard_sees_through_windows_case_and_trailing_dot_tricks() {
    let env = Env::new();
    let write = tool(&session_tools(&env), "write");
    for path in [
        ".GIT/config",
        ".Git\\Config",
        ".git./config",
        ".git /config",
        "SRC\\..\\.GIT\\HEAD",
        ".TEFF/SOT.TOML",
    ] {
        assert!(
            write.actions(&json!({"path": path, "content": "x"}), &env.cx("c1")).is_err(),
            "{path}"
        );
    }
    let upper_root = env.root.to_string_lossy().to_uppercase();
    let abs = format!("{upper_root}\\.git\\config");
    assert!(write.actions(&json!({"path": abs, "content": "x"}), &env.cx("c2")).is_err());
    let verbatim = format!(r"\\?\{}\.git\config", env.root.display());
    assert!(write.actions(&json!({"path": verbatim, "content": "x"}), &env.cx("c3")).is_err());
}

#[tokio::test]
async fn tools_write_set_confines_a_subagent() {
    let env = Env::new();
    env.write("docs/old.md", "old\n");
    let tools = session_tools(&env);
    let (write, edit) = (tool(&tools, "write"), tool(&tools, "edit"));
    let cx = env.with_write_set("c1", &["docs/", "notes.txt"]);

    assert!(write.actions(&json!({"path": "docs/new.md", "content": "x"}), &cx).is_ok());
    assert!(write.actions(&json!({"path": "notes.txt", "content": "x"}), &cx).is_ok());
    for path in ["src/a.rs", "docs", "other/docs/x.md", "../outside.txt"] {
        let err = write.actions(&json!({"path": path, "content": "x"}), &cx).map_err(refusal).unwrap_err();
        assert!(err.starts_with("outside write_set:"), "{path}: {err}");
    }
    let err = edit.actions(&json!({"path": "src/a.rs", "old": "a", "new": "b"}), &cx).map_err(refusal).unwrap_err();
    assert!(err.starts_with("outside write_set:"), "{err}");

    let out = write.call(json!({"path": "src/a.rs", "content": "x"}), &cx).await;
    assert_eq!(out.status, ToolStatus::Failed);
    assert!(!env.root.join("src/a.rs").exists());
    let ok = run(&edit, json!({"path": "docs/old.md", "old": "old", "new": "new"}), &cx).await;
    assert_eq!(ok.status, ToolStatus::Ok);
}

#[test]
fn tools_guard_comes_before_the_write_set() {
    let env = Env::new();
    let write = tool(&session_tools(&env), "write");
    let cx = env.with_write_set("c1", &[".git/"]);
    let err = write.actions(&json!({"path": ".git/config", "content": "x"}), &cx).map_err(refusal).unwrap_err();
    assert!(err.contains("off limits"), "{err}");
}
