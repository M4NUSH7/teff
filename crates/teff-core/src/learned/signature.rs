//! Exact and general signatures of an action; only learnable classes get one.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::policy::paths::{is_inside, looks_like_path, rel_path, resolve};
use crate::policy::{Class, PathCx, Segment, ShellKind, classify_command, seen_segments};
use crate::tool::{Action, ActionKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Learnable {
    ShellSafe,
    WriteIn,
    DeleteIn,
    ReadOut,
}

impl Learnable {
    pub fn as_str(self) -> &'static str {
        match self {
            Learnable::ShellSafe => "shell_safe",
            Learnable::WriteIn => "write_in",
            Learnable::DeleteIn => "delete_in",
            Learnable::ReadOut => "read_out",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub exact: String,
    pub general: Option<String>,
    pub class: Learnable,
}

/// Subcommands that may be generalised per program; an empty list means the program has none.
fn general_ok(program: &str) -> Option<&'static [&'static str]> {
    let list: &'static [&'static str] = match program {
        "cargo" => &["build", "check", "test", "clippy", "fmt", "doc", "bench", "tree", "metadata"],
        "npm" | "pnpm" | "yarn" => &["test", "lint", "build", "typecheck"],
        "go" => &["build", "test", "vet", "fmt"],
        "ruff" => &["check", "format"],
        "git" => &["status", "diff", "log", "show", "add", "commit"],
        "pytest" | "tsc" | "rustfmt" => &[],
        _ => return None,
    };
    Some(list)
}

// [SOT:perm:learn-signature] The signature of a learnable action, or None for anything else.
pub fn signature_of(a: &Action, tool: &str, shell: ShellKind, cx: &PathCx<'_>) -> Option<Signature> {
    if a.ask.is_some() {
        return None;
    }
    match a.kind {
        ActionKind::Shell => shell_signature(a.command.as_deref()?, shell, cx),
        ActionKind::Write => {
            let verb = match tool.to_ascii_lowercase().as_str() {
                "write" => "write",
                "edit" => "edit",
                _ => return None,
            };
            let rels = inside_rels(&a.paths, cx.root)?;
            Some(Signature {
                exact: format!("{verb}: {}", rels.join(", ")),
                general: None,
                class: Learnable::WriteIn,
            })
        }
        ActionKind::Delete => {
            let rels = inside_rels(&a.paths, cx.root)?;
            Some(Signature {
                exact: format!("delete: {}", rels.join(", ")),
                general: None,
                class: Learnable::DeleteIn,
            })
        }
        ActionKind::Read => {
            if a.paths.is_empty() {
                return None;
            }
            let abs: Vec<PathBuf> = a.paths.iter().map(|p| resolve(p, cx.root)).collect();
            if abs.iter().all(|p| is_inside(p, cx.root)) {
                return None;
            }
            let mut names: Vec<String> =
                abs.iter().map(|p| p.to_string_lossy().replace('\\', "/")).collect();
            names.sort();
            names.dedup();
            Some(Signature {
                exact: format!("read: {}", names.join(", ")),
                general: None,
                class: Learnable::ReadOut,
            })
        }
        ActionKind::Search
        | ActionKind::Mcp
        | ActionKind::Repo
        | ActionKind::Ci
        | ActionKind::Other
        | ActionKind::Internal => None,
    }
}

/// Sorted project-relative paths, or None when there are none or one is outside the project.
fn inside_rels(paths: &[PathBuf], root: &Path) -> Option<Vec<String>> {
    if paths.is_empty() {
        return None;
    }
    let mut rels = Vec::with_capacity(paths.len());
    for p in paths {
        rels.push(rel_path(p, root)?);
    }
    rels.sort();
    rels.dedup();
    Some(rels)
}

