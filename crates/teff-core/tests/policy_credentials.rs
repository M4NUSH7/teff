//! The agent guard around the credentials file, the one carve for `modellist.toml`, and the
//! vault's location.
#![allow(unsafe_code)]

#[path = "suite/policy_common/mod.rs"]
mod policy_common;

use std::path::PathBuf;

use policy_common::{Harness, check, file, input, shell};
use teff_core::permission::Verdict;
use teff_core::protocol::PermissionMode;
use teff_core::tool::ActionKind;
use teff_provider::keys::OsVault;
use teff_store::TeffHome;

const MODES: [PermissionMode; 3] = [PermissionMode::Manual, PermissionMode::Auto, PermissionMode::Yolo];
const READ_REASON: &str = "the credentials file is not readable by agents";
const HOME_REASON: &str = "teff home is not writable";

fn deny_reason(v: &Verdict) -> Option<&str> {
    match v {
        Verdict::Deny { reason } => Some(reason),
        _ => None,
    }
}

/// A harness whose teff home holds the four files the guard talks about.
fn with_home_files() -> Harness {
    let h = Harness::new();
    std::fs::create_dir_all(h.home()).unwrap();
    for name in ["credentials.json", "config.toml", "modellist.toml"] {
        std::fs::write(h.home().join(name), "{}\n").unwrap();
    }
    h
}

async fn verdict(h: &Harness, mode: PermissionMode, kind: ActionKind, path: PathBuf, tool: &str) -> Verdict {
    check(&h.policy, mode, &[file(kind, path)], tool, &h.root, &input()).await
}

#[tokio::test]
async fn read_and_search_of_the_credentials_file_are_denied_in_every_mode() {
    let h = with_home_files();
    let targets = [
        (ActionKind::Read, "read", h.home().join("credentials.json")),
        (ActionKind::Search, "grep", h.home().join("credentials.json")),
        (ActionKind::Search, "grep", h.home()),
    ];
    for mode in MODES {
        for (kind, tool, path) in &targets {
            let v = verdict(&h, mode, *kind, path.clone(), tool).await;
            assert_eq!(deny_reason(&v), Some(READ_REASON), "{mode:?} {kind:?} {} -> {v:?}", path.display());
        }
    }
}

#[tokio::test]
async fn a_path_that_resolves_to_the_credentials_file_is_denied() {
    let h = with_home_files();
    let target = h.home().join("credentials.json");
    let link = h.root.join("innocent.txt");
    let made = {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(&target, &link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, &link).is_ok()
        }
    };
    let dotted = h.home().join("sub").join("..").join("credentials.json");
    let mut paths = vec![dotted];
    if made {
        paths.push(link);
    }
    for mode in MODES {
        for path in &paths {
            let v = verdict(&h, mode, ActionKind::Read, path.clone(), "read").await;
            assert_eq!(deny_reason(&v), Some(READ_REASON), "{mode:?} {} -> {v:?}", path.display());
        }
    }
}

#[tokio::test]
async fn other_reads_are_not_denied_by_the_guard() {
    let h = with_home_files();
    let others = [
        (ActionKind::Read, "read", h.home().join("config.toml")),
        (ActionKind::Read, "read", h.home().join("modellist.toml")),
        (ActionKind::Read, "read", h.home()),
        (ActionKind::Read, "read", h.inside()),
        (ActionKind::Search, "grep", h.home().join("cache")),
        (ActionKind::Search, "grep", h.root.clone()),
    ];
    for mode in MODES {
        for (kind, tool, path) in &others {
            let v = verdict(&h, mode, *kind, path.clone(), tool).await;
            assert_ne!(deny_reason(&v), Some(READ_REASON), "{mode:?} {kind:?} {} -> {v:?}", path.display());
        }
    }
    let v = verdict(&h, PermissionMode::Yolo, ActionKind::Read, h.inside(), "read").await;
    assert!(matches!(v, Verdict::Allow { .. }), "{v:?}");
}

