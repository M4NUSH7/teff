//! [SOT:index:guard] Never indexed: indexing off, the home folder, a drive root, or a big folder without git.

use std::path::Path;

use super::walk::count_files;

/// What to do with a project root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Index,
    /// No index is opened; `state` is `off` or `skipped`, `reason` is shown by `/context`, `note` is the user line.
    Skip {
        state: &'static str,
        reason: String,
        note: String,
    },
}

fn skip(root: &Path, reason: &str) -> Verdict {
    Verdict::Skip {
        state: "skipped",
        reason: reason.to_string(),
        note: format!(
            "Not indexing {} ({reason}); open teff inside a project",
            root.display()
        ),
    }
}

/// Decides whether `root` is indexed; the file count stops at `max_files + 1` (0 = no limit).
pub fn check_root(
    root: &Path,
    is_git: bool,
    enabled: bool,
    max_files: u64,
    home: Option<&Path>,
) -> Verdict {
    match check_cheap(root, enabled, home) {
        Verdict::Index => check_count(root, is_git, max_files),
        skipped => skipped,
    }
}

/// The checks that touch no folder contents: indexing off, the home folder, a drive root.
pub fn check_cheap(root: &Path, enabled: bool, home: Option<&Path>) -> Verdict {
    if !enabled {
        return Verdict::Skip {
            state: "off",
            reason: "index.enabled is false".into(),
            note: "Code index is off (index.enabled is false)".into(),
        };
    }
    let canon = teff_store::project::canonical(root).unwrap_or_else(|_| root.to_path_buf());
    let home = home.and_then(|h| teff_store::project::canonical(h).ok());
    if home.as_deref() == Some(canon.as_path()) {
        return skip(&canon, "home folder");
    }
    if canon.parent().is_none() {
        return skip(&canon, "drive root");
    }
    Verdict::Index
}

/// The big-folder check: a folder without git and more than `max_files` files is skipped; it walks, so keep it off the async runtime.
pub fn check_count(root: &Path, is_git: bool, max_files: u64) -> Verdict {
    let canon = teff_store::project::canonical(root).unwrap_or_else(|_| root.to_path_buf());
    if !is_git && max_files > 0 && count_files(&canon, max_files) > max_files {
        return skip(&canon, &format!("no git and more than {max_files} files"));
    }
    Verdict::Index
}
