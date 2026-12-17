//! The hard gate: actions no mode, rule, learned approval or override may allow (plan 27.1, ADR 0013).

use std::fmt::Display;
use std::path::{Path, PathBuf};

use crate::policy::paths as ppaths;
use crate::policy::{Segment, ShellKind, seen_dynamic_texts, seen_segments};
use crate::tool::{Action, ActionKind};

pub mod binaries;
pub mod paths;

const SYSTEM_PATH: &str = "hard.system-path";
const OS_BINARY: &str = "hard.os-binary";
const CATASTROPHIC: &str = "hard.catastrophic-delete";
const PERMISSIONS_FILE: &str = "hard.permissions-file";
/// Wrapper texts read one inside the other; a deeper one is left to the policy, which asks.
const MAX_TEXT_DEPTH: usize = 4;

pub(crate) const DELETERS: &[&str] = &["rm", "rmdir", "unlink", "shred", "del", "erase", "rd", "remove-item", "ri"];
pub(crate) const MUTATORS: &[&str] = &[
    "rm", "rmdir", "unlink", "shred", "del", "erase", "rd", "mv", "move", "touch", "mkdir", "ln", "truncate",
    "tee", "chmod", "chown", "chgrp", "install", "remove-item", "move-item", "new-item", "set-content",
    "add-content", "out-file", "clear-content", "rename-item", "ri", "md", "ren", "rni", "ni", "mi",
];

#[derive(Clone, Copy, Debug)]
pub struct HardCx<'a> {
    pub root: &'a Path,
    pub teff_home: &'a Path,
    pub user_home: Option<&'a Path>,
    /// Extra system roots; empty in production, set by tests.
    pub extra_roots: &'a [PathBuf],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HardRefusal {
    /// `hard.system-path`, `hard.os-binary`, `hard.catastrophic-delete` or `hard.permissions-file`.
    pub rule: &'static str,
    pub reason: String,
}

/// One path a command or file tool would change, as written.
struct Touch {
    verb: String,
    arg: String,
    delete: bool,
}

fn touch(verb: &str, arg: &str, delete: bool) -> Touch {
    Touch {
        verb: verb.to_string(),
        arg: arg.trim_matches(['"', '\'']).to_string(),
        delete,
    }
}

// [SOT:perm:hard-gate] the entry point: permissions file, catastrophic delete, system path, OS binary.
pub fn refuse(a: &Action, shell: ShellKind, cx: &HardCx<'_>) -> Option<HardRefusal> {
    let (touches, segs) = match a.kind {
        ActionKind::Write | ActionKind::Delete => (file_touches(a), Vec::new()),
        ActionKind::Shell => {
            let command = a.command.as_deref()?;
            let found = command_segments(command, shell, 0);
            let touches = found.iter().flat_map(|(s, dialect)| segment_touches(s, *dialect)).collect();
            (touches, found.into_iter().map(|(s, _)| s).collect())
        }
        _ => return None,
    };
    permissions_file(&touches, cx)
        .or_else(|| catastrophic_delete(&touches, cx))
        .or_else(|| system_path(&touches, cx))
        .or_else(|| os_binary_hit(&segs))
}

/// The segments of a command with the dialect each is read in, and those of every wrapper text that stays unread for a variable.
fn command_segments(command: &str, shell: ShellKind, depth: usize) -> Vec<(Segment, ShellKind)> {
    let segs = seen_segments(command, shell).unwrap_or_else(|_| lenient_segments(command));
    let mut out: Vec<(Segment, ShellKind)> = segs.into_iter().map(|s| (s, shell)).collect();
    if depth < MAX_TEXT_DEPTH {
        for (text, dialect) in seen_dynamic_texts(command, shell).unwrap_or_default() {
            out.extend(command_segments(&text, dialect, depth + 1));
        }
    }
    out
}

