//! Project walk, ignore rules, and per-file admission.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;

use super::error::{Result, io};
use super::lang::Lang;

const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MINIFIED_PREFIX: usize = 64 * 1024;
const MINIFIED_LINE: usize = 1000;

/// Default exclusion globs, applied as ignore overrides (a leading `!` in
/// `OverrideBuilder` ignores). Shared with the search tool.
// [SOT:nav:ignore] Default folds the walk never enters; a `!glob` in `index.exclude` re-includes one.
pub const DEFAULT_EXCLUDES: &[&str] = &[
    "target/",
    "node_modules/",
    "dist/",
    "build/",
    "out/",
    "vendor/",
    ".venv/",
    "venv/",
    "__pycache__/",
    ".next/",
    "coverage/",
    ".scratch/",
    ".teff/",
    "evidence/",
    "generated/",
    ".cache/",
    "*.min.js",
    "*.min.mjs",
    "*.bundle.js",
    "*.map",
];

/// The `[index]` settings the walk honours: extra exclusion globs and the languages to admit.
#[derive(Clone, Debug, Default)]
pub struct IndexOptions {
    pub exclude: Vec<String>,
    /// Language names as `Lang::as_str` writes them; empty admits every supported language.
    pub languages: Vec<String>,
}

impl IndexOptions {
    /// The language of `rel` when it is supported and admitted by `languages`.
    pub(crate) fn lang_of(&self, rel: &str) -> Option<Lang> {
        let lang = Lang::from_path(rel)?;
        (self.languages.is_empty() || self.languages.iter().any(|l| l.trim().eq_ignore_ascii_case(lang.as_str()))).then_some(lang)
    }
}

#[derive(Clone, Debug)]
pub(crate) struct WalkedFile {
    pub rel: String,
    pub lang: Lang,
    pub bytes: Vec<u8>,
    pub hash: String,
    pub lines: u32,
}

/// A file the walk found, with what `stat` says; nothing is read.
#[derive(Clone, Debug)]
pub(crate) struct StatFile {
    pub rel: String,
    pub lang: Lang,
    /// Modification time in nanoseconds since the epoch (0 when unknown).
    pub mtime: i64,
    pub size: i64,
}

