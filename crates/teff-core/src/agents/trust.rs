//! The pin over a project's agent files: a changed byte asks for approval again.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::config::{ConfigError, Library, ProjectRef, Result, TeffHome, TrustState};

// [SOT:agents:trust] The pin's file name in the library; `state` compares the agents folder with it.
pub const AGENT_PIN: &str = "agents-trust";

/// The folder of a project's agent files.
pub(super) fn project_dir(project_root: &Path) -> PathBuf {
    project_root.join(".teff").join("agents")
}

/// Project agent files by name; `None` is a file that could not be read.
pub(super) type Files = BTreeMap<String, Option<Vec<u8>>>;

/// The `*.toml` files of the project folder; the same set `files::load_dir` reads.
pub(super) fn read(project_root: &Path) -> std::io::Result<Files> {
    Ok(std::fs::read_dir(project_dir(project_root))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "toml") && p.is_file())
        .filter_map(|p| Some((p.file_name()?.to_string_lossy().into_owned(), std::fs::read(&p).ok())))
        .collect())
}

fn digest(files: &Files) -> String {
    let mut h = Sha256::new();
    for (name, bytes) in files {
        let bytes = bytes.as_deref().unwrap_or_default();
        h.update(name.as_bytes());
        h.update([0]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    h.finalize().iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// SHA-256 over the sorted `(file name, bytes)` of the `*.toml` files of `<project_root>/.teff/agents/`; `None` when there is none.
pub fn hash(project_root: &Path) -> Option<String> {
    let files = read(project_root).unwrap_or_default();
    (!files.is_empty()).then(|| digest(&files))
}

/// Whether the bytes about to be applied are still the pinned ones; with no pin row the caller's decision stands.
pub(super) fn covers(home_root: &Path, project_root: &Path, files: &Files) -> bool {
    let pin = || -> Option<Option<String>> {
        let project = teff_store::project::discover(project_root).ok()?;
        Library::open(&TeffHome::at(home_root)).ok()?.pinned(&project.id, AGENT_PIN).ok()
    };
    // A library that cannot be read fails closed.
    pin().is_some_and(|pin| pin.is_none_or(|pin| pin == digest(files)))
}

/// `NotNeeded` with no project agent file, `Trusted` when the hash is the pin, else `NeedsApproval` with one line per file.
pub fn state(library: &Library, project: &ProjectRef) -> Result<TrustState> {
    let files = read(&project.root).unwrap_or_default();
    if files.is_empty() {
        return Ok(TrustState::NotNeeded);
    }
    if library.pinned(&project.id, AGENT_PIN)?.as_deref() == Some(digest(&files).as_str()) {
        return Ok(TrustState::Trusted);
    }
    Ok(TrustState::NeedsApproval { summary: files.keys().map(|name| format!("agent file .teff/agents/{name}")).collect() })
}

/// Pins the current hash for the project and returns it.
pub fn approve(library: &Library, project: &ProjectRef) -> Result<String> {
    approve_files(library, project, &read(&project.root).unwrap_or_default())
}

/// Pins the hash of `files`, the bytes the user was shown, not of what is on disk now.
pub(super) fn approve_files(library: &Library, project: &ProjectRef, files: &Files) -> Result<String> {
    if files.is_empty() {
        return Err(ConfigError::Invalid { path: project_dir(&project.root), message: "no agent file to approve".into() });
    }
    let hash = digest(files);
    library.touch(project)?;
    library.pin(&project.id, AGENT_PIN, &hash)?;
    Ok(hash)
}
