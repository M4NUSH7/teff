use std::path::{Path, PathBuf};

use crate::config;
use crate::git::branch_kind::head_branch;
use crate::tool::{Action, ActionKind};

use super::parse::ShellKind;
use super::seen::segments;

const GUARDED: [&str; 6] = ["commit", "merge", "cherry-pick", "revert", "am", "pull"];

// [SOT:git:protect-default] agent commits are refused while the default branch is checked out
pub(super) fn refuse(a: &Action, shell: ShellKind, root: &Path, cfg: &config::Git) -> Option<String> {
    if !cfg.protect_default || a.kind != ActionKind::Shell {
        return None;
    }
    let mut switched = false;
    for segment in segments(a.command.as_deref()?, shell).ok()? {
        let program = segment.program.to_ascii_lowercase();
        if program != "git" && program != "git.exe" {
            continue;
        }
        let Some((dir, sub, rest)) = invocation(&segment.args, root) else {
            continue;
        };
        if matches!(sub, "switch" | "checkout") {
            let target = rest.iter().find(|arg| !arg.starts_with('-'));
            switched |= target.is_some_and(|arg| *arg == cfg.base);
        } else if GUARDED.contains(&sub) && (switched || repo_head(&dir).as_deref() == Some(cfg.base.as_str())) {
            return Some(format!(
                "commit on the default branch {} is refused (workflow.git.protect_default); next: create a branch with git switch -c <name>, commit there",
                cfg.base
            ));
        }
    }
    None
}

/// The directory (after `-C`), the subcommand and the arguments after it.
fn invocation<'a>(args: &'a [String], root: &Path) -> Option<(PathBuf, &'a str, &'a [String])> {
    let mut dir = root.to_path_buf();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-C" => {
                dir = dir.join(args.get(i + 1)?);
                i += 2;
            }
            "-c" | "--git-dir" | "--work-tree" | "--namespace" => i += 2,
            "--" => return args.get(i + 1).map(|sub| (dir, sub.as_str(), &args[i + 2..])),
            flag if flag.starts_with('-') => i += 1,
            sub => return Some((dir, sub, &args[i + 1..])),
        }
    }
    None
}

/// The branch checked out in the repository that contains `dir`.
fn repo_head(dir: &Path) -> Option<String> {
    head_branch(dir.ancestors().find(|p| p.join(".git").exists())?)
}