/// Files the index may hold (ignore rules, language, size cap), sorted; ends early once `stop` is set.
pub(crate) fn walk_stat(root: &Path, opts: &IndexOptions, stop: &AtomicBool, stats: &AtomicU64) -> Result<Vec<StatFile>> {
    let mut out = Vec::new();
    for entry in walker_with(root, &opts.exclude).build() {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let rel = rel_posix(root, entry.path());
        let Some(lang) = opts.lang_of(&rel) else {
            continue;
        };
        stats.fetch_add(1, Ordering::Relaxed);
        let Ok(meta) = entry.metadata() else { continue };
        if meta.len() > MAX_FILE_BYTES {
            continue;
        }
        out.push(StatFile { rel, lang, mtime: mtime_ns(&meta), size: meta.len() as i64 });
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

fn mtime_ns(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as i64)
}

/// One marked file as the index would hold it: `None` when it is gone, excluded, not a language file or too big.
pub(crate) fn stat_one(root: &Path, rel: &str, opts: &IndexOptions, stats: &AtomicU64) -> Option<StatFile> {
    let lang = opts.lang_of(rel)?;
    if rel.split('/').any(|c| c == ".git") || default_excluded(rel, &opts.exclude) || user_excluded(root, rel, &opts.exclude) {
        return None;
    }
    stats.fetch_add(1, Ordering::Relaxed);
    let meta = std::fs::metadata(abs(root, rel)).ok()?;
    (meta.is_file() && meta.len() <= MAX_FILE_BYTES).then(|| StatFile { rel: rel.to_string(), lang, mtime: mtime_ns(&meta), size: meta.len() as i64 })
}

/// Whether one of the extra `index.exclude` globs ignores `rel`.
fn user_excluded(root: &Path, rel: &str, exclude: &[String]) -> bool {
    if exclude.is_empty() {
        return false;
    }
    let mut ov = OverrideBuilder::new(root);
    for g in exclude.iter().filter(|g| !g.starts_with('!')) {
        let _ = ov.add(&format!("!{g}"));
    }
    ov.build().is_ok_and(|o| o.matched(rel, false).is_ignore())
}

// [SOT:nav:ignore] Whether the walk would skip `rel`: default excludes, ignore files and `index.exclude`.
pub fn is_excluded(root: &Path, rel: &str, opts: &IndexOptions) -> bool {
    let rel = normalize_rel(rel);
    if rel.split('/').any(|c| c == ".git")
        || default_excluded(&rel, &opts.exclude)
        || user_excluded(root, &rel, &opts.exclude)
        || ignore_missing(root, &rel)
    {
        return true;
    }
    abs(root, &rel).is_file() && !survives_ignore(root, &rel, &opts.exclude)
}

/// Files under `root` (any language), counted with an early stop at `cap + 1`.
pub(crate) fn count_files(root: &Path, cap: u64) -> u64 {
    let mut n = 0;
    for entry in walker(root).build().flatten() {
        if entry.file_type().is_some_and(|t| t.is_file()) {
            n += 1;
            if n > cap {
                break;
            }
        }
    }
    n
}

/// Reads one walked file; `None` when it cannot be read or is not admitted (size, UTF-8, minified).
pub(crate) fn read_walked(root: &Path, f: &StatFile) -> Option<WalkedFile> {
    let path = abs(root, &f.rel);
    read_if_accepted(&path, f.rel.clone(), f.lang).ok().flatten()
}

/// Ignore rules plus language detection. Size/UTF-8/minified apply when the file exists.
pub(crate) fn path_included(root: &Path, path: &str, opts: &IndexOptions) -> bool {
    let rel = normalize_rel(path);
    if opts.lang_of(&rel).is_none() {
        return false;
    }
    if rel.split('/').any(|c| c == ".git") {
        return false;
    }
    if default_excluded(&rel, &opts.exclude) || user_excluded(root, &rel, &opts.exclude) {
        return false;
    }
    if ignore_missing(root, &rel) {
        return false;
    }
    let full = abs(root, &rel);
    if full.is_file() {
        survives_ignore(root, &rel, &opts.exclude) && content_admitted(&full)
    } else {
        true
    }
}

pub(crate) fn abs(root: &Path, rel: &str) -> PathBuf {
    let mut p = root.to_path_buf();
    for part in rel.split('/') {
        if !part.is_empty() && part != "." {
            p.push(part);
        }
    }
    p
}

pub(crate) fn rel_posix(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

pub(crate) fn normalize_rel(path: &str) -> String {
    path.replace('\\', "/")
        .trim_start_matches("./")
        .trim_start_matches('/')
        .to_string()
}

/// Ignore-configured walk of `root`. Any language; no size or minified skip.
pub fn walker(root: &Path) -> WalkBuilder {
    walker_with(root, &[])
}

/// Whether the user's `exclude` holds `!` plus `glob`: a re-include of that default (`!evidence/` for `evidence/`).
fn reincluded(exclude: &[String], glob: &str) -> bool {
    exclude.iter().any(|g| g.strip_prefix('!').is_some_and(|rest| rest.trim() == glob))
}

/// [`walker`] with the extra `index.exclude` globs ignored as well.
pub(crate) fn walker_with(root: &Path, exclude: &[String]) -> WalkBuilder {
    let mut ov = OverrideBuilder::new(root);
    let mut globs: Vec<&str> = DEFAULT_EXCLUDES.iter().copied().filter(|d| !reincluded(exclude, d)).collect();
    globs.extend(exclude.iter().map(String::as_str).filter(|g| !g.starts_with('!')));
    for g in globs {
        // Override globs invert gitignore `!`: a leading `!` ignores.
        // A glob without `!` is a whitelist, and any whitelist makes
        // non-matching files ignored.
        let _ = ov.add(&format!("!{g}"));
    }
    let overrides = ov.build().expect("index ignore overrides");
    let mut b = WalkBuilder::new(root);
    // parents(false): ignore files above the project root must not apply
    // (tempdir tests would otherwise inherit a home .gitignore). Nested
    // .gitignore files under the root are still read as the walk descends.
    b.standard_filters(false)
        .hidden(false)
        .parents(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .require_git(false)
        .add_custom_ignore_filename(".teffignore")
        .follow_links(false)
        .overrides(overrides)
        .filter_entry(|e| {
            e.file_name() != ".git"
                && !(e.file_name() == "state"
                    && e.path()
                        .parent()
                        .is_some_and(|p| p.file_name() == Some(std::ffi::OsStr::new(".teff"))))
        });
    b
}

fn survives_ignore(root: &Path, rel: &str, exclude: &[String]) -> bool {
    walker_with(root, exclude)
        .build()
        .flatten()
        .any(|e| e.file_type().is_some_and(|t| t.is_file()) && rel_posix(root, e.path()) == rel)
}

fn ignore_missing(root: &Path, rel: &str) -> bool {
    use ignore::gitignore::Gitignore;
    let mut ignored = false;
    let mut dir = root.to_path_buf();
    let parts: Vec<&str> = rel.split('/').collect();
    for part in &parts {
        for name in [".gitignore", ".teffignore"] {
            let gi_path = dir.join(name);
            if gi_path.is_file() {
                let (gi, _) = Gitignore::new(&gi_path);
                let full = abs(root, rel);
                match gi.matched(&full, false) {
                    ignore::Match::Ignore(_) => ignored = true,
                    ignore::Match::Whitelist(_) => ignored = false,
                    ignore::Match::None => {}
                }
            }
        }
        dir.push(part);
    }
    ignored
}

fn default_excluded(rel: &str, exclude: &[String]) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    // [SOT:store:state-excluded] The state folder is never project content, even when .teff is re-included.
    if parts.windows(2).any(|w| w[0] == ".teff" && w[1] == "state") {
        return true;
    }
    if parts.iter().any(|p| {
        matches!(
            *p,
            "target"
                | "node_modules"
                | "dist"
                | "build"
                | "out"
                | "vendor"
                | ".venv"
                | "venv"
                | "__pycache__"
                | ".next"
                | "coverage"
                | ".scratch"
                | ".teff"
                | "evidence"
                | "generated"
                | ".cache"
        ) && !reincluded(exclude, &format!("{p}/"))
    }) {
        return true;
    }
    let base = parts.last().copied().unwrap_or("");
    base.ends_with(".min.js")
        || base.ends_with(".min.mjs")
        || base.ends_with(".bundle.js")
        || base.ends_with(".map")
}

fn content_admitted(path: &Path) -> bool {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(_) => return false,
    };
    if meta.len() > MAX_FILE_BYTES {
        return false;
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) => return false,
    };
    std::str::from_utf8(&bytes).is_ok() && !is_minified(&bytes)
}

