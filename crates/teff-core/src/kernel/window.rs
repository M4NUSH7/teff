//! The context window of a model whose catalogue entry has none, learned from the calls.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use teff_provider::ModelEntry;
use teff_provider::fallback::ModelKey;

use crate::engine::Shared;

// [SOT:kernel:window] Catalogue window when above 0, else the learned one, else the assumed one.
pub fn effective_window(catalogue: u64, learned: Option<u64>, assumed: u64) -> u64 {
    if catalogue > 0 { catalogue } else { learned.unwrap_or(assumed) }
}

// [SOT:kernel:window] `windows.json` in the cache folder, `provider/model` to tokens.
#[derive(Debug)]
pub struct WindowStore {
    path: PathBuf,
    values: BTreeMap<String, u64>,
}

impl WindowStore {
    /// The store in `<dir>/windows.json`; a missing file is empty, an unreadable one is empty and returns a note.
    pub fn open(dir: &Path) -> (WindowStore, Option<String>) {
        let path = dir.join("windows.json");
        let mut store = WindowStore { path, values: BTreeMap::new() };
        let Ok(text) = std::fs::read_to_string(&store.path) else {
            return (store, None);
        };
        match serde_json::from_str::<BTreeMap<String, u64>>(&text) {
            Ok(values) => {
                store.values = values;
                (store, None)
            }
            Err(e) => (store, Some(format!("windows.json: {e}"))),
        }
    }

    pub fn get(&self, key: &ModelKey) -> Option<u64> {
        self.values.get(&format!("{}/{}", key.provider, key.model)).copied()
    }

    /// Stores 0.9 of the tokens sent when that is lower than the stored value or none is stored.
    pub fn learn_overflow(&mut self, key: &ModelKey, sent_tokens: u64) -> Result<(), String> {
        let id = format!("{}/{}", key.provider, key.model);
        let learned = sent_tokens * 9 / 10;
        let store = match self.values.get(&id) {
            Some(&stored) => learned < stored,
            None => true,
        };
        if store {
            self.values.insert(id, learned);
            self.save()?;
        }
        Ok(())
    }

    /// Stores the input of a successful call when it is higher than the stored value.
    pub fn learn_success(&mut self, key: &ModelKey, input_tokens: u64) -> Result<(), String> {
        let id = format!("{}/{}", key.provider, key.model);
        let store = match self.values.get(&id) {
            Some(&stored) => input_tokens > stored,
            None => true,
        };
        if store {
            self.values.insert(id, input_tokens);
            self.save()?;
        }
        Ok(())
    }

    fn save(&self) -> Result<(), String> {
        let text = serde_json::to_string_pretty(&self.values).map_err(|e| e.to_string())?;
        let dir = self.path.parent().unwrap_or_else(|| Path::new("."));
        let tmp = dir.join("windows.json.tmp");
        let written = std::fs::create_dir_all(dir)
            .and_then(|()| std::fs::write(&tmp, text))
            .and_then(|()| std::fs::rename(&tmp, &self.path));
        if let Err(e) = written {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.to_string());
        }
        Ok(())
    }
}

/// The window the agent loop computes context use against (seam S5); the catalogue's while the kernel is off.
pub fn effective_for(shared: &Shared, key: &ModelKey, entry: &ModelEntry) -> u64 {
    effective_for_context(shared, key, entry.context)
}

/// `effective_for` from a catalogue window alone; 0 is an unknown window.
pub fn effective_for_context(shared: &Shared, key: &ModelKey, context: u64) -> u64 {
    let kernel = &shared.settings.workflow.kernel;
    if !kernel.enabled {
        return context;
    }
    let learned = cache_dir(shared).and_then(|cache| WindowStore::open(&cache).0.get(key));
    effective_window(context, learned, kernel.window_assumed)
}

/// The cache folder `windows.json` lives in.
fn cache_dir(shared: &Shared) -> Option<PathBuf> {
    shared.folder.parent().and_then(Path::parent).map(|home| crate::config::TeffHome::at(home).cache())
}

/// Stores the input of a successful call for a model whose catalogue window is 0; a failed write is dropped.
pub fn learn_success_for(shared: &Shared, key: &ModelKey, entry: &ModelEntry, input_tokens: u64) {
    let kernel = &shared.settings.workflow.kernel;
    if !kernel.enabled || entry.context > 0 {
        return;
    }
    if let Some(cache) = cache_dir(shared) {
        let mut store = WindowStore::open(&cache).0;
        // A first success at or below the assumed window must not shrink it.
        if store.get(key).is_none() && input_tokens <= kernel.window_assumed {
            return;
        }
        let _ = store.learn_success(key, input_tokens);
    }
}
