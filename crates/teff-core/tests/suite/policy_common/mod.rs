//! Shared setup for policy_* tests.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use teff_core::hooks::HookDecision;
use teff_core::permission::{PermissionRequest, Permissions, Verdict};
use teff_core::policy::Policy;
use teff_core::protocol::{PermissionMode, Role};
use teff_core::session::prepare_in;
use teff_core::tool::{Action, ActionKind};
use teff_store::TeffHome;
use tempfile::TempDir;

pub struct Harness {
    pub tmp: TempDir,
    pub policy: Policy,
    pub root: PathBuf,
    pub outside: PathBuf,
}

impl Harness {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().to_path_buf();
        Self::at(tmp, base)
    }

    /// Root, outside and teff home reached through a link to the temp folder (a symlink on
    /// unix, a junction on Windows), so none of them is in canonical form.
    pub fn linked() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().join("real");
        let link = tmp.path().join("link");
        std::fs::create_dir_all(&real).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        #[cfg(windows)]
        {
            let ok = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(&link)
                .arg(&real)
                .stdout(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            assert!(ok, "mklink /J {} {}", link.display(), real.display());
        }
        Self::at(tmp, link)
    }

    fn at(tmp: TempDir, base: PathBuf) -> Self {
        let root = base.join("proj");
        let outside = base.join("outside");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::create_dir_all(root.join(".teff")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(root.join("inside.txt"), "in").unwrap();
        std::fs::write(outside.join("sib.txt"), "out").unwrap();
        std::fs::write(root.join(".teff").join("sot.toml"), "# sot\n").unwrap();
        let home = TeffHome::at(base.join("home"));
        let prepared = prepare_in(home, &root).unwrap();
        let mut policy = Policy::from_prepared(&prepared);
        policy.set_lists(&[], &[], &[]);
        Harness {
            tmp,
            policy,
            root,
            outside,
        }
    }

    pub fn home(&self) -> PathBuf {
        self.root.parent().unwrap().join("home")
    }

    pub fn inside(&self) -> PathBuf {
        self.root.join("inside.txt")
    }

    pub fn relink_root(&self) -> PathBuf {
        self.tmp.path().join("moved")
    }
}

pub fn input() -> Value {
    json!({})
}

pub fn req<'a>(
    mode: PermissionMode,
    actions: &'a [Action],
    hook: Option<HookDecision>,
    tool: &'a str,
    root: &'a Path,
    input: &'a Value,
) -> PermissionRequest<'a> {
    PermissionRequest {
        tool,
        input,
        actions,
        role: Role::Orchestrator,
        mode,
        root,
        write_set: None,
        hook,
    }
}

pub fn shell(cmd: &str) -> Action {
    let mut a = Action::new(ActionKind::Shell, cmd);
    a.command = Some(cmd.into());
    a
}

pub fn file(kind: ActionKind, path: PathBuf) -> Action {
    let mut a = Action::new(kind, path.display().to_string());
    a.paths = vec![path];
    a
}

pub fn mcp(server: &str, tool: &str) -> Action {
    let mut a = Action::new(ActionKind::Mcp, format!("{server}/{tool}"));
    a.server = Some(server.into());
    a.tool = Some(tool.into());
    a
}

pub async fn check(
    p: &Policy,
    mode: PermissionMode,
    actions: &[Action],
    tool: &str,
    root: &Path,
    input: &Value,
) -> Verdict {
    p.check(&req(mode, actions, None, tool, root, input)).await
}

pub fn is_allow(v: &Verdict) -> bool {
    matches!(v, Verdict::Allow { .. })
}
pub fn is_ask(v: &Verdict) -> bool {
    matches!(v, Verdict::Ask { .. })
}
pub fn is_deny(v: &Verdict) -> bool {
    matches!(v, Verdict::Deny { .. })
}