pub(crate) fn read_if_accepted(path: &Path, rel: String, lang: Lang) -> Result<Option<WalkedFile>> {
    let meta = std::fs::metadata(path).map_err(io("stat", path))?;
    if meta.len() > MAX_FILE_BYTES {
        return Ok(None);
    }
    let bytes = std::fs::read(path).map_err(io("read", path))?;
    if std::str::from_utf8(&bytes).is_err() || is_minified(&bytes) {
        return Ok(None);
    }
    let text = std::str::from_utf8(&bytes).expect("checked utf8");
    let lines = line_count(text);
    Ok(Some(WalkedFile {
        rel,
        lang,
        hash: crate::sha::sha256_hex(&bytes),
        bytes,
        lines,
    }))
}

fn is_minified(bytes: &[u8]) -> bool {
    let prefix = &bytes[..bytes.len().min(MINIFIED_PREFIX)];
    let mut start = 0;
    for (i, &b) in prefix.iter().enumerate() {
        if b == b'\n' || b == b'\r' {
            if i - start > MINIFIED_LINE {
                return true;
            }
            start = i + 1;
        }
    }
    prefix.len() - start > MINIFIED_LINE
}

fn line_count(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    text.lines().count() as u32
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::{IndexOptions, walk_stat, walker};

    #[test]
    fn index_walks_a_temp_rust_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/lib.rs"), "pub fn x() {}\n").unwrap();
        let found = walk_stat(dir.path(), &IndexOptions::default(), &AtomicBool::new(false), &std::sync::atomic::AtomicU64::new(0)).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
        let _ = walker(dir.path());
    }
}
