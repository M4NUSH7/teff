//! The shell commands a contracted agent may run without asking.

// [SOT:contract:shell] In-contract shell: acceptance commands and a fixed inspection list; compounds need every part in.
const INSPECT: &[&str] = &["ls", "cat", "head", "tail", "wc", "pwd", "echo", "rg", "grep", "find", "tree", "stat", "file"];
/// Read-only PowerShell cmdlets and aliases, matched case-insensitively.
const POWERSHELL: &[&str] = &[
    "Get-ChildItem", "gci", "dir", "Get-Content", "gc", "type", "Select-String", "sls", "Get-Location", "gl", "Measure-Object", "measure",
    "Get-Item", "gi", "Test-Path", "Resolve-Path",
];
const GIT: &[&str] = &["status", "diff", "log", "show", "rev-parse"];
const CARGO: &[&str] = &["check", "clippy", "test", "build", "metadata"];

/// Redirections that write nothing; removed before the scan.
const HARMLESS: &[&str] = &["&>/dev/null", "2>&1", "1>&2", ">&2", "2>/dev/null", "1>/dev/null", ">/dev/null", "2>nul", ">nul"];

/// Flags that make a listed command write or run something.
const WRITING: &[&str] = &["-delete", "-exec", "-execdir", "-ok", "-okdir", "-fprint", "-fprint0", "-fprintf", "-fls", "--fix", "--output", "--pre"];

pub fn in_contract(command: &str, acceptance: &[String]) -> bool {
    let command = command.trim();
    if command.is_empty() {
        return false;
    }
    if acceptance.iter().any(|a| a.trim() == command) {
        return true;
    }
    let text = strip_harmless(command);
    pieces(&text).into_iter().all(|p| piece_ok(p.trim(), acceptance))
}

/// Replaces each harmless redirection that is a whole token: next comes the end, whitespace or an operator.
fn strip_harmless(command: &str) -> String {
    let mut out = String::with_capacity(command.len());
    let mut rest = command;
    while let Some(c) = rest.chars().next() {
        let whole = |after: &str| after.chars().next().is_none_or(|n| n.is_whitespace() || matches!(n, ';' | '|' | '&' | ')'));
        match HARMLESS.iter().find(|h| rest.strip_prefix(**h).is_some_and(whole)) {
            Some(h) => {
                out.push(' ');
                rest = &rest[h.len()..];
            }
            None => {
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    out
}

/// The parts of a compound command: split at every operator, substitution and group mark.
fn pieces(text: &str) -> Vec<&str> {
    text.split([';', '|', '&', '`', '(', ')', '\n', '\r', '{', '}']).collect()
}

fn piece_ok(piece: &str, acceptance: &[String]) -> bool {
    if piece.is_empty() || acceptance.iter().any(|a| a.trim() == piece) {
        return true;
    }
    let tokens: Vec<&str> = piece.split_whitespace().collect();
    if piece.contains('>') || tokens[1..].iter().any(|t| writes(t)) {
        return false;
    }
    let extends = |a: &String| {
        let a = a.trim();
        !a.is_empty() && piece.strip_prefix(a).is_some_and(|rest| rest.starts_with(' '))
    };
    acceptance.iter().any(extends) || listed(&tokens)
}

fn writes(token: &str) -> bool {
    WRITING.iter().any(|w| token == *w || token.strip_prefix(w).is_some_and(|rest| rest.starts_with('=')))
}

fn listed(tokens: &[&str]) -> bool {
    let Some(first) = tokens.first() else { return false };
    match *first {
        "git" => match tokens.get(1) {
            Some(sub) if GIT.contains(sub) => true,
            Some(&"branch") => tokens.get(2) == Some(&"--list"),
            _ => false,
        },
        "cargo" => match tokens.get(1) {
            Some(sub) if CARGO.contains(sub) => true,
            Some(&"fmt") => tokens.get(2) == Some(&"--check"),
            _ => false,
        },
        "tree" => !tokens.contains(&"-o"),
        program => INSPECT.contains(&program) || POWERSHELL.iter().any(|c| c.eq_ignore_ascii_case(program)),
    }
}
