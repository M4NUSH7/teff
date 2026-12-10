//! Resolve action paths against the project root (plan 27.2.1).

use std::path::{Component, Path, PathBuf};

use teff_store::TeffHome;

/// Absolute, lexically folded and canonical: the longest existing prefix is canonicalised and
/// the rest appended, so a file not written yet compares like its existing parent.
pub fn resolve(path: &Path, root: &Path) -> PathBuf {
    let expanded = expand_tilde(path);
    let abs = if expanded.is_absolute() {
        expanded
    } else {
        root.join(expanded)
    };
    canonical(&lexical(&abs))
}

/// Both sides are canonicalised: a root or teff home reached through a symlink, a junction or
/// an 8.3 short name (macOS `/var`, Windows `RUNNER~1`) must not put its own files outside it.
pub fn is_inside(path: &Path, root: &Path) -> bool {
    let p = cmp_key(&canonical(path));
    let r = cmp_key(&canonical(root));
    p == r || p.starts_with(&format!("{r}{}", sep()))
}

pub fn same_path(a: &Path, b: &Path) -> bool {
    cmp_key(&canonical(a)) == cmp_key(&canonical(b))
}

/// Whether an agent Read of `path` (or, for `search`, a search rooted there) would reach the
/// credentials file: the file itself, or a search rooted at it, teff home or any ancestor of them.
pub fn credentials_guarded(path: &Path, search: bool, root: &Path, home: &Path) -> bool {
    let resolved = resolve(path, root);
    let file = resolve(&TeffHome::at(home).credentials_json(), root);
    same_path(&resolved, &file) || (search && is_inside(&file, &resolved))
}

/// Whether shell text names the credentials file: an argument that resolves to it after `~`,
/// `$VAR`, `${VAR}`, `%VAR%` and `$env:VAR` expansion, or any text naming `<home folder>/credentials.json`.
pub fn names_credentials(text: &str, root: &Path, home: &Path) -> bool {
    names_credentials_with(text, root, home, &|name| {
        std::env::var(name).ok().or_else(|| {
            matches!(name.to_ascii_uppercase().as_str(), "HOME" | "USERPROFILE")
                .then(|| std::env::home_dir().map(|h| h.display().to_string()))
                .flatten()
        })
    })
}

/// [`names_credentials`] with the environment supplied by the caller.
pub fn names_credentials_with(text: &str, root: &Path, home: &Path, env: &dyn Fn(&str) -> Option<String>) -> bool {
    let trimmed = text.trim_matches(['"', '\'']);
    let expanded = expand_vars(trimmed, env);
    let folder = home.file_name().map(|f| f.to_string_lossy().to_ascii_lowercase());
    [trimmed, expanded.as_str()].into_iter().any(|candidate| {
        let flat = candidate.replace('\\', "/").to_ascii_lowercase();
        let by_name = folder.as_ref().is_some_and(|f| flat.contains(&format!("{f}/credentials.json")));
        by_name || credentials_guarded(Path::new(candidate), false, root, home)
    })
}

