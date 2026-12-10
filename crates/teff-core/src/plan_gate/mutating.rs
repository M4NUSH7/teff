use std::path::Path;

use super::PlanGate;
use crate::policy::{Class, PathCx, ShellKind, classify_command, parse};
use crate::tool::{Action, ActionKind, ToolDef};

impl PlanGate {
    pub fn is_mutating(&self, tool: &ToolDef, actions: &[Action]) -> bool {
        if tool.read_only {
            return false;
        }
        if actions.is_empty() {
            return true;
        }
        let checks = &self.settings.workflow.checks;
        let checks: Vec<String> = [&checks.typecheck, &checks.test, &checks.lint]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        if actions.iter().all(|a| {
            a.kind == ActionKind::Shell
                && a.command.as_ref().is_some_and(|c| {
                    read_only_command(c, ShellKind::native(), &self.root, &self.home, &checks)
                })
        }) {
            return false;
        }
        // An MCP call skips the plan step only on a read-only hint the user trusts for that server.
        let mcp = self.mcp.read().unwrap_or_else(|p| p.into_inner());
        if actions.iter().all(|a| {
            a.kind == ActionKind::Mcp
                && mcp.as_ref().is_some_and(|m| {
                    a.server
                        .as_deref()
                        .zip(a.tool.as_deref())
                        .is_some_and(|(s, t)| m.read_only(s, t) == Some(true))
                })
        }) {
            return false;
        }
        true
    }
}

pub fn read_only_command(
    command: &str,
    shell: ShellKind,
    root: &Path,
    home: &Path,
    checks: &[String],
) -> bool {
    let Ok(segments) = parse(command, shell) else {
        return false;
    };
    // The policy parser strips `env` as a wrapper, including bare `env`. In that one
    // case its equivalent read program preserves the read-only operation.
    let mut segments = segments;
    for segment in &mut segments {
        if segment.raw.trim().eq_ignore_ascii_case("env") && segment.program.is_empty() {
            segment.program = "env".into();
            segment.unknown = false;
            segment.raw = "printenv".into();
        }
    }
    if segments
        .iter()
        .flat_map(|s| classify_command(&s.raw, shell, &PathCx { root, home }))
        .any(|c| !matches!(c, Class::ReadIn | Class::ReadOut | Class::ShellSafe))
    {
        return false;
    }
    let configured = checks.iter().any(|c| c.trim() == command.trim());
    segments.iter().all(|s| {
        if s.unknown || !s.redir_writes.is_empty() {
            return false;
        }
        let mut words = vec![s.program.to_ascii_lowercase()];
        words.extend(s.args.iter().cloned());
        if words.first().is_some_and(|w| w == "rtk") {
            words.remove(0);
            if words.first().is_some_and(|w| w == "proxy") {
                words.remove(0);
            }
            if words.first().is_some_and(|w| w == "read") {
                words[0] = "cat".into();
            }
        }
        let Some(program) = words.first() else {
            return false;
        };
        let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
        let sub = args.first().copied().unwrap_or("");
        let program = program.to_ascii_lowercase();
        if (program == "git"
            && matches!(sub, "diff" | "log" | "show")
            && args
                .iter()
                .any(|a| *a == "--output" || a.starts_with("--output=")))
            || (program == "rg"
                && args
                    .iter()
                    .any(|a| *a == "--pre" || a.starts_with("--pre=")))
            || (program == "tree" && args.contains(&"-o"))
        {
            return false;
        }
        if configured {
            return true;
        }
        match program.as_str() {
            "ls" | "dir" | "cat" | "type" | "head" | "tail" | "less" | "more" | "rg" | "grep"
            | "wc" | "echo" | "pwd" | "tree" | "stat" | "file" | "du" | "df" | "which"
            | "where" | "whoami" | "date" | "env" | "printenv" | "get-childitem"
            | "get-content" | "get-item" | "get-location" | "select-string" | "test-path"
            | "get-command" | "measure-object" | "select-object" | "sort-object"
            | "format-list" | "format-table" | "resolve-path" => true,
            "find" => !args.iter().any(|a| {
                matches!(
                    *a,
                    "-delete" | "-exec" | "-execdir" | "-ok" | "-okdir" | "-fls"
                ) || a.starts_with("-fprint")
            }),
            "git" => match sub {
                "status" | "log" | "diff" | "show" | "blame" | "grep" | "rev-parse"
                | "ls-files" | "ls-tree" | "describe" | "shortlog" | "cat-file" | "merge-base" => {
                    true
                }
                "reflog" => args.len() == 1 || args.get(1) == Some(&"show"),
                "branch" | "remote" | "tag" => args[1..].iter().all(|a| {
                    matches!(
                        *a,
                        "-a" | "-r" | "-v" | "-vv" | "--list" | "-l" | "--show-current"
                    )
                }),
                "config" => args
                    .iter()
                    .any(|a| matches!(*a, "--get" | "--get-all" | "--list" | "-l")),
                _ => false,
            },
            "cargo" => {
                matches!(
                    sub,
                    "check"
                        | "clippy"
                        | "test"
                        | "build"
                        | "doc"
                        | "tree"
                        | "metadata"
                        | "--version"
                ) && !args.contains(&"--fix")
            }
            "go" => matches!(sub, "build" | "vet" | "test" | "list" | "version"),
            "pytest" => true,
            "python" => args.starts_with(&["-m", "pytest"]),
            "tsc" => args.contains(&"--noEmit"),
            "npx" => sub == "tsc" && args.contains(&"--noEmit"),
            _ => false,
        }
    })
}
