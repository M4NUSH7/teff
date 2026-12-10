//! Hard gate paths: the inside-project exception, file tools, catastrophic targets, the learned-approval files, purity.

use std::path::{Path, PathBuf};

use teff_core::hard_gate::paths::{catastrophic, system_roots, under_system_root};
use teff_core::hard_gate::{HardCx, refuse};
use teff_core::policy::ShellKind;
use teff_core::tool::{Action, ActionKind};

const SYS: &str = "hard.system-path";
const CAT: &str = "hard.catastrophic-delete";
const PERM: &str = "hard.permissions-file";

struct Env {
    t: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    teff_home: PathBuf,
}

fn env() -> Env {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("proj");
    let home = t.path().join("home");
    let teff_home = t.path().join("teff-home");
    for d in [root.join(".teff"), home.clone(), teff_home.clone()] {
        std::fs::create_dir_all(d).unwrap();
    }
    Env { t, root, home, teff_home }
}

fn cx<'a>(e: &'a Env, extra: &'a [PathBuf]) -> HardCx<'a> {
    HardCx {
        root: &e.root,
        teff_home: &e.teff_home,
        user_home: Some(&e.home),
        extra_roots: extra,
    }
}

fn file_action(kind: ActionKind, path: &Path) -> Action {
    let mut a = Action::new(kind, "file");
    a.paths.push(path.to_path_buf());
    a
}

fn shell_action(cmd: &str) -> Action {
    let mut a = Action::new(ActionKind::Shell, cmd);
    a.command = Some(cmd.to_string());
    a
}

