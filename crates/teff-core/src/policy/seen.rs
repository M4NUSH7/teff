//! The command inside its wrappers (`rtk git push`, `sh -c "git push"`), as the policy judges it.

use super::classify::known_program;
use super::parse::{Segment, ShellKind, Unparseable, parse};

/// Wrappers opened one inside the other; a deeper one is left unread and asks.
const MAX_DEPTH: usize = 4;

/// Flags `rtk` takes before its word.
const RTK_FLAGS: [&str; 6] = ["-u", "--ultra-compact", "-v", "-vv", "-vvv", "--verbose"];

/// Programs `rtk` runs for its user that the classifier does not list; any other word of `rtk` asks.
const RTK_PROGRAMS: [&str; 28] = [
    "gh", "curl", "wget", "docker", "kubectl", "aws", "psql", "npx", "tsc", "next", "vitest", "prisma", "playwright",
    "prettier", "lint", "ruff", "mypy", "pip", "dotnet", "golangci-lint", "diff", "env", "sh", "bash", "zsh", "dash",
    "pwsh", "powershell",
];

/// A segment that runs, and the text of each wrapper around it, outermost first.
#[derive(Clone, Debug)]
pub(super) struct Seen {
    pub seg: Segment,
    pub via: Vec<String>,
}

impl Seen {
    /// The texts a rule may name this segment by: its own, then those of its wrappers.
    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.seg.raw.as_str()).chain(self.via.iter().map(String::as_str))
    }
}

/// The kind of shell a wrapper starts, which decides how its text is read.
#[derive(Clone, Copy)]
enum Kind {
    Posix,
    Power,
    Cmd,
}

impl Kind {
    fn dialect(self) -> ShellKind {
        match self {
            Kind::Posix => ShellKind::Posix,
            Kind::Power | Kind::Cmd => ShellKind::PowerShell,
        }
    }

    /// The text names a variable or a substitution, so what runs is not in the text.
    fn dynamic(self, text: &str) -> bool {
        match self {
            Kind::Posix => text.contains(['$', '`']),
            Kind::Power => text.contains('$'),
            Kind::Cmd => text.contains('%'),
        }
    }
}

enum Plan {
    /// Not a wrapper, or an `rtk` command that runs nothing else.
    Plain,
    /// A wrapper whose content cannot be read: it asks.
    Unread,
    /// The text after `-c`; `shell` is true for a shell, whose own segment stays when judging.
    Text { text: String, dialect: ShellKind, shell: bool },
    /// The words of the command `rtk` runs.
    Words(Vec<String>),
}

// [SOT:policy:seen] what really runs: the segments of `parse` with every wrapper replaced by the command inside it.
pub fn segments(command: &str, shell: ShellKind) -> Result<Vec<Segment>, Unparseable> {
    Ok(entries(command, shell, false)?.into_iter().map(|e| e.seg).collect())
}

/// Like `segments`, but the segment of a shell wrapper (`sh -c`) stays before its content: a wrapper never makes a command easier.
pub fn judged_segments(command: &str, shell: ShellKind) -> Result<Vec<Segment>, Unparseable> {
    Ok(entries(command, shell, true)?.into_iter().map(|e| e.seg).collect())
}

/// The segments with the wrappers that hold them; `keep` leaves shell wrappers in the list.
pub(super) fn entries(command: &str, shell: ShellKind, keep: bool) -> Result<Vec<Seen>, Unparseable> {
    let mut out = Vec::new();
    for seg in parse(command, shell)? {
        open(seg, shell, keep, 0, &[], &mut out);
    }
    Ok(out)
}

fn open(seg: Segment, shell: ShellKind, keep: bool, depth: usize, via: &[String], out: &mut Vec<Seen>) {
    let unread = |seg: Segment, out: &mut Vec<Seen>| {
        out.push(Seen { seg: Segment { unknown: true, ..seg }, via: via.to_vec() });
    };
    let (text, dialect, kept) = match plan_of(&seg, shell) {
        Plan::Plain => {
            out.push(Seen { seg, via: via.to_vec() });
            return;
        }
        Plan::Unread => return unread(seg, out),
        Plan::Words(_) | Plan::Text { .. } if depth >= MAX_DEPTH => return unread(seg, out),
        Plan::Words(words) => (words.iter().map(|w| quote(w, shell)).collect::<Vec<_>>().join(" "), shell, false),
        Plan::Text { text, dialect, shell: kept } => (text, dialect, kept),
    };
    if kept && keep {
        out.push(Seen { seg: seg.clone(), via: via.to_vec() });
    }
    let mut inner_via = via.to_vec();
    inner_via.push(seg.raw.clone());
    match parse(&text, dialect) {
        Err(_) => unread(seg, out),
        Ok(parts) => {
            for mut part in parts {
                part.unknown |= seg.unknown;
                part.redir_writes.extend(seg.redir_writes.iter().cloned());
                open(part, dialect, keep, depth + 1, &inner_via, out);
            }
        }
    }
}

