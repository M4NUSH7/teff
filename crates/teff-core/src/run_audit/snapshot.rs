//! Dirty-tree snapshots taken around a writer: path to content hash.

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::git::Git;

/// Files over this size hash their length and modified time instead of their content.
const HASH_MAX: u64 = 8 * 1024 * 1024;
const GONE: &str = "gone";

// [SOT:audit:snapshot] The dirty paths of the project with a content hash each; `git: false` when nothing could be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Path to SHA-256 hex, or `gone` for a deleted file.
    pub files: BTreeMap<String, String>,
    pub git: bool,
}

impl Snapshot {
    /// A snapshot that could not be taken: no repository, a refused or failed git call, or an unreadable file.
    pub fn unavailable() -> Snapshot {
        Snapshot::default()
    }

    /// The dirty paths of the repository at `root`; one `git status` through `Git::dirty`.
    pub async fn take(git: Option<&Git>, root: &Path) -> Snapshot {
        let Some(git) = git else { return Snapshot::unavailable() };
        let Ok(paths) = git.dirty().await else { return Snapshot::unavailable() };
        let root = root.to_path_buf();
        tokio::task::spawn_blocking(move || Snapshot::of_paths(&root, &paths)).await.unwrap_or_default()
    }

    /// Hashes `paths` under `root`; one unreadable file makes the whole snapshot unavailable.
    pub fn of_paths(root: &Path, paths: &[String]) -> Snapshot {
        let mut files = BTreeMap::new();
        for path in paths {
            if path.split(['/', '\\']).any(|part| part == "..") {
                continue;
            }
            match hash_of(&root.join(path)) {
                Ok(hash) => {
                    files.insert(path.clone(), hash);
                }
                Err(_) => return Snapshot::unavailable(),
            }
        }
        Snapshot { files, git: true }
    }

    /// Sorted paths whose entry differs from `before` or appears, or vanishes, since.
    pub fn changed_since(&self, before: &Snapshot) -> Vec<String> {
        if !self.git || !before.git {
            return Vec::new();
        }
        let mut changed: BTreeSet<&String> = self.files.iter().filter(|(p, h)| before.files.get(*p) != Some(*h)).map(|(p, _)| p).collect();
        changed.extend(before.files.keys().filter(|p| !self.files.contains_key(*p)));
        changed.into_iter().cloned().collect()
    }
}

fn hash_of(full: &Path) -> std::io::Result<String> {
    let meta = match std::fs::symlink_metadata(full) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(GONE.into()),
        Err(e) => return Err(e),
    };
    if meta.is_dir() {
        return Ok("dir".into());
    }
    if meta.is_symlink() {
        return Ok(format!("link:{}", std::fs::read_link(full)?.display()));
    }
    if meta.len() > HASH_MAX {
        let modified = meta.modified()?.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        return Ok(format!("len:{}:{modified}", meta.len()));
    }
    let data = match std::fs::read(full) {
        Ok(data) => data,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(GONE.into()),
        Err(e) => return Err(e),
    };
    Ok(Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect())
}
