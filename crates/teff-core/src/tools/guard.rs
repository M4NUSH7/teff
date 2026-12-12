//! The hard path guard (plan section 27): paths no write tool touches in any mode, and the
//! runtime write lease of a read-only-brief agent. Both run in `actions`, before any
//! permission check.

use std::path::{Component, Path, PathBuf};

use crate::tool::{Action, ActionError, ActionKind, ToolCx};

/// Normalised components: `..` and `.` folded, verbatim prefixes unified, and, on Windows,
/// case folded with trailing dots and spaces removed (the OS ignores them).
fn parts(path: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for c in path.components() {
        match c {
            Component::Prefix(p) => {
                let s = p.as_os_str().to_string_lossy().into_owned();
                let s = s.strip_prefix(r"\\?\").unwrap_or(&s).to_string();
                out.push(fold(&s));
            }
            Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                // Never pop a drive or share prefix.
                if out.last().is_some_and(|l| !(cfg!(windows) && l.ends_with(':'))) {
                    out.pop();
                }
            }
            Component::Normal(s) => out.push(fold(&s.to_string_lossy())),
        }
    }
    out
}

fn fold(s: &str) -> String {
    if cfg!(windows) {
        let t = s.trim_end_matches(['.', ' ']);
        let t = if t.is_empty() { s } else { t };
        t.to_lowercase()
    } else {
        s.to_string()
    }
}

fn is_under(path: &[String], base: &[String]) -> bool {
    !base.is_empty() && path.len() >= base.len() && path[..base.len()] == *base
}

/// The git directories a `.git` file points to (a worktree or submodule checkout) and their
/// shared common directory.
fn linked_git_dirs(root: &Path) -> Vec<PathBuf> {
    let dot_git = root.join(".git");
    if !dot_git.is_file() {
        return Vec::new();
    }
    let Ok(text) = std::fs::read_to_string(&dot_git) else {
        return Vec::new();
    };
    let Some(target) = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("gitdir:"))
        .map(str::trim)
        .filter(|t| !t.is_empty())
    else {
        return Vec::new();
    };
    let mut dirs = vec![root.join(target)];
    if let Ok(common) = std::fs::read_to_string(dirs[0].join("commondir")) {
        let common = common.trim();
        if !common.is_empty() {
            dirs.push(dirs[0].join(common));
        }
    }
    dirs
}

/// Refuses a write under `<root>/.git/` (or the git directory a `.git` file names), under the
/// teff home, or to `<root>/.teff/sot.toml`.
pub fn check_hard(cx: &ToolCx, home_root: &Path, abs: &Path) -> Result<(), ActionError> {
    let target = parts(abs);
    let root = &cx.root;
    // A unit's worktree has its own `.git` file; the project's stays off limits too.
    let mut roots = vec![root.clone()];
    roots.extend(cx.unit_root());
    for root in &roots {
        if is_under(&target, &parts(&root.join(".git"))) {
            return Err(refused("the .git folder is off limits; next: use the git tool or ask the user to run the git command"));
        }
        for dir in linked_git_dirs(root) {
            if is_under(&target, &parts(&dir)) {
                return Err(refused("the .git folder is off limits; next: use the git tool or ask the user to run the git command"));
            }
        }
    }
    let mut homes = vec![parts(home_root)];
    if let Ok(canon) = std::fs::canonicalize(home_root) {
        homes.push(parts(Path::new(&teff_store::project::strip_verbatim(
            &canon.to_string_lossy(),
        ))));
    }
    // The default worktree folder lies in teff's home: the unit's own worktree is the one place there a write may go.
    let in_unit = cx.unit_root().is_some_and(|unit| is_under(&target, &parts(&unit)));
    if !in_unit && homes.iter().any(|h| is_under(&target, h)) {
        return Err(refused("teff's own folder is off limits; next: ask the user to change it"));
    }
    if roots.iter().any(|r| target == parts(&r.join(".teff").join("sot.toml"))) {
        return Err(refused(".teff/sot.toml is off limits; next: use the sot tools to propose a change"));
    }
    Ok(())
}

fn refused(reason: &str) -> ActionError {
    ActionError::Refused {
        reason: reason.to_string(),
    }
}

/// At most five globs, then `...`.
fn glob_list(globs: &[String]) -> String {
    let mut out: Vec<&str> = globs.iter().take(5).map(String::as_str).collect();
    if globs.len() > 5 {
        out.push("...");
    }
    out.join(", ")
}

/// A write outside the agent's `write` globs or its `write_set` is refused (plan section 11).
/// The globs are checked first. A lease refusal carries `outside write_set:` (the deviation gate
/// can widen it); a glob refusal carries `outside agent write globs:` (no approval can).
pub fn check_lease(cx: &ToolCx, abs: &Path) -> Result<(), ActionError> {
    if let Some(access) = &cx.access
        && !access.write_open()
        && !cx.rel(abs).is_some_and(|rel| access.allows_write(&rel))
    {
        let step = if access.write.is_empty() {
            "return what you found to the lead, this agent has no write access".to_string()
        } else {
            format!("write inside {}, or return what you found to the lead", glob_list(&access.write))
        };
        return Err(refused(&format!(
            "outside agent write globs: {} (not in this agent's write globs); next: {step}",
            abs.display()
        )));
    }
    let Some(set) = &cx.write_set else {
        return Ok(());
    };
    match cx.rel(abs) {
        Some(rel) if set.allows(&rel) => Ok(()),
        _ => Err(refused(&format!(
            "outside write_set: {}; next: ask the lead to add the path to the plan",
            abs.display()
        ))),
    }
}

/// An agent working in a unit worktree writes inside it only (`git.isolation = "worktree"`).
pub fn check_unit(cx: &ToolCx, abs: &Path) -> Result<(), ActionError> {
    let Some(unit) = cx.unit_root() else {
        return Ok(());
    };
    if is_under(&parts(abs), &parts(&unit)) {
        Ok(())
    } else {
        Err(refused(&format!(
            "outside the unit worktree {}: {}; next: write inside {}",
            unit.display(),
            abs.display(),
            unit.display()
        )))
    }
}

/// The hard guard, the unit worktree and the lease, in order.
pub fn check_write(cx: &ToolCx, home_root: &Path, abs: &Path) -> Result<(), ActionError> {
    check_hard(cx, home_root, abs)?;
    check_unit(cx, abs)?;
    check_lease(cx, abs)
}

/// A read or a search outside the agent's `read` globs is refused. A search folder passes when
/// a glob could match beneath it; the search then keeps only the hits whose file `allows_read`.
pub fn check_read(cx: &ToolCx, abs: &Path, folder: bool) -> Result<(), ActionError> {
    let Some(access) = &cx.access else {
        return Ok(());
    };
    if access.read_open() {
        return Ok(());
    }
    let ok = cx.rel(abs).is_some_and(|rel| access.allows_read(&rel) || (folder && access.reads_beneath(&rel)));
    if ok {
        Ok(())
    } else {
        Err(refused(&format!(
            "outside read: {} (not in this agent's read globs); next: read inside {}, or ask the lead",
            abs.display(),
            glob_list(&access.read)
        )))
    }
}

/// The read guard over a call's actions, before the contract check and the permission check.
pub fn check_actions(cx: &ToolCx, actions: &[Action]) -> Result<(), ActionError> {
    for action in actions {
        let folder = match action.kind {
            ActionKind::Read => false,
            ActionKind::Search => true,
            _ => continue,
        };
        for path in &action.paths {
            check_read(cx, path, folder)?;
        }
    }
    Ok(())
}
