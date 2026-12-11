//! Per-provider model lists from each provider's own API, cached under `cache/models/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::ProviderError;
use crate::keys::Secret;
use crate::provider::{Provider, ProviderEntry};
use crate::types::WireFormat;
use crate::wire;

/// The folder inside the cache directory (`~/.teff/cache`).
pub const MODELS_DIR: &str = "models";

/// A cached list is stale past this many seconds (24 h).
pub const STALE_AFTER_SECS: u64 = 24 * 60 * 60;

/// `cache/models/<provider id>.json`.
// [SOT:models:list-cache] one provider's model ids as its own API listed them
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListFile {
    /// Unix seconds.
    pub fetched_at: u64,
    pub models: Vec<String>,
}

/// What a refresh found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refreshed {
    pub models: Vec<String>,
    /// The ids differ from the list that was cached (or none was).
    pub changed: bool,
}

pub fn path(cache_dir: &Path, id: &str) -> PathBuf {
    cache_dir.join(MODELS_DIR).join(format!("{id}.json"))
}

/// The cached list of `id`; `None` when the file is absent, does not parse or lists nothing.
pub fn cached(cache_dir: &Path, id: &str) -> Option<ListFile> {
    if !safe_id(id) {
        return None;
    }
    let text = std::fs::read_to_string(path(cache_dir, id)).ok()?;
    let file: ListFile = serde_json::from_str(&text).ok()?;
    (!file.models.is_empty()).then_some(file)
}

/// Every provider's cached list, by provider id; unreadable files are left out.
pub fn all_cached(cache_dir: &Path) -> BTreeMap<String, Vec<String>> {
    let Ok(dir) = std::fs::read_dir(cache_dir.join(MODELS_DIR)) else {
        return BTreeMap::new();
    };
    dir.filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let id = name.strip_suffix(".json")?.to_string();
            Some((id.clone(), cached(cache_dir, &id)?.models))
        })
        .collect()
}

/// True past 24 h; `now` is Unix seconds.
pub fn is_stale(file: &ListFile, now: u64) -> bool {
    now.saturating_sub(file.fetched_at) > STALE_AFTER_SECS
}

/// Writes through a sibling temporary file so a crash never leaves half a file.
pub fn write(cache_dir: &Path, id: &str, file: &ListFile) -> std::io::Result<()> {
    if !safe_id(id) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "provider id is not a file name; next: use an id of letters, digits, - and _",
        ));
    }
    let target = path(cache_dir, id);
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string(file).map_err(std::io::Error::other)?;
    let tmp = target.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &target).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Provider ids are file names here: no separators, no dots at the start.
fn safe_id(id: &str) -> bool {
    !id.is_empty() && !id.starts_with('.') && !id.contains(['/', '\\', ':'])
}

/// `GET /models` through the adapter of the provider's default format: sorted, de-duplicated.
/// An empty list is an error. The key goes out only as the adapter sends it for any call.
pub async fn fetch(
    entry: &ProviderEntry,
    key: Option<&Secret>,
    timeout: Duration,
) -> Result<Vec<String>, ProviderError> {
    let adapter = connect(entry, key.cloned())?;
    let listed = match tokio::time::timeout(timeout, adapter.list_models()).await {
        Ok(result) => result?,
        Err(_) => {
            return Err(ProviderError::Network {
                detail: format!("timed out after {}s", timeout.as_secs()),
            });
        }
    };
    let mut ids: Vec<String> = listed.into_iter().filter(|id| !id.trim().is_empty()).collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Err(ProviderError::Decode {
            detail: "the provider listed no models".into(),
        });
    }
    Ok(ids)
}

/// [`fetch`], then the cache file; on any failure the cached file stays as it was.
pub async fn refresh(
    cache_dir: &Path,
    entry: &ProviderEntry,
    key: Option<&Secret>,
    timeout: Duration,
    now: u64,
) -> Result<Refreshed, ProviderError> {
    let models = fetch(entry, key, timeout).await?;
    let changed = cached(cache_dir, &entry.id).is_none_or(|old| old.models != models);
    write(
        cache_dir,
        &entry.id,
        &ListFile {
            fetched_at: now,
            models: models.clone(),
        },
    )
    .map_err(|e| ProviderError::Network {
        detail: format!("writing the model list: {e}"),
    })?;
    Ok(Refreshed { models, changed })
}

/// The adapter for the provider's default format, as `probe` picks it for `GET /models`.
fn connect(entry: &ProviderEntry, key: Option<Secret>) -> Result<Arc<dyn Provider>, ProviderError> {
    let format: WireFormat = entry.format;
    let mut model = entry.model_or_default("");
    model.format = format;
    wire::connect(entry, &model, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_that_are_not_file_names_are_refused() {
        assert!(safe_id("openrouter"));
        assert!(!safe_id("../x"));
        assert!(!safe_id("a/b"));
        assert!(!safe_id(".hidden"));
        assert!(!safe_id(""));
    }
}