/// `text` with `$VAR`, `${VAR}`, `%VAR%` and `$env:VAR` replaced when `env` knows the variable.
fn expand_vars(text: &str, env: &dyn Fn(&str) -> Option<String>) -> String {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::new();
    let mut rest = text;
    while let Some(i) = rest.find(['$', '%']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        let (name, used) = if rest.as_bytes()[i] == b'%' {
            match tail.find('%') {
                Some(end) if end > 0 && tail[..end].chars().all(is_name) => (&tail[..end], end + 1),
                _ => ("", 0),
            }
        } else if let Some(braced) = tail.strip_prefix('{') {
            match braced.find('}') {
                Some(end) if end > 0 => (&braced[..end], end + 2),
                _ => ("", 0),
            }
        } else {
            let skip = if tail.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("env:")) { 4 } else { 0 };
            let len = tail[skip..].find(|c: char| !is_name(c)).unwrap_or(tail.len() - skip);
            (&tail[skip..skip + len], skip + len)
        };
        match env(name).filter(|_| !name.is_empty()) {
            Some(value) => {
                out.push_str(&value);
                rest = &tail[used..];
            }
            None => {
                out.push(rest.as_bytes()[i] as char);
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Why a Write or Delete of `path` is refused in every mode.
pub fn write_denied(path: &Path, root: &Path, home: &Path) -> Option<&'static str> {
    let resolved = resolve(path, root);
    // [SOT:creds:agent-guard] the one carve: the user's `modellist.toml`. Teff home is resolved but the file name is not, so a link at that name that points elsewhere resolves elsewhere and stays refused.
    let modellist = TeffHome::at(home).modellist_toml();
    if let Some(name) = modellist.file_name()
        && cmp_key(&resolved) == cmp_key(&resolve(home, root).join(name))
    {
        return None;
    }
    if is_inside(&resolved, home) || same_path(&resolved, home) {
        return Some("teff home");
    }
    let git = resolve(&root.join(".git"), root);
    if is_inside(&resolved, &git) || same_path(&resolved, &git) {
        return Some(".git internals");
    }
    let sot = resolve(&root.join(".teff").join("sot.toml"), root);
    if same_path(&resolved, &sot) {
        return Some("sot.toml");
    }
    None
}

/// Project-relative with `/`, or `None` when outside.
pub fn rel_path(path: &Path, root: &Path) -> Option<String> {
    let abs = resolve(path, root);
    if !is_inside(&abs, root) {
        return None;
    }
    let p = cmp_key(&abs);
    let r = cmp_key(&canonical(root));
    if p == r {
        return Some(".".into());
    }
    let rest = p[r.len() + 1..].replace('\\', "/");
    Some(rest)
}

pub fn looks_like_path(s: &str) -> bool {
    if s.is_empty() {
        return false;
    }
    let t = s.trim_matches(['"', '\'']);
    t.starts_with('.')
        || t.starts_with('~')
        || t.contains('/')
        || t.contains('\\')
        || Path::new(t).exists()
}

fn expand_tilde(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if s == "~" {
        return std::env::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        let mut home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("~"));
        home.push(rest);
        return home;
    }
    path.to_path_buf()
}

/// `path` with its longest existing prefix canonicalised; unchanged when nothing of it exists.
fn canonical(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut base = path;
    loop {
        if let Ok(c) = teff_store::project::canonical(base) {
            return rest.iter().rev().fold(c, |acc, name| acc.join(name));
        }
        match (base.parent(), base.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_os_string());
                base = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn cmp_key(path: &Path) -> String {
    let mut s = path.to_string_lossy().replace('/', sep());
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        s = if let Some(unc) = rest.strip_prefix("UNC\\") {
            format!(r"\\{unc}")
        } else {
            rest.to_string()
        };
    }
    while s.ends_with(['/', '\\']) && s.len() > 3 {
        s.pop();
    }
    if cfg!(windows) {
        s.make_ascii_lowercase();
    }
    s
}

fn sep() -> &'static str {
    if cfg!(windows) { "\\" } else { "/" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variables_expand_and_unknown_ones_stay() {
        let env = |name: &str| (name == "HOME").then(|| "/u".to_string());
        assert_eq!(expand_vars("$HOME/a", &env), "/u/a");
        assert_eq!(expand_vars("${HOME}/a", &env), "/u/a");
        assert_eq!(expand_vars("%HOME%/a", &env), "/u/a");
        assert_eq!(expand_vars("$env:HOME/a", &env), "/u/a");
        assert_eq!(expand_vars("$NOPE/a 100% $", &env), "$NOPE/a 100% $");
    }

    #[test]
    fn a_variable_that_holds_teff_home_names_the_credentials_file() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, home) = (tmp.path().join("proj"), tmp.path().join("x"));
        let env = |name: &str| (name == "TEFFHOME").then(|| home.display().to_string());
        for text in ["$TEFFHOME/credentials.json", "${TEFFHOME}/credentials.json", "%TEFFHOME%/credentials.json", "$env:TEFFHOME/credentials.json"] {
            assert!(names_credentials_with(text, &root, &home, &env), "{text}");
        }
        assert!(!names_credentials_with("$NOPE/credentials.json", &root, &home, &env));
        assert!(!names_credentials_with("$TEFFHOME/config.toml", &root, &home, &env));
        assert!(!names_credentials_with("src/main.rs", &root, &home, &env));
    }
}
