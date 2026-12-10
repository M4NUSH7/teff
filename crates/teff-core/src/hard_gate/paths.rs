//! System-path tables, the inside-project exception and catastrophic delete targets.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::HardCx;
use crate::policy::paths as ppaths;

const UNIX: &[&str] = &[
    "/etc", "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/boot", "/dev", "/proc", "/sys", "/var",
    "/opt", "/root", "/srv", "/System", "/Library", "/Applications", "/private/etc", "/private/var",
    "/mnt/c/Windows", "/mnt/c/Program Files", "/mnt/c/Program Files (x86)", "/mnt/c/ProgramData",
];

const CARVE: &[&str] = &["/tmp", "/var/tmp", "/usr/local", "/private/tmp", "/private/var/tmp"];

const BENIGN_DEVICES: &[&str] = &[
    "/dev/null", "/dev/zero", "/dev/stdin", "/dev/stdout", "/dev/stderr", "/dev/tty", "/dev/random",
    "/dev/urandom",
];

static ROOTS: OnceLock<Vec<PathBuf>> = OnceLock::new();

fn roots() -> &'static [PathBuf] {
    ROOTS.get_or_init(build_roots)
}

/// The platform table, environment-expanded and canonicalised where the directory exists.
pub fn system_roots() -> Vec<PathBuf> {
    roots().to_vec()
}

fn build_roots() -> Vec<PathBuf> {
    let mut raw: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        windows_table(&mut raw);
    } else {
        raw.extend(UNIX.iter().map(PathBuf::from));
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for r in raw {
        let canon = ppaths::resolve(&r, &r);
        for p in [r, canon] {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

fn windows_table(out: &mut Vec<PathBuf>) {
    let env = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let drive = std::env::var("SystemDrive")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "C:".into());
    let lit = |name: &str| PathBuf::from(format!("{drive}\\{name}"));
    let groups: [(&[&str], Option<&str>); 4] = [
        (&["SystemRoot", "windir"], Some("Windows")),
        (&["ProgramFiles"], Some("Program Files")),
        (&["ProgramFiles(x86)"], Some("Program Files (x86)")),
        (&["ProgramData"], Some("ProgramData")),
    ];
    for (vars, literal) in groups {
        let found: Vec<PathBuf> = vars.iter().filter_map(|v| env(v)).collect();
        match (found.is_empty(), literal) {
            (true, Some(l)) => out.push(lit(l)),
            _ => out.extend(found),
        }
    }
    out.push(lit("Recovery"));
    out.push(lit("System Volume Information"));
}

/// `/dev/null` and its kin: the redirections every shell command uses.
pub(crate) fn benign_device(text: &str) -> bool {
    BENIGN_DEVICES.contains(&text) || text.starts_with("/dev/fd/")
}

fn under_text(p: &str, r: &str) -> bool {
    p == r || p.strip_prefix(r).is_some_and(|rest| rest.starts_with('/'))
}

/// A drive-less rooted path such as `/etc/x` on Windows (Git Bash, WSL style): matched by text.
fn posix_rooted(text: &str) -> Option<PathBuf> {
    let s = text.replace('\\', "/");
    if !s.starts_with('/') || s.starts_with("//") {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for c in s.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let joined = format!("/{}", parts.join("/")).to_ascii_lowercase();
    if CARVE.iter().any(|c| under_text(&joined, &c.to_ascii_lowercase())) {
        return None;
    }
    UNIX.iter()
        .find(|r| under_text(&joined, &r.to_ascii_lowercase()))
        .map(PathBuf::from)
}

// [SOT:perm:user-temp-carve] macOS hosts only: `$TMPDIR` (`[/private]/var/folders/<a>/<b>/T`) is not a system path.
fn user_temp(parts: &[&str]) -> bool {
    let rest = match parts {
        ["private", rest @ ..] => rest,
        _ => parts,
    };
    matches!(rest, ["var", "folders", _, _, "T", ..])
}

fn carved(abs: &Path) -> bool {
    if cfg!(windows) {
        return false;
    }
    if CARVE.iter().any(|c| ppaths::is_inside(abs, Path::new(c))) {
        return true;
    }
    if !cfg!(target_os = "macos") {
        return false;
    }
    let names: Option<Vec<&str>> = abs
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => Some(n.to_str()),
            _ => None,
        })
        .collect();
    names.is_some_and(|n| user_temp(&n))
}

fn builtin_root(abs: &Path) -> Option<PathBuf> {
    if carved(abs) {
        return None;
    }
    roots().iter().find(|r| ppaths::is_inside(abs, r)).cloned()
}

/// Trailing `*` after a separator (or alone) is a glob over the directory: judge the directory.
fn strip_glob(s: &str) -> &str {
    match s.strip_suffix('*') {
        Some(head) if head.is_empty() || head.ends_with(['/', '\\']) => head,
        _ => s,
    }
}

/// `C:` alone names the current directory of a drive; the delete target means the drive root.
fn drive_fix(text: String) -> String {
    let b = text.as_bytes();
    if cfg!(windows) && b.len() == 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
        return format!("{text}\\");
    }
    text
}