fn shell_signature(cmd: &str, shell: ShellKind, cx: &PathCx<'_>) -> Option<Signature> {
    let mut write = false;
    let mut delete = false;
    let classes = classify_command(cmd, shell, cx);
    if classes.is_empty() {
        return None;
    }
    for c in &classes {
        match c {
            Class::ShellSafe => {}
            Class::WriteIn => write = true,
            Class::DeleteIn => delete = true,
            _ => return None,
        }
    }
    let segs = seen_segments(cmd, shell).ok()?;
    // A single command inside wrappers is learned as the command it runs, so `git status` also covers `rtk git status`.
    let line = match segs.as_slice() {
        [one] if one.redir_writes.is_empty() && !one.unknown && one.raw != cmd.trim() => one.raw.as_str(),
        _ => cmd,
    };
    let exact = format!("shell: {}", normalise(line, shell));
    if delete {
        return Some(Signature { exact, general: None, class: Learnable::DeleteIn });
    }
    let git_write = segs.iter().any(|s| {
        s.program == "git" && s.args.first().is_some_and(|a| a == "add" || a == "commit")
    });
    let class = if write || git_write { Learnable::WriteIn } else { Learnable::ShellSafe };
    Some(Signature { exact, general: general_of(&segs, cx), class })
}

/// Whitespace runs outside quotes collapse to one space, or one newline when the run has one.
fn normalise(cmd: &str, shell: ShellKind) -> String {
    let escape = if shell == ShellKind::Posix { '\\' } else { '`' };
    let mut out = String::with_capacity(cmd.len());
    let mut quote: Option<char> = None;
    let mut run: Option<bool> = None;
    let mut chars = cmd.chars();
    while let Some(c) = chars.next() {
        if quote.is_none() && c.is_whitespace() {
            let nl = c == '\n' || c == '\r';
            run = Some(run.unwrap_or(false) || nl);
            continue;
        }
        if let Some(nl) = run.take()
            && !out.is_empty()
        {
            out.push(if nl { '\n' } else { ' ' });
        }
        out.push(c);
        match quote {
            Some(q) if c == q => quote = None,
            Some('"') if c == escape => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if c == escape => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            None => {}
        }
    }
    out
}

fn general_of(segs: &[Segment], cx: &PathCx<'_>) -> Option<String> {
    let mut parts = Vec::with_capacity(segs.len());
    for s in segs {
        parts.push(general_segment(s, cx)?);
    }
    Some(parts.join(" && "))
}

/// `Some(true)` for a path inside the project, `Some(false)` for a non-path, `None` outside.
fn path_state(word: &str, cx: &PathCx<'_>) -> Option<bool> {
    if !looks_like_path(word) {
        return Some(false);
    }
    if is_inside(&resolve(Path::new(word), cx.root), cx.root) { Some(true) } else { None }
}

fn general_segment(seg: &Segment, cx: &PathCx<'_>) -> Option<String> {
    if !seg.redir_writes.is_empty() {
        return None;
    }
    let prog = seg.program.as_str();
    let subs = general_ok(prog)?;
    let (sub, rest) = if subs.is_empty() {
        (None, &seg.args[..])
    } else {
        let first = seg.args.first()?;
        if !subs.contains(&first.as_str()) {
            return None;
        }
        (Some(first.as_str()), &seg.args[1..])
    };
    let is_commit = prog == "git" && sub == Some("commit");
    let mut flags: BTreeSet<String> = BTreeSet::new();
    let mut paths_in = false;
    let mut after_dashes = false;
    let mut skip_message = false;
    for a in rest {
        if skip_message {
            skip_message = false;
            continue;
        }
        if after_dashes || a == "-" || !a.starts_with('-') {
            paths_in |= path_state(a, cx)?;
            continue;
        }
        if a == "--" {
            after_dashes = true;
            continue;
        }
        let (name, value) = match a.split_once('=') {
            Some((n, v)) => (n, Some(v)),
            None => (a.as_str(), None),
        };
        if is_commit && !name.starts_with("--") {
            if name.starts_with("-m") {
                flags.insert("-m".to_string());
                skip_message = name == "-m" && value.is_none();
                continue;
            }
            if name.len() > 2 && name.ends_with('m') && value.is_none() {
                flags.insert(name.to_string());
                skip_message = true;
                continue;
            }
        }
        if is_commit && name == "--message" {
            flags.insert(name.to_string());
            skip_message = value.is_none();
            continue;
        }
        flags.insert(name.to_string());
        if let Some(v) = value {
            paths_in |= path_state(v, cx)?;
        }
    }
    let mut out = String::from(prog);
    if let Some(s) = sub {
        out.push(' ');
        out.push_str(s);
    }
    if !flags.is_empty() {
        out.push(' ');
        out.push_str(&flags.into_iter().collect::<Vec<_>>().join(","));
    }
    out.push_str(if paths_in { " paths=in" } else { " paths=none" });
    Some(out)
}