fn plan_of(seg: &Segment, shell: ShellKind) -> Plan {
    match seg.program.to_ascii_lowercase().as_str() {
        "rtk" => rtk_plan(&seg.args, shell),
        "sh" | "bash" | "zsh" | "dash" => posix_plan(&seg.args),
        "pwsh" | "powershell" => power_plan(&seg.args),
        "cmd" => cmd_plan(&seg.args),
        _ => Plan::Plain,
    }
}

fn text_plan(text: String, kind: Kind) -> Plan {
    if text.trim().is_empty() || kind.dynamic(&text) {
        return Plan::Unread;
    }
    Plan::Text { text, dialect: kind.dialect(), shell: true }
}

/// `-c`, `-lc`, `-ic`: short flags with a `c` among them.
fn is_posix_c(arg: &str) -> bool {
    arg.len() >= 2 && arg.starts_with('-') && !arg.starts_with("--") && arg[1..].chars().all(|c| c.is_ascii_alphabetic()) && arg.contains('c')
}

fn posix_plan(args: &[String]) -> Plan {
    let Some(i) = args.iter().position(|a| is_posix_c(a)) else {
        return Plan::Plain;
    };
    args.get(i + 1).map_or(Plan::Unread, |t| text_plan(t.clone(), Kind::Posix))
}

/// A PowerShell parameter may be shortened to any prefix of its name.
fn is_param(arg: &str, name: &str) -> bool {
    let lower = arg.to_ascii_lowercase();
    lower.len() >= 2 && lower.starts_with('-') && name.starts_with(&lower)
}

fn power_plan(args: &[String]) -> Plan {
    let Some(i) = args.iter().position(|a| is_param(a, "-command") || is_param(a, "-encodedcommand")) else {
        return Plan::Plain;
    };
    if is_param(&args[i], "-encodedcommand") || i + 1 >= args.len() {
        return Plan::Unread;
    }
    text_plan(args[i + 1..].join(" "), Kind::Power)
}

fn cmd_plan(args: &[String]) -> Plan {
    let Some(i) = args.iter().position(|a| a.eq_ignore_ascii_case("/c") || a.eq_ignore_ascii_case("/k")) else {
        return Plan::Plain;
    };
    if i + 1 >= args.len() {
        return Plan::Unread;
    }
    text_plan(args[i + 1..].join(" "), Kind::Cmd)
}

// The words of `rtk`: wrappers open, readers count as their program, its own safe commands stay, the rest asks.
fn rtk_plan(args: &[String], shell: ShellKind) -> Plan {
    let mut rest = args;
    while let Some(flag) = rest.first()
        && RTK_FLAGS.contains(&flag.as_str())
    {
        rest = &rest[1..];
    }
    let Some((word, tail)) = rest.split_first() else {
        return Plan::Unread;
    };
    let lower = word.to_ascii_lowercase();
    let with = |program: &str| Plan::Words(std::iter::once(program.to_string()).chain(tail.iter().cloned()).collect());
    match lower.as_str() {
        "gain" | "discover" | "--version" | "--help" => Plan::Plain,
        "proxy" | "bypass" | "err" | "test" | "summary" | "run" => run_plan(tail, shell),
        "read" | "smart" | "log" | "json" | "deps" => with("cat"),
        "tree" | "wc" => with(&lower),
        w if known_program(w) || RTK_PROGRAMS.contains(&w) => with(word),
        _ => Plan::Unread,
    }
}

/// `rtk proxy [-c] <command>`: the command is words, or one text.
fn run_plan(tail: &[String], shell: ShellKind) -> Plan {
    let tail = match tail.first() {
        Some(flag) if flag == "-c" => &tail[1..],
        _ => tail,
    };
    match tail {
        [] => Plan::Unread,
        [one] if one.contains(char::is_whitespace) => {
            let kind = if shell == ShellKind::Posix { Kind::Posix } else { Kind::Power };
            match text_plan(one.clone(), kind) {
                Plan::Text { text, dialect, .. } => Plan::Text { text, dialect, shell: false },
                other => other,
            }
        }
        _ => Plan::Words(tail.to_vec()),
    }
}

/// A word the parser reads back as the same word: bare when plain, else quoted.
fn quote(word: &str, shell: ShellKind) -> String {
    let bare = !word.is_empty()
        && word.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '=' | ':' | '@' | '+' | ','));
    if bare {
        return word.to_string();
    }
    if !word.contains('\'') {
        return format!("'{word}'");
    }
    let escape = if shell == ShellKind::Posix { '\\' } else { '`' };
    let mut out = String::from("\"");
    for c in word.chars() {
        if matches!(c, '"' | '$' | '`') || (shell == ShellKind::Posix && c == '\\') {
            out.push(escape);
        }
        out.push(c);
    }
    out.push('"');
    out
}
