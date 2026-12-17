//! Whether a file and line named in a report exist.

use std::path::{Component, Path, PathBuf};

/// What a check of one cited place found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cite {
    Ok,
    NoFile,
    NoLine,
    Outside,
}

/// A file over this size is only checked for existing.
const READ_CAP: u64 = 5 * 1024 * 1024;

// The path with `.` and `..` resolved by name, without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

// [SOT:kernel:cites] Checks a cited file, and its 1-based line, under the project root.
pub fn check(root: &Path, file: &str, line: Option<usize>) -> Cite {
    if file.trim().is_empty() {
        return Cite::NoFile;
    }
    let real_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let joined = normalize(&root.join(file));
    if !joined.starts_with(normalize(root)) && !joined.starts_with(&real_root) {
        return Cite::Outside;
    }
    let Ok(real) = joined.canonicalize() else { return Cite::NoFile };
    if !real.starts_with(&real_root) {
        return Cite::Outside;
    }
    let Ok(meta) = std::fs::metadata(&real) else { return Cite::NoFile };
    let Some(n) = line else { return Cite::Ok };
    if meta.is_dir() || n == 0 {
        return Cite::NoLine;
    }
    if meta.len() > READ_CAP {
        return Cite::Ok;
    }
    let Ok(bytes) = std::fs::read(&real) else { return Cite::Ok };
    let Ok(text) = String::from_utf8(bytes) else { return Cite::Ok };
    if n <= text.lines().count() { Cite::Ok } else { Cite::NoLine }
}
