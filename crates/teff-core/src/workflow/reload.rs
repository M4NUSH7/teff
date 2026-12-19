//! Reloads the workflow files at the start of a user turn when one changed, never in the middle of a turn.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

use crate::config::schema::presets::DEFAULT_PRESET;
use crate::config::{self, Library, ProjectRef, Settings, Sources, TeffHome};
use crate::engine::{Shared, changed_keys};
use crate::protocol::{Event, Role};

/// The files of one session and the fingerprint of what was last read.
pub struct ReloadState {
    pub home: TeffHome,
    pub project: ProjectRef,
    pub fingerprint: Mutex<String>,
}

impl ReloadState {
    /// The state of a session that starts now, holding the start-up fingerprint.
    pub fn new(home: TeffHome, project: ProjectRef) -> Self {
        let fingerprint = Mutex::new(fingerprint(home.root(), &project.root));
        ReloadState { home, project, fingerprint }
    }
}

/// The teff home of the session; `Shared::folder` is the project's state folder and does not lead to it.
pub(crate) fn session_home(shared: &Shared) -> Option<TeffHome> {
    shared.get::<ReloadState>().map(|state| state.home.clone())
}

/// What one boundary did: the settings were reloaded (`problem` is `None`) or the load failed and the old ones stay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reloaded {
    pub preset: String,
    /// Up to five changed keys; empty after a failed load.
    pub keys: Vec<String>,
    pub problem: Option<String>,
    /// The load warnings of the successful load; empty after a failed one.
    pub warnings: Vec<String>,
}

impl Reloaded {
    /// The `Event::Status` the turn start shows: `reloaded` or `reload failed`.
    pub fn event(&self) -> Event {
        let (verb, reason) = match &self.problem {
            None => ("reloaded", Some(self.keys.join(", ")).filter(|keys| !keys.is_empty())),
            Some(problem) => ("reload failed", Some(problem.clone())),
        };
        Event::Status {
            role: Role::Orchestrator,
            task: None,
            verb: verb.into(),
            target: format!("workflow {}", self.preset),
            reason,
        }
    }
}

// [SOT:workflow:reload] SHA-256 over the sorted `(path, bytes)` of the workflow files of the home and the project.
pub fn fingerprint(home_root: &Path, project_root: &Path) -> String {
    let project_dir = project_root.join(".teff");
    let mut paths: Vec<PathBuf> = vec![home_root.join("workflow.toml"), project_dir.join("workflow.toml")];
    for dir in [home_root.join("workflows"), project_dir.join("workflows")] {
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        paths.extend(entries.map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "toml")));
    }
    paths.sort();
    let mut h = Sha256::new();
    for path in paths {
        // A missing file (or a folder) cannot be read and is skipped.
        let Ok(bytes) = std::fs::read(&path) else { continue };
        h.update(path.to_string_lossy().as_bytes());
        h.update([0]);
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    h.finalize().iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Compares the fingerprint with the stored one; a change reloads the settings once, an equal one costs one hash.
pub fn at_boundary(shared: &Shared, state: &ReloadState) -> Option<Reloaded> {
    let now = fingerprint(state.home.root(), &state.project.root);
    {
        let mut stored = state.fingerprint.lock().unwrap_or_else(|p| p.into_inner());
        if *stored == now {
            return None;
        }
        // Stored before the load, so a broken file is not retried until it changes again.
        *stored = now;
    }
    Some(match load(state) {
        Ok((settings, sources)) => {
            let preset = preset_name(&settings, &sources);
            let warnings = settings.warnings.clone();
            let settings = Arc::new(settings);
            let previous = shared.swap_loaded(settings.clone());
            let mut keys = changed_keys(&previous, &settings);
            keys.truncate(5);
            shared.models.reload(settings);
            Reloaded { preset, keys, problem: None, warnings }
        }
        Err(problem) => Reloaded { preset: DEFAULT_PRESET.into(), keys: Vec::new(), problem: Some(problem), warnings: Vec::new() },
    })
}

/// The load of `Turn::reload_changed`, provider check included.
fn load(state: &ReloadState) -> Result<(Settings, Sources), String> {
    let library = Library::open(&state.home).map_err(|e| e.to_string())?;
    let (settings, sources) = config::load_with_sources(&state.home, &state.project, &library, &state.project.root)
        .map_err(|e| e.to_string())?;
    crate::providers::registry(&settings.config, teff_provider::catalogue::embedded()).map_err(|e| e.to_string())?;
    Ok((settings, sources))
}

/// The preset that set a value, else the default one.
fn preset_name(settings: &Settings, sources: &Sources) -> String {
    config::leaves(settings, sources)
        .iter()
        .find_map(|leaf| leaf.source.strip_prefix("preset "))
        .unwrap_or(DEFAULT_PRESET)
        .to_string()
}
