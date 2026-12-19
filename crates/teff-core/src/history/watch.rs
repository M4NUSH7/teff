//! Notices what happened to the repository since the last look.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::git::runner::LOG_FORMAT;

/// The names `[index.history] on` accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Start,
    Commit,
    Merge,
    Checkout,
    Push,
    Idle,
}

impl Event {
    pub fn name(self) -> &'static str {
        match self {
            Event::Start => "start",
            Event::Commit => "commit",
            Event::Merge => "merge",
            Event::Checkout => "checkout",
            Event::Push => "push",
            Event::Idle => "idle",
        }
    }
}

/// What the last poll saw of one checkout.
pub struct WatchState {
    pub root: PathBuf,
    snap: Snap,
}

struct Snap {
    head_raw: String,
    branch: Option<String>,
    head: Option<String>,
    heads: BTreeMap<String, String>,
    remotes: BTreeMap<String, String>,
    packed: Vec<u8>,
    head_time: Option<SystemTime>,
    packed_time: Option<SystemTime>,
    heads_time: Option<SystemTime>,
    remotes_time: Option<SystemTime>,
}

impl WatchState {
    pub fn open(root: &Path) -> WatchState {
        WatchState {
            root: root.to_path_buf(),
            snap: Snap::take(root),
        }
    }
}

// [SOT:history:watch] The events since the last call.
pub fn poll(state: &mut WatchState) -> Vec<Event> {
    let next = Snap::take(&state.root);
    let old = &state.snap;
    if old.head_raw == next.head_raw
        && old.heads == next.heads
        && old.remotes == next.remotes
        && old.packed == next.packed
        && old.head_time == next.head_time
        && old.packed_time == next.packed_time
        && old.heads_time == next.heads_time
        && old.remotes_time == next.remotes_time
    {
        return Vec::new();
    }
    let mut events = Vec::new();
    if old.branch != next.branch || (next.branch.is_none() && old.head_raw != next.head_raw) {
        events.push(Event::Checkout);
    } else if old.head != next.head {
        let merge = next.head.as_deref().is_some_and(|sha| parent_count(&state.root, sha) >= 2);
        events.push(if merge { Event::Merge } else { Event::Commit });
    }
    if old.remotes != next.remotes {
        events.push(Event::Push);
    }
    state.snap = next;
    events
}

impl Snap {
    fn empty() -> Snap {
        Snap {
            head_raw: String::new(),
            branch: None,
            head: None,
            heads: BTreeMap::new(),
            remotes: BTreeMap::new(),
            packed: Vec::new(),
            head_time: None,
            packed_time: None,
            heads_time: None,
            remotes_time: None,
        }
    }

    fn take(root: &Path) -> Snap {
        let Some((own, dir)) = git_dirs(root) else {
            return Snap::empty();
        };
        let head_raw = std::fs::read_to_string(own.join("HEAD")).unwrap_or_default();
        let (branch, head) = resolve_head(&dir, head_raw.trim());
        let packed = std::fs::read(dir.join("packed-refs")).unwrap_or_default();
        let heads_dir = dir.join("refs").join("heads");
        let remotes_dir = dir.join("refs").join("remotes");
        let mut heads = BTreeMap::new();
        fill_refs(&heads_dir, &heads_dir, &mut heads);
        let mut remotes = BTreeMap::new();
        fill_refs(&remotes_dir, &remotes_dir, &mut remotes);
        Snap {
            head_raw,
            branch,
            head,
            heads,
            remotes,
            packed,
            head_time: mtime(&own.join("HEAD")),
            packed_time: mtime(&dir.join("packed-refs")),
            heads_time: mtime(&heads_dir),
            remotes_time: mtime(&remotes_dir),
        }
    }
}

/// The git dir the checkouts share: refs, `packed-refs` and `shallow`.
pub(crate) fn git_dir(root: &Path) -> Option<PathBuf> {
    git_dirs(root).map(|(_, common)| common)
}

/// This checkout's own git dir, which holds its `HEAD`, and the shared one.
fn git_dirs(root: &Path) -> Option<(PathBuf, PathBuf)> {
    let dot = root.join(".git");
    if dot.is_dir() {
        return Some((dot.clone(), dot));
    }
    if dot.is_file() {
        let text = std::fs::read_to_string(&dot).ok()?;
        let rel = text.trim().strip_prefix("gitdir:")?.trim();
        let path = if Path::new(rel).is_absolute() {
            PathBuf::from(rel)
        } else {
            root.join(rel)
        };
        if let Ok(text) = std::fs::read_to_string(path.join("commondir")) {
            let rel = text.trim();
            let base = if Path::new(rel).is_absolute() {
                PathBuf::from(rel)
            } else {
                path.join(rel)
            };
            if base.is_dir() {
                return Some((path, base));
            }
        }
        return Some((path.clone(), path));
    }
    None
}

fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

fn fill_refs(dir: &Path, base: &Path, out: &mut BTreeMap<String, String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            fill_refs(&path, base, out);
        } else if let Ok(text) = std::fs::read_to_string(&path)
            && let Ok(rel) = path.strip_prefix(base)
        {
            out.insert(rel.to_string_lossy().replace('\\', "/"), text.trim().to_string());
        }
    }
}

fn resolve_head(dir: &Path, head: &str) -> (Option<String>, Option<String>) {
    if let Some(reference) = head.strip_prefix("ref:") {
        let reference = reference.trim();
        let branch = reference
            .strip_prefix("refs/heads/")
            .map(str::to_string);
        (branch, read_ref(dir, reference))
    } else if !head.is_empty() {
        (None, Some(head.to_string()))
    } else {
        (None, None)
    }
}

fn read_ref(dir: &Path, reference: &str) -> Option<String> {
    if let Ok(text) = std::fs::read_to_string(dir.join(reference)) {
        let sha = text.trim();
        if !sha.is_empty() {
            return Some(sha.to_string());
        }
    }
    let packed = std::fs::read_to_string(dir.join("packed-refs")).ok()?;
    for line in packed.lines() {
        if line.starts_with(['#', '^']) {
            continue;
        }
        if let Some((sha, name)) = line.split_once(' ')
            && name.trim() == reference
        {
            return Some(sha.trim().to_string());
        }
    }
    None
}

fn parent_count(root: &Path, sha: &str) -> usize {
    let Ok(out) = crate::memory::dig::git_output(
        root,
        &[
            "log",
            "--no-ext-diff",
            "--no-textconv",
            "--raw",
            "--numstat",
            "-M",
            "-z",
            "--no-abbrev",
            LOG_FORMAT,
            "--max-count=1",
            sha,
        ],
    ) else {
        return 1;
    };
    let Some((_, rest)) = out.split_once('\0') else {
        return 1;
    };
    let Some((parents, _)) = rest.split_once('\0') else {
        return 1;
    };
    parents.split_whitespace().count()
}
