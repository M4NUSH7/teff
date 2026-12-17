//! Action classes and the mode table of plan 27.1.

use std::path::{Path, PathBuf};

use crate::protocol::PermissionMode;
use crate::tool::{Action, ActionKind};

use super::parse::{Segment, ShellKind};
use super::paths::{self, looks_like_path, resolve};
use super::seen;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Class {
    ReadIn,
    ReadOut,
    WriteIn,
    WriteOut,
    ShellSafe,
    DeleteIn,
    DeleteOut,
    GitDestructive,
    External,
    Mcp { server: String, tool: String },
    Unknown,
}

impl Class {
    pub fn name(&self) -> &'static str {
        match self {
            Class::ReadIn => "ReadIn",
            Class::ReadOut => "ReadOut",
            Class::WriteIn => "WriteIn",
            Class::WriteOut => "WriteOut",
            Class::ShellSafe => "ShellSafe",
            Class::DeleteIn => "DeleteIn",
            Class::DeleteOut => "DeleteOut",
            Class::GitDestructive => "GitDestructive",
            Class::External => "External",
            Class::Mcp { .. } => "Mcp",
            Class::Unknown => "Unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cell {
    Allow,
    Ask,
    Never,
}

pub fn cell(class: &Class, mode: PermissionMode) -> Cell {
    match class {
        Class::ReadIn => Cell::Allow,
        Class::WriteIn | Class::ShellSafe => match mode {
            PermissionMode::Manual => Cell::Ask,
            PermissionMode::Auto | PermissionMode::Yolo => Cell::Allow,
        },
        Class::DeleteIn => match mode {
            PermissionMode::Yolo => Cell::Allow,
            _ => Cell::Ask,
        },
        Class::ReadOut | Class::WriteOut | Class::Unknown | Class::External => Cell::Ask,
        Class::DeleteOut | Class::GitDestructive => match mode {
            PermissionMode::Yolo => Cell::Never,
            _ => Cell::Ask,
        },
        Class::Mcp { .. } => match mode {
            PermissionMode::Yolo => Cell::Allow,
            _ => Cell::Ask,
        },
    }
}

pub fn git_push_cell(policy: &str) -> Cell {
    match policy {
        "auto" => Cell::Allow,
        "never" => Cell::Never,
        _ => Cell::Ask,
    }
}

pub fn stricter(a: Cell, b: Cell) -> Cell {
    a.max(b)
}

pub struct PathCx<'a> {
    pub root: &'a Path,
    pub home: &'a Path,
}

pub fn classify_action(action: &Action, shell: ShellKind, cx: &PathCx<'_>) -> Vec<Class> {
    match action.kind {
        ActionKind::Read | ActionKind::Search => vec![file_class(&action.paths, cx, true)],
        ActionKind::Write => vec![file_class(&action.paths, cx, false)],
        ActionKind::Delete => vec![delete_class(&action.paths, cx)],
        ActionKind::Shell => {
            let Some(cmd) = action.command.as_deref() else {
                return vec![Class::Unknown];
            };
            // The command that runs and the one the model wrote are both judged.
            let mut out = classify_command(cmd, shell, cx);
            if let Some(source) = action.source_command.as_deref().filter(|s| *s != cmd) {
                out.extend(classify_command(source, shell, cx));
            }
            dedup(out)
        }
        ActionKind::Mcp => {
            let server = action.server.clone().unwrap_or_default();
            let tool = action.tool.clone().unwrap_or_default();
            vec![Class::Mcp { server, tool }]
        }
        ActionKind::Repo | ActionKind::Ci => vec![Class::External],
        ActionKind::Other => vec![Class::Unknown],
        ActionKind::Internal => vec![Class::ReadIn],
    }
}

// [SOT:policy:spawn-write-in] the `spawn` tool's Other action is WriteIn when every write_set path is inside the project, else WriteOut; any other Other stays Unknown.
pub fn classify_for_tool(action: &Action, tool: &str, shell: ShellKind, cx: &PathCx<'_>) -> Vec<Class> {
    if tool == "spawn" && matches!(action.kind, ActionKind::Other) {
        return vec![file_class(&action.paths, cx, false)];
    }
    classify_action(action, shell, cx)
}

