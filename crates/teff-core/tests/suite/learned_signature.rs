//! Acceptance 1: exact and general signatures for a table of actions, both shells.

use std::path::PathBuf;

use teff_core::learned::{Learnable, Signature, signature_of};
use teff_core::policy::{PathCx, ShellKind};
use teff_core::tool::{Action, ActionKind};
use teff_store::project;

use Learnable::{DeleteIn, ReadOut, ShellSafe, WriteIn};
use ShellKind::{Posix, PowerShell};

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    outside: PathBuf,
    user_home: PathBuf,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let base = project::canonical(tmp.path()).unwrap();
    let root = base.join("proj");
    let outside = base.join("outside");
    let user_home = base.join("userhome");
    for d in [root.join("src"), outside.clone(), user_home.clone()] {
        std::fs::create_dir_all(d).unwrap();
    }
    Env { _tmp: tmp, root, outside, user_home }
}

fn slashes(p: &std::path::Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn shell(cmd: &str) -> Action {
    let mut a = Action::new(ActionKind::Shell, cmd);
    a.command = Some(cmd.to_string());
    a
}

fn files(kind: ActionKind, paths: Vec<PathBuf>) -> Action {
    let mut a = Action::new(kind, "files");
    a.paths = paths;
    a
}

enum Want {
    No,
    Sig(String, Option<String>, Learnable),
}

fn yes(cmd: &str, general: Option<&str>, class: Learnable) -> Want {
    Want::Sig(format!("shell: {cmd}"), general.map(str::to_string), class)
}

fn check(e: &Env, tool: &str, shell_kind: ShellKind, a: &Action, want: &Want, label: &str) {
    let cx = PathCx { root: &e.root, home: &e.user_home };
    let got = signature_of(a, tool, shell_kind, &cx);
    let expect = match want {
        Want::No => None,
        Want::Sig(exact, general, class) => Some(Signature {
            exact: exact.clone(),
            general: general.clone(),
            class: *class,
        }),
    };
    assert_eq!(got, expect, "{label}");
}

#[test]
fn shell_table() {
    let e = env();
    let out = slashes(&e.outside);
    let rows: Vec<(ShellKind, String, Want)> = vec![
        (Posix, "cargo test --workspace".into(), yes("cargo test --workspace", Some("cargo test --workspace paths=none"), ShellSafe)),
        (Posix, "cargo   test    --workspace".into(), yes("cargo test --workspace", Some("cargo test --workspace paths=none"), ShellSafe)),
        (Posix, "  cargo test --workspace  ".into(), yes("cargo test --workspace", Some("cargo test --workspace paths=none"), ShellSafe)),
        (Posix, "cargo test -p a --workspace".into(), yes("cargo test -p a --workspace", Some("cargo test --workspace,-p paths=none"), ShellSafe)),
        (Posix, "cargo test --workspace -p b".into(), yes("cargo test --workspace -p b", Some("cargo test --workspace,-p paths=none"), ShellSafe)),
        (Posix, "cargo test".into(), yes("cargo test", Some("cargo test paths=none"), ShellSafe)),
        (Posix, "cargo build --release".into(), yes("cargo build --release", Some("cargo build --release paths=none"), ShellSafe)),
        (Posix, "cargo check --workspace --all-targets".into(), yes("cargo check --workspace --all-targets", Some("cargo check --all-targets,--workspace paths=none"), ShellSafe)),
        (Posix, "cargo clippy --workspace -- -D warnings".into(), yes("cargo clippy --workspace -- -D warnings", Some("cargo clippy --workspace paths=none"), ShellSafe)),
        (Posix, "cargo fmt --all -- --check".into(), yes("cargo fmt --all -- --check", Some("cargo fmt --all paths=none"), ShellSafe)),
        (Posix, "cargo doc --no-deps".into(), yes("cargo doc --no-deps", Some("cargo doc --no-deps paths=none"), ShellSafe)),
        (Posix, "cargo bench".into(), yes("cargo bench", Some("cargo bench paths=none"), ShellSafe)),
        (Posix, "cargo tree".into(), yes("cargo tree", Some("cargo tree paths=none"), ShellSafe)),
        (Posix, "cargo metadata --format-version=1".into(), yes("cargo metadata --format-version=1", Some("cargo metadata --format-version paths=none"), ShellSafe)),
        (Posix, "cargo run".into(), yes("cargo run", None, ShellSafe)),
        (Posix, "cargo install foo".into(), yes("cargo install foo", None, ShellSafe)),
        (Posix, "cargo publish".into(), Want::No),
        (Posix, "cargo clean".into(), yes("cargo clean", None, DeleteIn)),
        (Posix, "git status".into(), yes("git status", Some("git status paths=none"), ShellSafe)),
        (Posix, "git diff HEAD~1".into(), yes("git diff HEAD~1", Some("git diff paths=none"), ShellSafe)),
        (Posix, "git log --oneline -5".into(), yes("git log --oneline -5", Some("git log --oneline,-5 paths=none"), ShellSafe)),
        (Posix, "git show HEAD".into(), yes("git show HEAD", Some("git show paths=none"), ShellSafe)),
        (Posix, "git add .".into(), yes("git add .", Some("git add paths=in"), WriteIn)),
        (Posix, "git add src/lib.rs".into(), yes("git add src/lib.rs", Some("git add paths=in"), WriteIn)),
        (Posix, "git commit -m \"fix thing\"".into(), yes("git commit -m \"fix thing\"", Some("git commit -m paths=none"), WriteIn)),
        (Posix, "git commit -m \"other   message\"".into(), yes("git commit -m \"other   message\"", Some("git commit -m paths=none"), WriteIn)),
        (Posix, "git commit -am \"x\"".into(), yes("git commit -am \"x\"", Some("git commit -am paths=none"), WriteIn)),
        (Posix, "git commit -m \"a/b c\"".into(), yes("git commit -m \"a/b c\"", Some("git commit -m paths=none"), WriteIn)),
        (Posix, "git commit --amend".into(), Want::No),
        (Posix, "git push".into(), Want::No),
        (Posix, "git push --force".into(), Want::No),
        (Posix, "git branch -D old".into(), Want::No),
        (Posix, "git rebase main".into(), Want::No),
        (Posix, "rm -rf ./build".into(), yes("rm -rf ./build", None, DeleteIn)),
        (Posix, "rm ../x".into(), Want::No),
        (Posix, format!("rm -rf {out}/x"), Want::No),
        (Posix, "ls ./src".into(), yes("ls ./src", None, ShellSafe)),
        (Posix, "echo hi > out.txt".into(), yes("echo hi > out.txt", None, WriteIn)),
        (Posix, "cargo test > log.txt".into(), yes("cargo test > log.txt", None, WriteIn)),
        (Posix, format!("echo hi > {out}/x.txt"), Want::No),
        (Posix, "cargo test && cargo build".into(), yes("cargo test && cargo build", Some("cargo test paths=none && cargo build paths=none"), ShellSafe)),
        (Posix, "cargo test && cargo run".into(), yes("cargo test && cargo run", None, ShellSafe)),
        (Posix, "cargo build\ncargo test".into(), yes("cargo build\ncargo test", Some("cargo build paths=none && cargo test paths=none"), ShellSafe)),
        (Posix, "npm test".into(), yes("npm test", Some("npm test paths=none"), ShellSafe)),
        (Posix, "npm run build".into(), yes("npm run build", None, ShellSafe)),
        (Posix, "npm install".into(), yes("npm install", None, ShellSafe)),
        (Posix, "npm publish".into(), Want::No),
        (Posix, "pnpm lint".into(), yes("pnpm lint", Some("pnpm lint paths=none"), ShellSafe)),
        (Posix, "yarn typecheck".into(), yes("yarn typecheck", Some("yarn typecheck paths=none"), ShellSafe)),
        (Posix, "yarn".into(), yes("yarn", None, ShellSafe)),
        (Posix, "go test ./...".into(), yes("go test ./...", Some("go test paths=in"), ShellSafe)),
        (Posix, "go vet ./pkg/...".into(), yes("go vet ./pkg/...", Some("go vet paths=in"), ShellSafe)),
        (Posix, "pytest -k widget".into(), yes("pytest -k widget", Some("pytest -k paths=none"), ShellSafe)),
        (Posix, "pytest tests/test_a.py -x".into(), yes("pytest tests/test_a.py -x", Some("pytest -x paths=in"), ShellSafe)),
        (Posix, "python build.py".into(), yes("python build.py", None, ShellSafe)),
        (Posix, "ruff check .".into(), yes("ruff check .", Some("ruff check paths=in"), ShellSafe)),
        (Posix, "ruff format --check".into(), yes("ruff format --check", Some("ruff format --check paths=none"), ShellSafe)),
        (Posix, "tsc --noEmit".into(), yes("tsc --noEmit", Some("tsc --noEmit paths=none"), ShellSafe)),
        (Posix, "rustfmt src/main.rs".into(), yes("rustfmt src/main.rs", Some("rustfmt paths=in"), ShellSafe)),
        (Posix, "cargo test -p a --manifest-path ../other/Cargo.toml".into(), Want::No),
        (Posix, "cargo build --target-dir=/tmp/x".into(), yes("cargo build --target-dir=/tmp/x", None, ShellSafe)),
        (Posix, "echo *".into(), yes("echo *", None, ShellSafe)),
        (Posix, "echo 'a   b'   c".into(), yes("echo 'a   b' c", None, ShellSafe)),
        (Posix, "curl -X POST https://example.com".into(), Want::No),
        (Posix, "ssh host".into(), Want::No),
        (Posix, "gh pr create".into(), Want::No),
        (Posix, "eval foo".into(), Want::No),
        (Posix, "echo $(whoami)".into(), Want::No),
        (Posix, "echo \"unterminated".into(), Want::No),
        (Posix, "".into(), Want::No),
        (PowerShell, "cargo test --workspace".into(), yes("cargo test --workspace", Some("cargo test --workspace paths=none"), ShellSafe)),
        (PowerShell, "cargo    test".into(), yes("cargo test", Some("cargo test paths=none"), ShellSafe)),
        (PowerShell, "Get-ChildItem ./src".into(), yes("Get-ChildItem ./src", None, ShellSafe)),
        (PowerShell, "Remove-Item ./build -Recurse".into(), yes("Remove-Item ./build -Recurse", None, DeleteIn)),
        (PowerShell, format!("Remove-Item {out}/x"), Want::No),
        (PowerShell, "git commit -m 'msg'".into(), yes("git commit -m 'msg'", Some("git commit -m paths=none"), WriteIn)),
        (PowerShell, "git push origin main".into(), Want::No),
        (PowerShell, "Invoke-Expression foo".into(), Want::No),
    ];
    assert!(rows.len() >= 50, "{} rows", rows.len());
    for (kind, cmd, want) in &rows {
        check(&e, "bash", *kind, &shell(cmd), want, &format!("{kind:?}: {cmd:?}"));
    }
}

#[test]
fn compound_with_different_flag_order_shares_general() {
    let e = env();
    let cx = PathCx { root: &e.root, home: &e.user_home };
    let a = signature_of(&shell("cargo test -p a --workspace"), "bash", Posix, &cx).unwrap();
    let b = signature_of(&shell("cargo test --workspace -p b"), "bash", Posix, &cx).unwrap();
    assert_ne!(a.exact, b.exact);
    assert_eq!(a.general, b.general);
    assert!(a.general.is_some());
}

#[test]
fn newline_is_not_a_space() {
    let e = env();
    let cx = PathCx { root: &e.root, home: &e.user_home };
    let nl = signature_of(&shell("cargo build\ncargo test"), "bash", Posix, &cx).unwrap();
    let sp = signature_of(&shell("cargo build cargo test"), "bash", Posix, &cx).unwrap();
    assert_ne!(nl.exact, sp.exact);
}

#[test]
fn file_tool_table() {
    let e = env();
    let r = &e.root;
    let out = &e.outside;
    let wi = |exact: &str| Want::Sig(exact.to_string(), None, WriteIn);
    let di = |exact: &str| Want::Sig(exact.to_string(), None, DeleteIn);
    let ro = |exact: String| Want::Sig(exact, None, ReadOut);
    let mut both = [slashes(&r.join("a.txt")), format!("{}/f.txt", slashes(out))];
    both.sort();
    let mixed = format!("read: {}", both.join(", "));
    let mut asked = files(ActionKind::Write, vec![r.join("src").join("a.rs")]);
    asked.ask = Some("the tool wants a prompt".to_string());
    let mut asked_shell = shell("cargo test");
    asked_shell.ask = Some("the tool wants a prompt".to_string());
    let mut no_command = Action::new(ActionKind::Shell, "none");
    no_command.command = None;
    let mut mcp = Action::new(ActionKind::Mcp, "mcp");
    mcp.server = Some("s".to_string());
    mcp.tool = Some("t".to_string());

    let rows: Vec<(&str, Action, Want)> = vec![
        ("write", files(ActionKind::Write, vec![r.join("src").join("a.rs")]), wi("write: src/a.rs")),
        ("edit", files(ActionKind::Write, vec![r.join("src").join("a.rs")]), wi("edit: src/a.rs")),
        ("Edit", files(ActionKind::Write, vec![r.join("src").join("a.rs")]), wi("edit: src/a.rs")),
        ("write", files(ActionKind::Write, vec![r.join("src").join("b.rs"), r.join("src").join("a.rs")]), wi("write: src/a.rs, src/b.rs")),
        ("write", files(ActionKind::Write, vec![r.join("src").join("..").join("n.txt")]), wi("write: n.txt")),
        ("write", files(ActionKind::Write, vec![out.join("a.rs")]), Want::No),
        ("write", files(ActionKind::Write, vec![r.join("a.rs"), out.join("a.rs")]), Want::No),
        ("write", files(ActionKind::Write, vec![r.join("..").join("a.rs")]), Want::No),
        ("write", files(ActionKind::Write, vec![]), Want::No),
        ("apply_patch", files(ActionKind::Write, vec![r.join("a.rs")]), Want::No),
        ("write", asked, Want::No),
        ("delete", files(ActionKind::Delete, vec![r.join("a.txt")]), di("delete: a.txt")),
        ("delete", files(ActionKind::Delete, vec![r.join("b.txt"), r.join("a.txt")]), di("delete: a.txt, b.txt")),
        ("delete", files(ActionKind::Delete, vec![out.join("a.txt")]), Want::No),
        ("delete", files(ActionKind::Delete, vec![r.join("a.txt"), out.join("a.txt")]), Want::No),
        ("delete", files(ActionKind::Delete, vec![]), Want::No),
        ("read", files(ActionKind::Read, vec![out.join("f.txt")]), ro(format!("read: {}/f.txt", slashes(out)))),
        ("read", files(ActionKind::Read, vec![r.join("a.txt"), out.join("f.txt")]), ro(mixed)),
        ("read", files(ActionKind::Read, vec![r.join("a.txt")]), Want::No),
        ("read", files(ActionKind::Read, vec![]), Want::No),
        ("grep", files(ActionKind::Search, vec![out.join("f.txt")]), Want::No),
        ("mcp", mcp, Want::No),
        ("other", Action::new(ActionKind::Other, "other"), Want::No),
        ("bash", asked_shell, Want::No),
        ("bash", no_command, Want::No),
    ];
    for (i, (tool, a, want)) in rows.iter().enumerate() {
        check(&e, tool, Posix, a, want, &format!("file row {i} ({tool})"));
    }
}

#[test]
fn glob_characters_stay_literal_text() {
    let e = env();
    let cx = PathCx { root: &e.root, home: &e.user_home };
    let a = files(ActionKind::Write, vec![e.root.join("src").join("*.rs")]);
    let s = signature_of(&a, "write", Posix, &cx).unwrap();
    assert_eq!(s.exact, "write: src/*.rs");
    assert!(s.general.is_none());
}