#[tokio::test]
async fn only_modellist_is_carved_from_the_teff_home_write_rule() {
    let h = with_home_files();
    let home = h.home();
    let refused = [
        home.join("config.toml"),
        home.join("credentials.json"),
        home.join("permissions"),
        home.join("modellist.toml.bak"),
        home.join("modellist.toml").join("x"),
        home.join("sub").join("..").join("config.toml"),
    ];
    for mode in MODES {
        for kind in [ActionKind::Write, ActionKind::Delete] {
            for path in &refused {
                let v = verdict(&h, mode, kind, path.clone(), "write").await;
                assert_eq!(deny_reason(&v), Some(HOME_REASON), "{mode:?} {kind:?} {} -> {v:?}", path.display());
            }
            let v = verdict(&h, mode, kind, home.join("modellist.toml"), "write").await;
            assert_ne!(deny_reason(&v), Some(HOME_REASON), "{mode:?} {kind:?} modellist.toml -> {v:?}");
        }
    }
}

#[tokio::test]
async fn a_link_named_modellist_does_not_carve_what_it_points_at() {
    let h = with_home_files();
    let link = h.home().join("modellist-link.toml");
    let target = h.home().join("config.toml");
    let made = {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(&target, &link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, &link).is_ok()
        }
    };
    if !made {
        return;
    }
    // The link sits where modellist.toml is expected: replace the file by it.
    std::fs::remove_file(h.home().join("modellist.toml")).unwrap();
    std::fs::rename(&link, h.home().join("modellist.toml")).unwrap();
    for mode in MODES {
        let v = verdict(&h, mode, ActionKind::Write, h.home().join("modellist.toml"), "write").await;
        assert_eq!(deny_reason(&v), Some(HOME_REASON), "{mode:?} -> {v:?}");
    }
}

#[test]
fn the_vault_file_is_the_credentials_path_of_teff_home_and_follows_teff_home() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: no other test in this binary reads or writes TEFF_HOME.
    let before = std::env::var_os("TEFF_HOME");
    unsafe { std::env::set_var("TEFF_HOME", dir.path()) };
    let vault = OsVault::default_location();
    let home = TeffHome::resolve().unwrap();
    match before {
        Some(v) => unsafe { std::env::set_var("TEFF_HOME", v) },
        None => unsafe { std::env::remove_var("TEFF_HOME") },
    }
    assert_eq!(vault.file(), home.credentials_json());
    assert_eq!(vault.file(), dir.path().join("credentials.json"));
}

#[tokio::test]
async fn a_search_rooted_at_an_ancestor_of_the_credentials_file_is_denied_in_every_mode() {
    let h = with_home_files();
    let ancestors = [h.tmp.path().to_path_buf(), h.home().parent().unwrap().to_path_buf()];
    for mode in MODES {
        for path in &ancestors {
            let v = verdict(&h, mode, ActionKind::Search, path.clone(), "grep").await;
            assert_eq!(deny_reason(&v), Some(READ_REASON), "{mode:?} {} -> {v:?}", path.display());
        }
    }
}

#[tokio::test]
async fn a_shell_command_naming_the_credentials_file_is_never_allowed() {
    let h = with_home_files();
    let literal = h.home().join("credentials.json").display().to_string();
    let mut commands = vec![
        format!("cat {literal}"),
        "cat $HOME/home/credentials.json".to_string(),
        "cat ~/home/credentials.json".to_string(),
    ];
    // the Windows spellings only name the file on Windows; elsewhere they are not a path to it
    if cfg!(windows) {
        commands.push(r"type %USERPROFILE%\home\credentials.json".to_string());
        commands.push(r"Get-Content $env:USERPROFILE\home\credentials.json".to_string());
    }
    for mode in MODES {
        for cmd in &commands {
            let v = check(&h.policy, mode, &[shell(cmd)], "shell", &h.root, &input()).await;
            assert!(!matches!(v, Verdict::Allow { .. }), "{mode:?} {cmd} -> {v:?}");
        }
    }
    let v = check(&h.policy, PermissionMode::Yolo, &[shell("cat inside.txt")], "shell", &h.root, &input()).await;
    assert!(matches!(v, Verdict::Allow { .. }), "an ordinary read still goes: {v:?}");
}
