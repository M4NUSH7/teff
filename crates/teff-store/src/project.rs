//! Project root discovery, the main checkout, the project id and the library folder name.

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use crate::error::{Result, StoreError, io};
use crate::gitignore;
use crate::home::{TeffHome, path_hash};
use crate::library::Library;
use crate::new_id;
use crate::paths::{ID_FILE, StorePaths};

/// Folders the index never walks by default, so they do not count against `index.max_files`.
const UNCOUNTED_DIRS: [&str; 17] = [
    ".git", "target", "node_modules", "dist", "build", "out", "vendor", ".venv", "venv",
    "__pycache__", ".next", "coverage", ".scratch", ".teff", "evidence", "generated", ".cache",
];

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
    let (root, is_git) = root_of(launch_dir)?;
    let (main, linked_worktree) = main_checkout(&root);
    let no_store = |reason| Location::NoStore { reason, paths: StorePaths::at(home.no_store_dir(&main)) };
    if let Some(reason) = refusal(&main, is_git, home.user_home(), max_files) {
        return Ok(no_store(reason));
    }
    let paths = StorePaths::at(state_dir(&main));
    match make_store(&main, &paths, &Library::open(home)?) {
        Ok(id) => Ok(Location::Store(Located { paths, id, linked_worktree })),
        // A read-only checkout or one of another user still gets a session.
        Err(StoreError::Io { .. }) => Ok(no_store(format!("cannot make {}", paths.state().display()))),
        Err(e) => Err(e),
    }
}

/// Makes the store folders and the id file of `main`; returns the id the registry accepts.
fn make_store(main: &Path, paths: &StorePaths, library: &Library) -> Result<String> {
    for dir in [paths.blobs(), paths.handoffs()] {
        std::fs::create_dir_all(&dir).map_err(io("create", &dir))?;
    }
    keep_id(main, &fresh_id())?;
    library.claim(&id_of(main)?, main)
}

/// `project` as a folder that gets no store: its id comes from its path, whatever the folder holds.
pub fn without_store(project: ProjectRef) -> ProjectRef {
    let id = path_id(&main_checkout(&project.root).0);
    ProjectRef { id, ..project }
}

/// A project as found from a launch directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRef {
    /// Twelve lower-case hex characters: the id file of the main checkout, else the id its path gives.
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
    let (root, is_git) = root_of(launch_dir)?;
    Ok(ProjectRef {
        id: id_of(&main_checkout(&root).0)?,
        name: project_name(&root),
        root,
        is_git,
    })
}

/// The canonical project root of `launch_dir` and whether it holds `.git`.
fn root_of(launch_dir: &Path) -> Result<(PathBuf, bool)> {
    let launch = canonical(launch_dir)?;
    Ok(match launch.ancestors().find(|d| d.join(".git").exists()) {
        Some(dir) => (dir.to_path_buf(), true),
        None => (launch, false),
    })
}

/// The checkout that holds the store of `root`, and whether `root` is a linked worktree of it.
pub(crate) fn main_checkout(root: &Path) -> (PathBuf, bool) {
    match linked_main(root) {
        Some(main) => (main, true),
        None => (root.to_path_buf(), false),
    }
}

/// `gitdir:` of a `.git` file, then its `commondir`; `None` for anything else, a bare repository included.
fn linked_main(root: &Path) -> Option<PathBuf> {
    let link = std::fs::read_to_string(root.join(".git")).ok()?;
    let git_dir = root.join(link.trim().strip_prefix("gitdir:")?.trim());
    let common = std::fs::read_to_string(git_dir.join("commondir")).ok()?;
    let common = canonical(&git_dir.join(common.trim())).ok()?;
    let main = common.parent()?;
    (common.file_name()? == ".git").then(|| main.to_path_buf())
}

pub(crate) fn state_dir(main: &Path) -> PathBuf {
    main.join(".teff").join("state")
}

pub(crate) fn is_user_home(dir: &Path, user_home: Option<&Path>) -> bool {
    user_home.and_then(|h| canonical(h).ok()).is_some_and(|h| h == dir)
}

/// Why `main` gets no store, in the words of the index guard.
fn refusal(main: &Path, is_git: bool, user_home: Option<&Path>, max_files: usize) -> Option<String> {
    if is_user_home(main, user_home) {
        Some("home folder".to_string())
    } else if main.parent().is_none() {
        Some("drive root".to_string())
    } else if !is_git && max_files > 0 && holds_more_than(main, max_files) {
        Some(format!("no git and more than {max_files} files"))
    } else {
        None
    }
}

/// Whether `root` holds more than `cap` files; the walk stops there and follows no link.
fn holds_more_than(root: &Path, cap: usize) -> bool {
    let mut open = vec![root.to_path_buf()];
    let mut files = 0;
    while let Some(dir) = open.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() && !entry.file_name().to_str().is_some_and(|n| UNCOUNTED_DIRS.contains(&n)) {
                open.push(entry.path());
            } else if kind.is_file() {
                files += 1;
                if files > cap {
                    return true;
                }
            }
        }
    }
    false
}

/// The last twelve hex characters of a UUID v7, its random tail.
fn fresh_id() -> String {
    let id = new_id();
    id[id.len() - 12..].to_string()
}

/// The first twelve hex characters of the path hash of `main`, the same in every process.
fn path_id(main: &Path) -> String {
    hex(&path_hash(main)[..6])
}

// [SOT:store:project-id] The id file of `main`; without one, the id its path gives.
pub(crate) fn id_of(main: &Path) -> Result<String> {
    let file = state_dir(main).join(ID_FILE);
    match std::fs::read_to_string(&file) {
        Ok(text) => {
            let id = text.trim();
            if id.len() == 12 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                Ok(id.to_string())
            } else {
                Err(StoreError::Invalid(format!("not a project id: {}", file.display())))
            }
        }
        // `.teff` being a plain file means there is no id file either.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(path_id(main)),
        Err(e) => Err(io("read", &file)(e)),
    }
}

/// Whether the id file under `main` still says `id`.
pub(crate) fn holds_id(main: &Path, id: &str) -> bool {
    std::fs::read_to_string(state_dir(main).join(ID_FILE)).is_ok_and(|text| text.trim() == id)
}

/// Makes the state folder of `main` with its ignore line; `id` is written only where no id file is.
pub(crate) fn keep_id(main: &Path, id: &str) -> Result<()> {
    let state = state_dir(main);
    std::fs::create_dir_all(&state).map_err(io("create", &state))?;
    gitignore::ignore_state(&main.join(".teff"))?;
    let file = state.join(ID_FILE);
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&file) {
        Ok(mut new) => new.write_all(format!("{id}\n").as_bytes()).map_err(io("write", &file)),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(io("create", &file)(e)),
    }
}

/// Replaces the id file of a copied folder with a new id.
pub(crate) fn renew_id(main: &Path) -> Result<String> {
    let id = fresh_id();
    let state = state_dir(main);
    std::fs::create_dir_all(&state).map_err(io("create", &state))?;
    let file = state.join(ID_FILE);
    std::fs::write(&file, format!("{id}\n")).map_err(io("write", &file))?;
    Ok(id)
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
