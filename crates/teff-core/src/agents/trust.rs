//! The pin over a project's agent files: a changed byte asks for approval again.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::config::{ConfigError, Library, ProjectRef, Result, TrustState};

// [SOT:agents:trust] The pin's file name in the library; `state` compares the agents folder with it.
pub const AGENT_PIN: &str = "agents-trust";

/// The folder of a project's agent files.
pub(super) fn project_dir(project_root: &Path) -> PathBuf {
    project_root.join(".teff").join("agents")
}

/// The `*.toml` files of the project folder by name; the same set `files::load_dir` reads.
fn read(project_root: &Path) -> BTreeMap<String, Vec<u8>> {
    let Ok(entries) = std::fs::read_dir(project_dir(project_root)) else { return BTreeMap::new() };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.extension().is_some_and(|ext| ext == "toml") && p.is_file())
        .filter_map(|p| Some((p.file_name()?.to_string_lossy().into_owned(), std::fs::read(&p).unwrap_or_default())))
        .collect()
}

fn digest(files: &BTreeMap<String, Vec<u8>>) -> String {
    let mut h = Sha256::new();
    for (name, bytes) in files {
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
    let files = read(project_root);
    (!files.is_empty()).then(|| digest(&files))
}

/// `NotNeeded` with no project agent file, `Trusted` when the hash is the pin, else `NeedsApproval` with one line per file.
pub fn state(library: &Library, project: &ProjectRef) -> Result<TrustState> {
    let files = read(&project.root);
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
    let Some(hash) = hash(&project.root) else {
        return Err(ConfigError::Invalid { path: project_dir(&project.root), message: "no agent file to approve".into() });
    };
    library.touch(project)?;
    library.pin(&project.id, AGENT_PIN, &hash)?;
    Ok(hash)
}