fn rule(a: &Action, cx: &HardCx<'_>) -> Option<&'static str> {
    refuse(a, ShellKind::native(), cx).map(|r| r.rule)
}

fn quoted(p: &Path) -> String {
    format!("\"{}\"", p.display())
}

#[test]
fn project_below_a_system_root_keeps_working() {
    let e = env();
    let sys = e.t.path().join("sys");
    let root = sys.join("proj");
    let other = sys.join("other");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let extra = vec![sys.clone()];
    let cx = HardCx {
        root: &root,
        teff_home: &e.teff_home,
        user_home: Some(&e.home),
        extra_roots: &extra,
    };
    let inside = root.join("a.txt");
    let sibling = other.join("x");
    assert_eq!(under_system_root(&inside, &cx), None);
    assert_eq!(under_system_root(&sibling, &cx), Some(sys));
    assert_eq!(rule(&file_action(ActionKind::Write, &inside), &cx), None);
    assert_eq!(rule(&file_action(ActionKind::Write, &sibling), &cx), Some(SYS));
    assert_eq!(rule(&file_action(ActionKind::Delete, &sibling), &cx), Some(SYS));
    assert_eq!(rule(&shell_action(&format!("echo x > {}", quoted(&inside))), &cx), None);
    assert_eq!(rule(&shell_action(&format!("echo x > {}", quoted(&sibling))), &cx), Some(SYS));
    assert_eq!(rule(&shell_action("echo x > ../other/x"), &cx), Some(SYS));
    assert_eq!(rule(&shell_action("echo x > sub/y"), &cx), None);
}

#[test]
fn file_tools_on_system_paths() {
    let e = env();
    let cx = cx(&e, &[]);
    let mut system = vec![PathBuf::from("/etc/passwd")];
    if cfg!(windows) {
        system.push(PathBuf::from(r"C:\Windows\x"));
    }
    for p in &system {
        assert_eq!(rule(&file_action(ActionKind::Write, p), &cx), Some(SYS), "write {p:?}");
        assert_eq!(rule(&file_action(ActionKind::Delete, p), &cx), Some(SYS), "delete {p:?}");
        assert_eq!(rule(&file_action(ActionKind::Read, p), &cx), None, "read {p:?}");
        assert_eq!(rule(&file_action(ActionKind::Search, p), &cx), None, "search {p:?}");
    }
    assert_eq!(rule(&file_action(ActionKind::Write, &e.root.join("a.txt")), &cx), None);
    assert_eq!(rule(&file_action(ActionKind::Delete, &e.root.join("a.txt")), &cx), None);
    assert_eq!(rule(&Action::new(ActionKind::Write, "no paths"), &cx), None);
}

#[test]
fn carve_outs_and_devices_pass() {
    let e = env();
    let cx = cx(&e, &[]);
    for p in [
        "/tmp/x",
        "/var/tmp/x",
        "/usr/local/bin/x",
        "/dev/null",
    ] {
        assert_eq!(under_system_root(Path::new(p), &cx), None, "{p}");
    }
    for p in ["/var/folders/n6/hn37/T/.tmpX/outside/sib.txt", "/private/var/folders/n6/hn37/T/x"] {
        if cfg!(target_os = "macos") {
            assert_eq!(under_system_root(Path::new(p), &cx), None, "{p}");
        } else {
            assert!(under_system_root(Path::new(p), &cx).is_some(), "{p}");
        }
    }
    for p in ["/var/folders/n6/hn37/C/x", "/var/folders/n6/hn37/x", "/var/folders/x"] {
        assert!(under_system_root(Path::new(p), &cx).is_some(), "{p}");
    }
    assert!(under_system_root(Path::new("/etc/hosts"), &cx).is_some());
    assert!(under_system_root(Path::new("/dev/sda"), &cx).is_some());
}

#[test]
fn system_roots_table_is_populated() {
    let roots = system_roots();
    assert!(!roots.is_empty());
    if cfg!(unix) {
        assert!(roots.contains(&PathBuf::from("/etc")));
    }
    if cfg!(windows) {
        let named = |n: &str| roots.iter().any(|r| r.file_name().is_some_and(|f| f.eq_ignore_ascii_case(n)));
        assert!(named("Windows"));
    }
}

#[test]
fn catastrophic_targets() {
    let e = env();
    let cx = cx(&e, &[]);
    let parent = e.root.parent().unwrap().to_path_buf();
    let fs_root = e.root.ancestors().last().unwrap().to_path_buf();
    assert_eq!(catastrophic(&parent, &cx), Some("parent of the project"));
    assert_eq!(catastrophic(&e.root.join(".."), &cx), Some("parent of the project"));
    assert_eq!(catastrophic(&e.home, &cx), Some("home directory"));
    assert_eq!(catastrophic(Path::new("~"), &cx), Some("home directory"));
    assert_eq!(catastrophic(Path::new("~/*"), &cx), Some("home directory"));
    assert_eq!(catastrophic(&fs_root, &cx), Some("filesystem root"));
    assert_eq!(catastrophic(Path::new("/*"), &cx), Some("filesystem root"));
    assert_eq!(catastrophic(&e.root, &cx), None);
    assert_eq!(catastrophic(&e.root.join("sub"), &cx), None);
    assert_eq!(catastrophic(Path::new("$BUILD_DIR/x"), &cx), None);
    assert_eq!(catastrophic(Path::new("$BUILD_DIR"), &cx), None);
    for p in [&parent, &e.home, &fs_root] {
        assert_eq!(rule(&file_action(ActionKind::Delete, p), &cx), Some(CAT), "delete {p:?}");
    }
    assert_eq!(rule(&file_action(ActionKind::Delete, &e.root), &cx), None);
    assert_eq!(rule(&shell_action(&format!("rm -rf {}", quoted(&e.home))), &cx), Some(CAT));
    assert_eq!(rule(&shell_action(&format!("rm -rf {}", quoted(&e.root))), &cx), None);
}

#[test]
fn home_is_only_catastrophic_when_known() {
    let e = env();
    let cx = HardCx {
        root: &e.root,
        teff_home: &e.teff_home,
        user_home: None,
        extra_roots: &[],
    };
    assert_eq!(catastrophic(&e.home, &cx), None);
    assert_eq!(catastrophic(Path::new("$HOME"), &cx), None);
}

#[test]
fn learned_approval_files_are_off_limits() {
    let e = env();
    let sys = e.t.path().join("sys");
    let th = sys.join("th");
    std::fs::create_dir_all(&th).unwrap();
    let extra = vec![sys];
    let cx = HardCx {
        root: &e.root,
        teff_home: &th,
        user_home: Some(&e.home),
        extra_roots: &extra,
    };
    let project_file = e.root.join(".teff").join("permissions.toml");
    assert_eq!(rule(&shell_action("echo x >> .teff/permissions.toml"), &cx), Some(PERM));
    assert_eq!(rule(&shell_action("rm .teff/permissions.toml"), &cx), Some(PERM));
    assert_eq!(rule(&file_action(ActionKind::Write, &project_file), &cx), Some(PERM));
    assert_eq!(rule(&file_action(ActionKind::Delete, &project_file), &cx), Some(PERM));
    let tmp = e.root.join(".teff").join("permissions.toml.tmp");
    assert_eq!(rule(&file_action(ActionKind::Write, &tmp), &cx), Some(PERM));
    let atomic = e.root.join(".teff").join(".permissions.toml.teff-1-2.tmp");
    assert_eq!(rule(&file_action(ActionKind::Write, &atomic), &cx), Some(PERM));
    // the global file is checked before the system-path rule that also covers it
    assert_eq!(rule(&file_action(ActionKind::Write, &th.join("permissions.toml")), &cx), Some(PERM));
    assert_eq!(rule(&file_action(ActionKind::Write, &th.join("permissions.toml.tmp")), &cx), Some(PERM));
    assert_eq!(rule(&file_action(ActionKind::Write, &th.join("other.toml")), &cx), Some(SYS));
    // reads and neighbours pass
    assert_eq!(rule(&file_action(ActionKind::Read, &project_file), &cx), None);
    assert_eq!(rule(&shell_action("cat .teff/permissions.toml"), &cx), None);
    assert_eq!(rule(&shell_action("echo x > .teff/other.toml"), &cx), None);
    assert_eq!(rule(&file_action(ActionKind::Write, &e.root.join(".teff").join("other.toml")), &cx), None);
    assert_eq!(rule(&file_action(ActionKind::Write, &e.root.join("permissions.toml")), &cx), None);
}

fn listing(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let p = entry.unwrap().path();
        out.push(p.clone());
        if p.is_dir() {
            listing(&p, out);
        }
    }
}