pub fn classify_command(command: &str, shell: ShellKind, cx: &PathCx<'_>) -> Vec<Class> {
    match seen::judged_segments(command, shell) {
        Err(_) => vec![Class::Unknown],
        Ok(segs) => {
            let mut out = Vec::new();
            for s in &segs {
                out.extend(classify_segment(s, cx));
            }
            if out.is_empty() {
                out.push(Class::Unknown);
            }
            dedup(out)
        }
    }
}

pub fn classify_segment(seg: &Segment, cx: &PathCx<'_>) -> Vec<Class> {
    let mut out = Vec::new();
    if seg.unknown {
        out.push(Class::Unknown);
    }
    let prog = seg.program.as_str();
    let lower = prog.to_ascii_lowercase();
    if matches!(lower.as_str(), "eval" | "invoke-expression") {
        out.push(Class::Unknown);
    }
    for p in &seg.redir_writes {
        out.push(write_class(Path::new(p), cx));
    }
    if prog.is_empty() && out.is_empty() {
        return vec![Class::Unknown];
    }
    if prog.is_empty() {
        return dedup(out);
    }

    if is_inline(&lower, &seg.args)
        && let Some(c) = inline_outside(&seg.args, cx)
    {
        out.push(c);
    }

    if deleting(&lower, &seg.args) {
        let paths = delete_paths(seg, cx);
        out.push(delete_class(&paths, cx));
    }
    if git_destructive(&lower, &seg.args) {
        out.push(Class::GitDestructive);
    }
    if external(&lower, &seg.args) {
        out.push(Class::External);
    }
    // [SOT:creds:agent-guard] a command that names the credentials file is never ShellSafe: it asks in every mode.
    if paths::names_credentials(&seg.raw, cx.root, cx.home)
        || seg.args.iter().any(|a| paths::names_credentials(a, cx.root, cx.home))
    {
        out.push(Class::ReadOut);
    }

    if out.is_empty() {
        if let Some(c) = path_args_outside(seg, cx) {
            out.push(c);
        } else {
            out.push(Class::ShellSafe);
        }
    }
    dedup(out)
}

pub fn known_program(program: &str) -> bool {
    matches!(
        program.to_ascii_lowercase().as_str(),
        "git"
            | "cargo"
            | "rustc"
            | "npm"
            | "pnpm"
            | "yarn"
            | "node"
            | "python"
            | "python3"
            | "pytest"
            | "go"
            | "ls"
            | "dir"
            | "cat"
            | "type"
            | "head"
            | "tail"
            | "rg"
            | "grep"
            | "find"
            | "wc"
            | "echo"
            | "pwd"
            | "get-childitem"
            | "get-content"
            | "select-string"
            | "get-location"
            | "test-path"
            | "where"
            | "which"
            | "rtk"
    )
}

fn file_class(paths: &[PathBuf], cx: &PathCx<'_>, read: bool) -> Class {
    if paths.iter().any(|p| !paths::is_inside(&resolve(p, cx.root), cx.root)) {
        if read { Class::ReadOut } else { Class::WriteOut }
    } else if read {
        Class::ReadIn
    } else {
        Class::WriteIn
    }
}

fn write_class(path: &Path, cx: &PathCx<'_>) -> Class {
    if paths::is_inside(&resolve(path, cx.root), cx.root) {
        Class::WriteIn
    } else {
        Class::WriteOut
    }
}

fn delete_class(paths: &[PathBuf], cx: &PathCx<'_>) -> Class {
    if paths.is_empty() {
        return Class::DeleteIn;
    }
    if paths.iter().any(|p| !paths::is_inside(&resolve(p, cx.root), cx.root)) {
        Class::DeleteOut
    } else {
        Class::DeleteIn
    }
}

fn delete_paths(seg: &Segment, cx: &PathCx<'_>) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = seg
        .args
        .iter()
        .filter(|a| !a.starts_with('-') && looks_like_path(a))
        .map(|a| resolve(Path::new(a), cx.root))
        .collect();
    if paths.is_empty() {
        paths.push(cx.root.to_path_buf());
    }
    if matches!(seg.program.as_str(), "mv" | "move-item")
        && let Some(src) = seg.args.iter().find(|a| !a.starts_with('-'))
    {
        return vec![resolve(Path::new(src), cx.root)];
    }
    paths
}

