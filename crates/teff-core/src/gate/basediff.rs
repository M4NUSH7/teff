// [SOT:gate:basediff] W16 seam: task base and diff-against-facts check; 19/09 fills it
use crate::git::Git;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use teff_store::ProjectRef;

/// What the diff check found at one review.
#[derive(Debug, PartialEq, Eq)]
pub enum Diff {
    /// Every changed file has a recorded edit or is ignored.
    Clean,
    /// Changed files no recorded edit explains.
    Unexplained(Vec<String>),
    /// The project is not a git repository; reported once per session.
    NotGit,
    /// No base for the task, or git could not answer; nothing to compare.
    Skipped,
}

/// A task's base commit and the content of the files already dirty or untracked when it began.
struct Base {
    head: String,
    dirty: HashMap<String, Option<u64>>,
}

/// The task bases and the files earlier tasks of a plan already explained.
#[derive(Default)]
pub struct BaseDiff {
    git: OnceLock<Option<Git>>,
    bases: Mutex<HashMap<(String, String), Base>>,
    seen: Mutex<HashMap<String, BTreeSet<String>>>,
    told: Mutex<HashSet<String>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// A path as the diff prints it: relative to the root, forward slashes.
fn norm(path: &str, root: &Path) -> String {
    let path = path.replace('\\', "/");
    let root = root.to_string_lossy().replace('\\', "/");
    let rest = path.strip_prefix(root.trim_end_matches('/')).map(|s| s.trim_start_matches('/'));
    rest.unwrap_or(&path).trim_start_matches("./").to_string()
}

/// One path of git's name-only output; a name with non-ASCII or control bytes comes C-quoted with octal escapes.
fn unquote(line: &str) -> String {
    let Some(inner) = line.strip_prefix('"').and_then(|l| l.strip_suffix('"')) else { return line.to_string() };
    let (mut out, bytes) = (Vec::new(), inner.as_bytes());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' || i + 1 == bytes.len() {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        i += 1;
        match bytes[i] {
            b'0'..=b'3' if i + 2 < bytes.len() && bytes[i + 1..i + 3].iter().all(|b| (b'0'..=b'7').contains(b)) => {
                out.push((bytes[i] - b'0') * 64 + (bytes[i + 1] - b'0') * 8 + (bytes[i + 2] - b'0'));
                i += 3;
            }
            c => {
                out.push(match c {
                    b'a' => 7,
                    b'b' => 8,
                    b'f' => 12,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'v' => 11,
                    other => other,
                });
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The paths listed one per line in `text`, unquoted and without blanks.
fn listed(text: &str) -> impl Iterator<Item = String> + '_ {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).map(unquote)
}

/// A hash of a file's content; `None` when it cannot be read.
fn content(root: &Path, file: &str) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let bytes = std::fs::read(root.join(file)).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    Some(hasher.finish())
}

fn ignored(patterns: &[String]) -> GlobSet {
    let mut set = GlobSetBuilder::new();
    for glob in patterns.iter().filter_map(|p| Glob::new(p).ok()) {
        set.add(glob);
    }
    set.build().unwrap_or_else(|_| GlobSet::empty())
}

impl BaseDiff {
    fn git(&self, root: &Path) -> Option<Git> {
        let open = || {
            let project = ProjectRef { id: String::new(), name: String::new(), root: root.to_path_buf(), is_git: root.join(".git").exists() };
            Git::open(root, &project)
        };
        self.git.get_or_init(open).clone()
    }

    /// Records `HEAD` and the dirty and untracked files as the base of the session's task; no repository or no commit leaves it without one.
    pub async fn begin(&self, root: &Path, session: &str, task: &str) {
        let key = (session.to_string(), task.to_string());
        let head = match self.git(root) {
            Some(git) => git.run(&["rev-parse", "--verify", "HEAD"]).await.ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            None => None,
        };
        let (Some(head), Some(git)) = (head, self.git(root)) else {
            lock(&self.bases).remove(&key);
            return;
        };
        let (diff, untracked) = (git.run(&["diff", "--name-only", &head]).await.unwrap_or_default(), git.run(&["ls-files", "--others", "--exclude-standard"]).await.unwrap_or_default());
        let dirty = listed(&diff).chain(listed(&untracked)).map(|f| { let c = content(root, &f); (f, c) }).collect();
        lock(&self.bases).insert(key, Base { head, dirty });
    }

    /// A new plan starts a new set of explained files.
    pub fn reset(&self, session: &str) {
        lock(&self.seen).remove(session);
    }

    /// The files of the session's earlier tasks together with `changed`.
    pub fn plan_files(&self, session: &str, changed: &[String]) -> Vec<String> {
        let mut all = lock(&self.seen).get(session).cloned().unwrap_or_default();
        all.extend(changed.iter().cloned());
        all.into_iter().collect()
    }

    /// Remembers the files a reviewed task explained, for the later tasks of the plan.
    pub fn explained(&self, session: &str, changed: &[String]) {
        lock(&self.seen).entry(session.to_string()).or_default().extend(changed.iter().cloned());
    }

    /// Compares what changed since the task's base (`git diff --name-only <base>`, untracked files; paths dirty at the start only if edited since) with the recorded edits.
    pub async fn check(&self, root: &Path, session: &str, task: &str, known: &[String], dirs: &[String], ignore: &[String]) -> Diff {
        let Some(git) = self.git(root) else {
            return if lock(&self.told).insert(session.to_string()) { Diff::NotGit } else { Diff::Skipped };
        };
        let Some(Base { head: base, dirty }) = lock(&self.bases).get(&(session.to_string(), task.to_string())).map(|b| Base { head: b.head.clone(), dirty: b.dirty.clone() }) else { return Diff::Skipped };
        let (Ok(diff), Ok(untracked)) = (git.run(&["diff", "--name-only", &base]).await, git.run(&["ls-files", "--others", "--exclude-standard"]).await) else {
            return Diff::Skipped;
        };
        let (skip, seen) = (ignored(ignore), lock(&self.seen).get(session).cloned().unwrap_or_default());
        let explained: HashSet<String> = known.iter().map(|f| norm(f, root)).chain(seen.iter().map(|f| norm(f, root))).collect();
        // A directory with or without its trailing slash covers the files below it.
        let dirs: Vec<String> = dirs.iter().map(|d| norm(d, root)).filter(|d| !d.is_empty()).map(|d| format!("{}/", d.trim_end_matches('/'))).collect();
        let mut files: Vec<String> = listed(&diff).chain(listed(&untracked)).collect();
        files.sort();
        files.dedup();
        // A path dirty before the task counts only if its content changed since.
        files.retain(|f| dirty.get(f).is_none_or(|before| *before != content(root, f)));
        files.retain(|f| !skip.is_match(f) && !explained.contains(f) && !dirs.iter().any(|d| f.starts_with(d.as_str())));
        if files.is_empty() { Diff::Clean } else { Diff::Unexplained(files) }
    }
}