/// `(name, consumed)` for a variable reference at the start of `s`; an empty name is unresolvable.
fn var_at(s: &str) -> Option<(&str, usize)> {
    let name_end = |from: usize| {
        s[from..]
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .map_or(s.len(), |i| from + i)
    };
    if let Some(rest) = s.strip_prefix('$') {
        if rest.starts_with('(') {
            return Some(("", 2));
        }
        if let Some(inner) = rest.strip_prefix('{') {
            return Some(inner.find('}').map_or(("", 2), |i| (&inner[..i], i + 3)));
        }
        let from = if rest.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("env:")) { 5 } else { 1 };
        let end = name_end(from);
        return (end > from).then(|| (&s[from..end], end));
    }
    let inner = s.strip_prefix('%')?;
    let close = inner.find('%')?;
    let name = &inner[..close];
    let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')'));
    valid.then_some((name, close + 2))
}

fn var_value(name: &str, cx: &HardCx<'_>) -> Option<String> {
    let known = |n: &str| name.eq_ignore_ascii_case(n);
    if known("HOME") || known("USERPROFILE") {
        return cx.user_home.map(|h| h.to_string_lossy().into_owned());
    }
    if known("SystemRoot") || known("windir") {
        let v = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("windir"))?;
        return Some(v.to_string_lossy().into_owned());
    }
    let canonical = ["SystemDrive", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"].into_iter().find(|n| known(n))?;
    std::env::var_os(canonical).filter(|v| !v.is_empty()).map(|v| v.to_string_lossy().into_owned())
}

/// Variables that name a system directory (or its drive) even when the environment lacks them.
fn system_var(name: &str) -> bool {
    ["SystemRoot", "windir", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"]
        .iter()
        .any(|n| name.eq_ignore_ascii_case(n))
}

/// A directory below a root, as written after an unresolved variable (`\System32\x`, `/etc/x`).
fn system_tail(tail: &str) -> Option<PathBuf> {
    if benign_device(tail) {
        return None;
    }
    if let Some(root) = posix_rooted(tail) {
        return Some(root);
    }
    let lower = tail.replace('\\', "/").to_ascii_lowercase();
    ["/windows", "/system32", "/syswow64", "/program files", "/program files (x86)", "/programdata", "/recovery"]
        .into_iter()
        .any(|r| under_text(&lower, r))
        .then(|| PathBuf::from(tail))
}

/// `~` and the known variables expanded, cut at the first unresolvable one: its name and the text after it.
fn expand(raw: &str, cx: &HardCx<'_>) -> (String, Option<(String, String)>) {
    let mut out = String::new();
    let mut rest = raw;
    if let Some(home) = cx.user_home
        && (raw == "~" || raw.starts_with("~/") || raw.starts_with("~\\"))
    {
        out.push_str(&home.to_string_lossy());
        rest = &raw[1..];
    }
    while let Some(i) = rest.find(['$', '%']) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some((name, used)) = var_at(rest) else {
            out.push_str(&rest[..1]);
            rest = &rest[1..];
            continue;
        };
        match var_value(name, cx) {
            Some(v) => out.push_str(&v),
            None => return (out, Some((name.to_string(), rest[used..].to_string()))),
        }
        rest = &rest[used..];
    }
    out.push_str(rest);
    (out, None)
}

// [SOT:perm:hard-paths] system roots and the inside-project exception: the matching root, or None.
pub fn under_system_root(p: &Path, cx: &HardCx<'_>) -> Option<PathBuf> {
    let raw = p.to_string_lossy();
    let (text, cut) = expand(&raw, cx);
    if let Some((name, tail)) = cut {
        if !text.is_empty() {
            return None;
        }
        return system_var(&name).then(|| PathBuf::from(format!("%{name}%"))).or_else(|| system_tail(&tail));
    }
    if text.is_empty() || benign_device(&text) {
        return None;
    }
    if text.starts_with(r"\\.\") || text.starts_with("//./") {
        return Some(PathBuf::from(r"\\.\"));
    }
    if cfg!(windows)
        && let Some(root) = posix_rooted(&text)
    {
        return Some(root);
    }
    let abs = ppaths::resolve(Path::new(&text), cx.root);
    if ppaths::is_inside(&abs, cx.root) {
        return None;
    }
    if let Some(r) = cx.extra_roots.iter().find(|r| ppaths::is_inside(&abs, r)) {
        return Some(r.clone());
    }
    builtin_root(&abs)
}

/// Why deleting `p` would be catastrophic: a filesystem root, the home directory, or a parent of the project.
pub fn catastrophic(p: &Path, cx: &HardCx<'_>) -> Option<&'static str> {
    let raw = p.to_string_lossy();
    let (text, cut) = expand(strip_glob(&raw), cx);
    if cut.is_some() || text.is_empty() {
        return None;
    }
    let abs = ppaths::resolve(Path::new(&drive_fix(text)), cx.root);
    if abs.parent().is_none() {
        return Some("filesystem root");
    }
    if cx.user_home.is_some_and(|h| ppaths::same_path(&abs, h)) {
        return Some("home directory");
    }
    if ppaths::is_inside(cx.root, &abs) && !ppaths::same_path(&abs, cx.root) {
        return Some("parent of the project");
    }
    None
}

/// An absolute argument that is a filesystem root or lies under a built-in system root.
pub(crate) fn absolute_system_target(arg: &str) -> bool {
    let a = strip_glob(arg.trim_matches(['"', '\'']));
    if a.is_empty() {
        return false;
    }
    if cfg!(windows) && (a == "/" || a == "\\" || posix_rooted(a).is_some()) {
        return true;
    }
    let p = Path::new(a);
    if !p.is_absolute() {
        return false;
    }
    let abs = ppaths::resolve(p, p);
    abs.parent().is_none() || builtin_root(&abs).is_some()
}