/// Programs `deleting` judges by name, whatever their arguments.
pub fn deleting_by_name(prog: &str) -> bool {
    matches!(
        prog.to_ascii_lowercase().as_str(),
        "rm" | "rmdir" | "unlink" | "shred" | "del" | "rd" | "remove-item" | "clear-content" | "truncate" | "mv" | "move-item"
    )
}

fn deleting(prog: &str, args: &[String]) -> bool {
    match prog {
        "rm" | "rmdir" | "unlink" | "shred" | "del" | "rd" | "remove-item" | "clear-content"
        | "truncate" => true,
        "find" => args.iter().any(|a| a == "-delete")
            || args.windows(2).any(|w| w[0] == "-exec" && matches!(w[1].as_str(), "rm" | "rmdir")),
        "git" => git_deleting(args),
        "cargo" => args.first().is_some_and(|a| a == "clean"),
        "mv" | "move-item" => true,
        _ => false,
    }
}

fn git_deleting(args: &[String]) -> bool {
    let sub = git_sub(args);
    match sub.as_deref() {
        Some("clean") => true,
        Some("stash") => args.iter().any(|a| a == "drop" || a == "clear"),
        Some("restore") => !args.iter().any(|a| a == "--staged")
            || args.iter().any(|a| a == "--worktree"),
        Some("checkout") => args.iter().any(|a| a == "--"),
        Some("reset") => args.iter().any(|a| a == "--hard"),
        _ => false,
    }
}

fn git_destructive(prog: &str, args: &[String]) -> bool {
    if prog != "git" {
        return false;
    }
    let sub = git_sub(args);
    match sub.as_deref() {
        Some("branch") => args.iter().any(|a| matches!(a.as_str(), "-d" | "-D" | "--delete")),
        Some("push") => {
            args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "--force" | "-f" | "--force-with-lease" | "--delete"
                ) || a.starts_with(':')
                    || a.contains(":") && a.split_once(':').is_some_and(|(l, r)| !l.is_empty() && r.is_empty() || l.is_empty())
            })
        }
        Some("rebase") => true,
        Some("commit") => args.iter().any(|a| a == "--amend"),
        Some("reset") => {
            let hard_or_keep = args.iter().any(|a| a == "--hard" || a == "--keep");
            let other = args.iter().any(|a| !a.starts_with('-') && git_sub(args).as_deref() != Some(a) && looks_like_commit(a));
            hard_or_keep && other
        }
        Some("filter-branch") | Some("filter-repo") => true,
        Some("update-ref") => args.iter().any(|a| a == "-d"),
        Some("reflog") => args.iter().any(|a| a == "expire"),
        Some("gc") => args.iter().any(|a| a == "--prune=now"),
        _ => false,
    }
}

/// What a destructive git command does, by subcommand, for the refusal text.
pub fn git_destructive_label(command: &str, shell: ShellKind) -> &'static str {
    let Ok(segs) = seen::segments(command, shell) else {
        return "history rewrite";
    };
    let hit = segs
        .iter()
        .find(|s| s.program.eq_ignore_ascii_case("git") && git_destructive("git", &s.args));
    let Some(seg) = hit else {
        return "history rewrite";
    };
    match git_sub(&seg.args).as_deref() {
        Some("branch" | "update-ref") => "branch deletion",
        Some("push") => {
            if seg.args.iter().any(|a| a == "--delete" || a.starts_with(':')) {
                "branch deletion"
            } else {
                "force push"
            }
        }
        _ => "history rewrite",
    }
}

fn looks_like_commit(a: &str) -> bool {
    a != "reset" && !a.starts_with('-')
}

fn external(prog: &str, args: &[String]) -> bool {
    match prog {
        "git" => git_sub(args).as_deref() == Some("push") && !git_destructive("git", args),
        "cargo" => args.first().is_some_and(|a| a == "publish"),
        "npm" | "pnpm" | "yarn" => args.first().is_some_and(|a| a == "publish"),
        "twine" => args.first().is_some_and(|a| a == "upload"),
        "gh" => !gh_safe(args),
        "curl" | "wget" | "invoke-webrequest" | "invoke-restmethod" => http_mutating(args),
        "scp" | "ssh" => true,
        "rsync" => args.iter().any(|a| a.contains(':')),
        _ => false,
    }
}

fn gh_safe(args: &[String]) -> bool {
    let joined: Vec<&str> = args.iter().map(String::as_str).filter(|a| !a.starts_with('-')).collect();
    matches!(
        joined.as_slice(),
        ["auth", "status", ..]
            | ["pr", "view", ..]
            | ["pr", "list", ..]
            | ["issue", "view", ..]
            | ["issue", "list", ..]
    )
}