/// A shell word list for a command the parser rejects: split at `;`, `&` and `|`, quotes dropped.
fn lenient_segments(command: &str) -> Vec<Segment> {
    command
        .split([';', '&', '|', '\n'])
        .filter_map(|part| {
            let mut words = part.split_whitespace().map(|w| w.replace(['"', '\''], ""));
            let mut redir_writes = Vec::new();
            let mut args = Vec::new();
            let mut program = None;
            while let Some(w) = words.next() {
                let target = w.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix('>');
                if let Some(t) = target {
                    let t = t.trim_start_matches('>');
                    redir_writes.extend(if t.is_empty() { words.next() } else { Some(t.to_string()) });
                } else if program.is_none() {
                    program = Some(w);
                } else {
                    args.push(w);
                }
            }
            Some(Segment {
                raw: part.trim().to_string(),
                program: program?,
                args,
                redir_writes,
                unknown: true,
            })
        })
        .collect()
}

fn refusal(rule: &'static str, what: String, why: impl Display) -> HardRefusal {
    let step = if rule == PERMISSIONS_FILE {
        "edit permissions.toml with the editor yourself or use /permissions"
    } else {
        "do it outside the session, this action is never allowed here"
    };
    let reason = format!("{what} ({why}, hard gate); next: {step}").replace(['\n', '\r'], " ");
    HardRefusal { rule, reason }
}

fn what(t: &Touch) -> String {
    format!("{} {}", t.verb, t.arg)
}

fn permissions_file(touches: &[Touch], cx: &HardCx<'_>) -> Option<HardRefusal> {
    let project = cx.root.join(".teff");
    touches
        .iter()
        .find(|t| is_permissions_file(&t.arg, &[project.as_path(), cx.teff_home], cx))
        .map(|t| refusal(PERMISSIONS_FILE, what(t), "learned approvals file"))
}

fn is_permissions_file(arg: &str, dirs: &[&Path], cx: &HardCx<'_>) -> bool {
    if arg.is_empty() {
        return false;
    }
    let abs = ppaths::resolve(Path::new(arg), cx.root);
    let Some(name) = abs.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else {
        return false;
    };
    let ours = name == "permissions.toml" || (name.contains("permissions.toml") && name.ends_with(".tmp"));
    ours && abs.parent().is_some_and(|p| dirs.iter().any(|d| ppaths::same_path(p, d)))
}

fn catastrophic_delete(touches: &[Touch], cx: &HardCx<'_>) -> Option<HardRefusal> {
    touches
        .iter()
        .filter(|t| t.delete)
        .find_map(|t| paths::catastrophic(Path::new(&t.arg), cx).map(|why| refusal(CATASTROPHIC, what(t), why)))
}

fn system_path(touches: &[Touch], cx: &HardCx<'_>) -> Option<HardRefusal> {
    touches.iter().find_map(|t| {
        paths::under_system_root(Path::new(&t.arg), cx)
            .map(|root| refusal(SYSTEM_PATH, what(t), format!("system path {}", root.display())))
    })
}

fn os_binary_hit(segs: &[Segment]) -> Option<HardRefusal> {
    segs.iter().find_map(|s| {
        let label = binaries::os_binary(s)?;
        let word = if label == "privilege escalation" {
            s.raw.split_whitespace().next().unwrap_or(&s.program)
        } else {
            s.program.as_str()
        };
        Some(refusal(OS_BINARY, word.to_string(), label))
    })
}

fn file_touches(a: &Action) -> Vec<Touch> {
    let (verb, delete) = if a.kind == ActionKind::Delete { ("delete", true) } else { ("write", false) };
    a.paths
        .iter()
        .map(|p| Touch {
            verb: verb.to_string(),
            arg: p.to_string_lossy().into_owned(),
            delete,
        })
        .collect()
}

fn segment_touches(seg: &Segment, shell: ShellKind) -> Vec<Touch> {
    let mut out: Vec<Touch> = seg.redir_writes.iter().map(|r| touch(">", r, false)).collect();
    let prog = seg.program.to_ascii_lowercase();
    let args = &seg.args;
    let verb = seg.program.as_str();
    match prog.as_str() {
        "dd" => out.extend(args.iter().filter_map(|a| a.strip_prefix("of=")).map(|v| touch(verb, v, false))),
        "sed" if in_place(args) => {
            let rest = sed_targets(args);
            out.extend(candidates(&rest, shell).into_iter().map(|a| touch(verb, a, false)));
        }
        "cp" | "copy" | "copy-item" | "cpi" | "rsync" => {
            out.extend(destination(&prog, args).map(|d| touch(verb, d, false)));
        }
        "find" if find_deletes(args) => out.extend(find_starts(args).into_iter().map(|a| touch(verb, a, true))),
        p if MUTATORS.contains(&p) => {
            let delete = DELETERS.contains(&p);
            out.extend(candidates(args, shell).into_iter().map(|a| touch(verb, a, delete)));
        }
        _ => {}
    }
    out
}

