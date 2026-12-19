//! Content hashes taken from git for clean tracked files.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::AtomicU64;

use teff_store::ProjectRef;

use super::extract::Extracted;
use super::parse_cache::{EXTRACTOR_VERSION, ParseCache, key};
use super::walk::{IndexOptions, StatFile, stat_one};
use crate::git::Git;

// [SOT:nav:git-blob] Relative path to git blob id for every tracked file the working tree has not changed; `None` when git cannot answer.
pub async fn tracked_clean(git: &Git, _root: &Path) -> Option<HashMap<String, String>> {
    let staged = git.ls_files_staged().await.ok()?;
    let modified = git.ls_files_modified().await.ok()?;
    let modified: HashSet<&str> = modified.split('\0').collect();
    let mut map = HashMap::new();
    for record in staged.split('\0') {
        let Some((meta, path)) = record.split_once('\t') else {
            continue;
        };
        let mut fields = meta.split(' ');
        let (Some(mode), Some(blob), Some("0")) = (fields.next(), fields.next(), fields.next()) else {
            continue;
        };
        // Symlinks and submodules are not file contents.
        if !matches!(mode, "120000" | "160000") && !modified.contains(path) {
            map.insert(path.to_string(), blob.to_string());
        }
    }
    Some(map)
}

/// [`tracked_clean`] for the sync build loops, on its own thread so it also works inside a tokio runtime.
fn tracked_clean_blocking(root: &Path, is_git: bool) -> Option<HashMap<String, String>> {
    if !is_git {
        return None;
    }
    let project = ProjectRef { id: "00000000".into(), name: String::new(), root: root.to_path_buf(), is_git: true };
    std::thread::scope(|scope| {
        let call = scope.spawn(|| -> Option<HashMap<String, String>> {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
            let git = Git::open(root, &project)?;
            runtime.block_on(tracked_clean(&git, root))
        });
        call.join().ok().flatten()
    })
}

/// The branch, head commit and path-to-blob map of the checkout at `root`.
pub(crate) fn view_snapshot(root: &Path, is_git: bool) -> Option<(String, String, HashMap<String, String>)> {
    if !is_git {
        return None;
    }
    let project = ProjectRef { id: "00000000".into(), name: String::new(), root: root.to_path_buf(), is_git: true };
    std::thread::scope(|scope| {
        let call = scope.spawn(|| -> Option<(String, String, HashMap<String, String>)> {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
            let git = Git::open(root, &project)?;
            runtime.block_on(async {
                let mut map = tracked_clean(&git, root).await?;
                let format = crate::links::blob::object_format(root);
                let modified = git.ls_files_modified().await.ok()?;
                for path in modified.split('\0').filter(|p| !p.is_empty()) {
                    let full = root.join(path);
                    match std::fs::read(&full) {
                        Ok(bytes) if full.is_file() => {
                            map.insert(path.to_string(), crate::links::blob::blob_of(&bytes, format));
                        }
                        _ => {
                            map.remove(path);
                        }
                    }
                }
                let untracked = git.run(&["ls-files", "--others", "--exclude-standard"]).await.ok()?;
                for path in untracked.lines().map(str::trim).filter(|p| !p.is_empty()) {
                    let full = root.join(path);
                    if let Ok(bytes) = std::fs::read(&full)
                        && full.is_file()
                    {
                        map.insert(path.to_string(), crate::links::blob::blob_of(&bytes, format));
                    }
                }
                map.retain(|path, _| root.join(path).is_file());
                let branch = git.current_branch().await.ok().flatten().unwrap_or_default();
                let head = git.run(&["rev-parse", "--verify", "HEAD"]).await.ok().unwrap_or_default().trim().to_string();
                Some((branch, head, map))
            })
        });
        call.join().ok().flatten()
    })
}

/// Cache key of the size and line count of one content, which a row needs when its file is not read.
fn shape_key(hash: &str) -> String {
    format!("shape:{hash}")
}

/// What the cache holds for a clean tracked file.
pub(crate) struct Cached {
    pub hash: String,
    pub lines: u32,
    pub extracted: Extracted,
}

/// The blob map of one build with the cache it links into.
pub(crate) struct Blobs<'a> {
    root: &'a Path,
    opts: &'a IndexOptions,
    cache: &'a ParseCache,
    map: HashMap<String, String>,
}

impl<'a> Blobs<'a> {
    /// Asks git once and keeps the paths of `files`, the ones with no valid row; empty when git cannot answer.
    pub(crate) fn load<'f>(
        root: &'a Path,
        opts: &'a IndexOptions,
        cache: &'a ParseCache,
        is_git: bool,
        files: impl Iterator<Item = &'f StatFile>,
    ) -> Self {
        let mut clean = tracked_clean_blocking(root, is_git).unwrap_or_default();
        let map = files.filter_map(|f| clean.remove_entry(&f.rel)).collect();
        Self { root, opts, cache, map }
    }

    /// The git blob id linked to `rel`, when git gave one.
    pub(crate) fn blob(&self, rel: &str) -> Option<String> {
        self.map.get(rel).cloned()
    }

    /// The hash and extraction of `f` without reading it; a size other than the linked one (line endings) is a miss.
    pub(crate) fn cached(&self, f: &StatFile) -> Option<Cached> {
        let hash = self.cache.lookup(self.map.get(&f.rel)?)?;
        let shape = self.cache.lookup(&shape_key(&hash))?;
        let (size, lines) = shape.split_once(' ')?;
        if size.parse() != Ok(f.size) {
            return None;
        }
        let extraction = self.cache.get(&key(EXTRACTOR_VERSION, f.lang, &hash))?;
        Some(Cached { lines: lines.parse().ok()?, hash, extracted: extraction.0 })
    }

    /// Links the blob of `f` to the hash just read, unless the file changed since the walk that preceded the map.
    pub(crate) fn link(&self, f: &StatFile, hash: &str, lines: u32) {
        let Some(blob) = self.map.get(&f.rel) else {
            return;
        };
        let unchanged = stat_one(self.root, &f.rel, self.opts, &AtomicU64::new(0))
            .is_some_and(|now| now.mtime == f.mtime && now.size == f.size);
        if unchanged {
            self.cache.link(&shape_key(hash), &format!("{} {lines}", f.size));
            self.cache.link(blob, hash);
        }
    }
}