fn http_mutating(args: &[String]) -> bool {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if matches!(
            a,
            "-d" | "--data"
                | "--data-raw"
                | "--data-binary"
                | "--data-urlencode"
                | "-F"
                | "-T"
                | "-Body"
                | "-InFile"
                | "--post-data"
                | "--post-file"
                | "--body"
        ) || a.starts_with("--data")
            || a.starts_with("--post-data")
            || a.starts_with("--post-file")
        {
            return true;
        }
        if matches!(a, "-X" | "--request" | "-Method")
            && let Some(m) = args.get(i + 1)
            && !m.eq_ignore_ascii_case("GET")
            && !m.eq_ignore_ascii_case("HEAD")
        {
            return true;
        }
        if let Some(m) = a.strip_prefix("-X")
            && !m.is_empty()
            && !m.eq_ignore_ascii_case("GET")
            && !m.eq_ignore_ascii_case("HEAD")
        {
            return true;
        }
        i += 1;
    }
    false
}

fn is_inline(prog: &str, args: &[String]) -> bool {
    if matches!(
        prog,
        "python" | "python3" | "node" | "deno" | "ruby" | "perl" | "bash" | "sh" | "zsh"
            | "powershell" | "pwsh" | "cmd"
    ) {
        return args.iter().any(|a| {
            matches!(
                a.as_str(),
                "-c" | "-e" | "-Command" | "-command" | "-EncodedCommand" | "-File" | "-f" | "/c" | "/C"
                    | "eval"
            ) || a.starts_with("-c")
                || a.starts_with("-e")
        }) || (prog == "deno" && args.first().is_some_and(|a| a == "eval"));
    }
    let lower = prog.to_ascii_lowercase();
    for ext in [".ps1", ".sh", ".py", ".js", ".bat", ".cmd"] {
        if lower.ends_with(ext) {
            return true;
        }
    }
    false
}

fn inline_outside(args: &[String], cx: &PathCx<'_>) -> Option<Class> {
    for a in args {
        if a.starts_with('-') || is_cmd_switch(a) {
            continue;
        }
        for token in path_tokens(a) {
            if looks_like_path(&token)
                && !is_cmd_switch(&token)
                && !paths::is_inside(&resolve(Path::new(&token), cx.root), cx.root)
            {
                return Some(Class::ReadOut);
            }
        }
    }
    None
}

fn is_cmd_switch(a: &str) -> bool {
    let b = a.as_bytes();
    b.len() == 2 && b[0] == b'/' && b[1].is_ascii_alphabetic()
}

fn path_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in s.chars() {
        if matches!(c, '"' | '\'' | ' ' | '\t' | '\n' | ';' | '(' | ')' | ',') {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    if out.is_empty() {
        out.push(s.to_string());
    }
    out
}

fn path_args_outside(seg: &Segment, cx: &PathCx<'_>) -> Option<Class> {
    for a in &seg.args {
        if a.starts_with('-') || is_cmd_switch(a) {
            continue;
        }
        if looks_like_path(a) && !paths::is_inside(&resolve(Path::new(a), cx.root), cx.root) {
            return Some(Class::ReadOut);
        }
    }
    None
}

fn git_sub(args: &[String]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--" {
            return args.get(i + 1).cloned();
        }
        if matches!(a, "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace") {
            i += 2;
            continue;
        }
        if a.starts_with("-") {
            i += 1;
            continue;
        }
        return Some(a.to_string());
    }
    None
}

fn dedup(mut v: Vec<Class>) -> Vec<Class> {
    let mut out = Vec::new();
    for c in v.drain(..) {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// Re-classify a ShellSafe segment as delete by its paths (oracle Destructive).
pub fn as_delete(seg: &Segment, cx: &PathCx<'_>) -> Class {
    delete_class(&delete_paths(seg, cx), cx)
}

pub fn is_git_push_cmd(command: &str, shell: ShellKind) -> bool {
    let Ok(segs) = seen::segments(command, shell) else {
        return false;
    };
    segs.iter().any(|s| {
        s.program.eq_ignore_ascii_case("git")
            && git_sub(&s.args).as_deref() == Some("push")
            && !git_destructive("git", &s.args)
    })
}