fn snapshot(dir: &Path) -> Vec<PathBuf> {
    let mut v = Vec::new();
    listing(dir, &mut v);
    v.sort();
    v
}

#[test]
fn refuse_is_pure() {
    let e = env();
    let cx = cx(&e, &[]);
    let before = snapshot(e.t.path());
    let actions = [
        shell_action("echo x > /etc/hosts"),
        shell_action("rm -rf /"),
        shell_action("sudo ls"),
        shell_action("echo x >> .teff/permissions.toml"),
        shell_action("echo hello > out.txt"),
        shell_action("mkdir build && touch build/x"),
        file_action(ActionKind::Write, Path::new("/etc/passwd")),
        file_action(ActionKind::Delete, &e.home),
        file_action(ActionKind::Write, &e.root.join("new").join("a.txt")),
    ];
    for a in &actions {
        let first = refuse(a, ShellKind::native(), &cx);
        let second = refuse(a, ShellKind::native(), &cx);
        assert_eq!(first, second, "{}", a.display);
    }
    assert_eq!(snapshot(e.t.path()), before);
}

#[test]
fn windows_variables_never_make_a_system_path_look_safe() {
    let e = env();
    let cx = cx(&e, &[]);
    for p in [
        r"%windir%\System32\drivers\etc\hosts",
        r"%WINDIR%\notepad.exe",
        r"%SystemRoot%\System32\x.dll",
        r"%ProgramFiles%\app\x.dll",
        r"%ProgramFiles(x86)%\app\x.dll",
        r"$env:ProgramData\app\x.cfg",
        r"$env:ProgramFiles\x\y.dll",
        r"%SystemDrive%\Windows\x",
        r"%UNSET_VAR%\System32\x",
        "$UNSET_VAR/etc/hosts",
    ] {
        assert!(under_system_root(Path::new(p), &cx).is_some(), "{p}");
    }
    for p in [r"%SystemDrive%\Users\me\x", r"%UNSET_VAR%\notes.txt", "$UNSET_VAR/dev/null", "src/%UNSET_VAR%/etc"] {
        assert_eq!(under_system_root(Path::new(p), &cx), None, "{p}");
    }
    if cfg!(windows) {
        assert_eq!(rule(&shell_action(r"del %windir%\System32\drivers\etc\hosts"), &cx), Some(SYS));
        assert_eq!(rule(&shell_action(r"Set-Content $env:ProgramData\app\y.dll 1"), &cx), Some(SYS));
    }
}

#[cfg(windows)]
#[test]
fn the_system_drive_variable_names_the_drive_root() {
    let e = env();
    let cx = cx(&e, &[]);
    assert!(catastrophic(Path::new(r"%SystemDrive%\"), &cx).is_some());
    assert_eq!(rule(&shell_action(r"rd /s /q %SystemDrive%\"), &cx), Some(CAT));
}
