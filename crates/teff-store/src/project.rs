//! Project root discovery, the project id and the library folder name.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::{Result, io};
use crate::home::TeffHome;
use crate::paths::StorePaths;

/// Where the store of a launch directory is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Located {
    pub paths: StorePaths,
    /// Twelve lower-case hex characters, read from the id file.
    pub id: String,
    pub linked_worktree: bool,
}

/// What [`locate`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Location {
    Store(Located),
    /// No store belongs in this folder; `paths` is the fallback under the library.
    NoStore { reason: String, paths: StorePaths },
}

// [SOT:store:locate] The store of a launch directory: the main checkout's state folder, or a refusal.
pub fn locate(launch_dir: &Path, home: &TeffHome, max_files: usize) -> Result<Location> {
    let _ = (launch_dir, home, max_files);
    unimplemented!("54-01: locate")
}

/// A project as found from a launch directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRef {
    /// First eight hex characters of the SHA-256 of the canonical root.
    pub id: String,
    pub name: String,
    pub root: PathBuf,
    pub is_git: bool,
}

impl ProjectRef {
    /// `<name>-<id>`, the folder under `library/`.
    pub fn folder_name(&self) -> String {
        folder_name(&self.name, &self.id)
    }
}

/// Walks up from `launch_dir` to the first directory holding `.git` (directory or file).
/// Without one, the launch directory itself is the root. No `git` executable is called.
pub fn discover(launch_dir: &Path) -> Result<ProjectRef> {
    let launch = canonical(launch_dir)?;
    let (root, is_git) = match launch.ancestors().find(|d| d.join(".git").exists()) {
        Some(dir) => (dir.to_path_buf(), true),
        None => (launch, false),
    };
    Ok(ProjectRef {
        id: project_id(&root),
        name: project_name(&root),
        root,
        is_git,
    })
}

/// SHA-256 over the UTF-8 bytes of the canonical root, first eight lowercase hex characters.
pub fn project_id(canonical_root: &Path) -> String {
    let digest = Sha256::digest(canonical_root.to_string_lossy().as_bytes());
    hex(&digest[..4])
}

/// The root's final component, lowercased, runs outside `[a-z0-9]` collapsed to one `-`.
pub fn project_name(root: &Path) -> String {
    let last = root
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut out = String::with_capacity(last.len());
    for c in last.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() {
        "project".to_string()
    } else {
        out.to_string()
    }
}

pub fn folder_name(name: &str, id: &str) -> String {
    format!("{name}-{id}")
}

const ID_PREFIX: &str = "proj:";

// [SOT:nav:typed-project-id] A project id is shown as `proj:<id>` and read with or without the prefix.
pub fn shown(id: &str) -> String {
    format!("{ID_PREFIX}{id}")
}

/// `text` without a leading `proj:`; any other text is returned as is.
pub fn strip(text: &str) -> &str {
    text.strip_prefix(ID_PREFIX).unwrap_or(text)
}

/// `std::fs::canonicalize` without the Windows verbatim prefix.
pub fn canonical(path: &Path) -> Result<PathBuf> {
    let c = std::fs::canonicalize(path).map_err(io("canonicalize", path))?;
    Ok(PathBuf::from(strip_verbatim(&c.to_string_lossy())))
}

/// `\\?\C:\x` becomes `C:\x`, `\\?\UNC\h\s` becomes `\\h\s`; anything else is unchanged.
pub fn strip_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        path.to_string()
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_prefix_is_stripped() {
        assert_eq!(strip_verbatim(r"\\?\C:\x\y"), r"C:\x\y");
        assert_eq!(strip_verbatim(r"\\?\UNC\host\share\d"), r"\\host\share\d");
        assert_eq!(strip_verbatim(r"C:\x"), r"C:\x");
        assert_eq!(strip_verbatim("/home/u/x"), "/home/u/x");
    }

    #[test]
    fn names_are_slugs() {
        assert_eq!(project_name(Path::new("/a/Terminal CLI")), "terminal-cli");
        assert_eq!(project_name(Path::new("/a/__My..Repo__")), "my-repo");
        assert_eq!(project_name(Path::new("/a/日本")), "project");
        assert_eq!(project_name(Path::new("/")), "project");
    }
}
