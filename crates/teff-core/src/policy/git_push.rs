use std::path::Path;

use crate::config;
use crate::git::branch_kind::{BranchKind, classify, head_branch, push_allowed};
use crate::tool::{Action, ActionKind};

use super::parse::ShellKind;
use super::seen::segments;

pub(super) fn refuse(a: &Action, shell: ShellKind, root: &Path, cfg: &config::Git) -> Option<String> {
    if a.kind != ActionKind::Shell {
        return None;
    }
    for segment in segments(a.command.as_deref()?, shell).ok()? {
        if !segment.program.eq_ignore_ascii_case("git") {
            continue;
        }
        let args = &segment.args;
        let mut skip = 0;
        for (i, arg) in args.iter().enumerate() {
            if i < skip {
                continue;
            }
            if matches!(arg.as_str(), "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") {
                skip = i + 2;
            } else if arg == "--" {
                if args.get(i + 1).is_some_and(|s| s == "push")
                    && let Some(reason) = refuse_push(&args[i + 2..], root, cfg)
                {
                    return Some(reason);
                }
                break;
            } else if !arg.starts_with('-') {
                if arg == "push"
                    && let Some(reason) = refuse_push(&args[i + 1..], root, cfg)
                {
                    return Some(reason);
                }
                break;
            }
        }
    }
    None
}

fn reason(reference: &str, kind: &str) -> String {
    format!("push of {reference} refused: workflow.git.push_kinds.{kind} is false; next: ask the user to allow it with /override, or set workflow.git.push_kinds.{kind} to true")
}

/// A tag of this name exists in the repository (loose or packed), found without spawning git.
fn local_tag(root: &Path, name: &str) -> bool {
    let dot_git = root.join(".git");
    let dir = if dot_git.is_dir() {
        dot_git
    } else {
        let Some(link) = std::fs::read_to_string(&dot_git).ok() else { return false };
        let Some(path) = link.trim().strip_prefix("gitdir:") else { return false };
        root.join(path.trim())
    };
    let common = std::fs::read_to_string(dir.join("commondir")).map_or(dir.clone(), |c| dir.join(c.trim()));
    let full = format!("refs/tags/{name}");
    common.join(&full).is_file()
        || std::fs::read_to_string(common.join("packed-refs"))
            .is_ok_and(|p| p.lines().any(|l| l.split_once(' ').is_some_and(|(_, r)| r == full)))
}

fn refuse_ref(reference: &str, root: &Path, cfg: &config::Git) -> Option<String> {
    let reference = reference.strip_prefix('+').unwrap_or(reference);
    let destination = match reference.split_once(':') {
        Some(("", _)) => return None,
        Some((_, destination)) => destination,
        None => reference,
    };
    if destination.starts_with("refs/tags/") || reference.starts_with("refs/tags/") || local_tag(root, destination) {
        return (!cfg.push_kinds.tags).then(|| reason(destination, "tags"));
    }
    let head;
    let branch = if matches!(destination, "" | "HEAD" | "@") {
        head = head_branch(root)?;
        head.as_str()
    } else {
        destination.strip_prefix("refs/heads/").unwrap_or(destination)
    };
    let kind = classify(cfg, branch);
    (!push_allowed(cfg, kind)).then(|| reason(destination, kind.as_str()))
}

fn refuse_push(args: &[String], root: &Path, cfg: &config::Git) -> Option<String> {
    let mut remote = false;
    let mut refspec = false;
    let mut flags = true;
    let mut skip = 0;
    let mut tag = false;
    let mut delete = false;
    for (i, arg) in args.iter().enumerate() {
        if i < skip {
            continue;
        }
        if tag {
            if !cfg.push_kinds.tags {
                return Some(reason(arg, "tags"));
            }
            tag = false;
            continue;
        }
        if flags && arg == "--" {
            flags = false;
            continue;
        }
        if flags && arg.starts_with('-') {
            match arg.as_str() {
                "--tags" | "--follow-tags" => {
                    if !cfg.push_kinds.tags {
                        return Some(reason(arg, "tags"));
                    }
                    refspec |= arg == "--tags";
                }
                "--all" | "--mirror" => {
                    for kind in [BranchKind::Unit, BranchKind::Base, BranchKind::Integ, BranchKind::Main] {
                        if !push_allowed(cfg, kind) {
                            return Some(reason(arg, kind.as_str()));
                        }
                    }
                    refspec = true;
                }
                "--delete" | "-d" => delete = true,
                "--repo" => {
                    remote = true;
                    skip = i + 2;
                }
                "--receive-pack" | "--exec" | "--push-option" | "-o" | "--recurse-submodules" => {
                    skip = i + 2;
                }
                _ => remote |= arg.starts_with("--repo="),
            }
            continue;
        }
        if !remote {
            remote = true;
            continue;
        }
        refspec = true;
        if delete {
            continue;
        }
        if arg == "tag" {
            tag = true;
        } else if let Some(reason) = refuse_ref(arg, root, cfg) {
            return Some(reason);
        }
    }
    if !refspec {
        return head_branch(root).and_then(|branch| refuse_ref(&branch, root, cfg));
    }
    None
}