/// `--opt=value` and PowerShell `-Param:value` carry a path in the value.
fn flag_value(a: &str, shell: ShellKind) -> Option<&str> {
    let (_, v) = a
        .split_once('=')
        .or_else(|| if shell == ShellKind::PowerShell { a.split_once(':') } else { None })?;
    (!v.is_empty()).then_some(v)
}

fn pathish(a: &str) -> bool {
    let drive = a.len() == 2 && a.as_bytes()[1] == b':';
    ppaths::looks_like_path(a) || a.starts_with(['/', '\\']) || a.contains(['$', '%']) || drive
}

/// Arguments that may name a path, flag values included.
fn candidates(args: &[String], shell: ShellKind) -> Vec<&str> {
    args.iter()
        .filter_map(|a| {
            if a.starts_with('-') {
                flag_value(a, shell)
            } else {
                pathish(a).then_some(a.as_str())
            }
        })
        .collect()
}

fn in_place(args: &[String]) -> bool {
    args.iter().any(|a| {
        a == "--in-place"
            || a.starts_with("--in-place=")
            || (a.starts_with('-')
                && !a.starts_with("--")
                && a[1..].chars().take_while(char::is_ascii_alphabetic).any(|c| c == 'i'))
    })
}

/// The `sed` arguments left once its script (`-e`/`-f` values, else the first operand) is removed.
fn sed_targets(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut scripted = false;
    let mut value_next = false;
    for a in args {
        if std::mem::take(&mut value_next) {
            continue;
        }
        let flags = a.strip_prefix('-').filter(|f| !f.starts_with('-'));
        let short = flags.and_then(|f| f.chars().take_while(|c| *c != 'i').position(|c| matches!(c, 'e' | 'f')).map(|i| (f, i)));
        if matches!(a.as_str(), "--expression" | "--file") || short.is_some_and(|(f, i)| i + 1 == f.len()) {
            scripted = true;
            value_next = true;
        } else if a.starts_with("--expression=") || a.starts_with("--file=") || short.is_some() || (!a.starts_with('-') && !scripted) {
            scripted = true;
        } else {
            out.push(a.clone());
        }
    }
    out
}

fn dest_flag(flag: &str, prog: &str) -> bool {
    (flag.len() >= 4 && "-destination".starts_with(flag)) || (prog == "cp" && matches!(flag, "-t" | "--target-directory"))
}

/// The destination of a copy: a named one, else the last argument that is not a flag.
fn destination<'a>(prog: &str, args: &'a [String]) -> Option<&'a str> {
    for (i, a) in args.iter().enumerate() {
        if dest_flag(&a.to_ascii_lowercase(), prog) {
            return args.get(i + 1).map(String::as_str);
        }
        if let Some((n, v)) = a.split_once([':', '='])
            && !v.is_empty()
            && dest_flag(&n.to_ascii_lowercase(), prog)
        {
            return Some(v);
        }
    }
    args.iter().rev().find(|a| !a.starts_with('-')).map(String::as_str)
}

fn find_deletes(args: &[String]) -> bool {
    let rm = |w: &str| matches!(w.rsplit(['/', '\\']).next().unwrap_or(w), "rm" | "rmdir" | "unlink" | "shred");
    args.iter().any(|a| a == "-delete")
        || args
            .windows(2)
            .any(|w| matches!(w[0].as_str(), "-exec" | "-execdir" | "-ok" | "-okdir") && rm(&w[1]))
}

/// The directories `find` starts from: the arguments before its first expression.
fn find_starts(args: &[String]) -> Vec<&str> {
    args.iter()
        .skip_while(|a| matches!(a.as_str(), "-H" | "-L" | "-P") || a.starts_with("-O") || a.starts_with("-D"))
        .take_while(|a| !a.starts_with('-') && !matches!(a.as_str(), "(" | "!"))
        .map(String::as_str)
        .collect()
}
