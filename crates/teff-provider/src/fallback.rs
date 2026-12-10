//! Fallback over a role's ordered model list (plan section 5.4): a rate-limit or quota error
//! marks the provider exhausted until its reset, and `current` skips exhausted providers.
//! State persists in a JSON file so a restart honours it.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::error::ProviderError;

/// Used when neither the error nor the provider's plan window names a reset.
pub const DEFAULT_WINDOW: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ModelKey {
    pub provider: String,
    pub model: String,
}

impl fmt::Display for ModelKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.provider, self.model)
    }
}

/// Every model of the list is exhausted; `until` is the earliest reset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exhausted {
    pub until: SystemTime,
}

#[derive(Debug, Clone)]
pub struct Fallback {
    list: Vec<ModelKey>,
    state_file: PathBuf,
    windows: HashMap<String, Duration>,
    exhausted: HashMap<String, SystemTime>,
}

impl Fallback {
    /// Loads the state file, dropping entries that have expired.
    pub fn new(
        list: Vec<ModelKey>,
        state_file: PathBuf,
        windows: HashMap<String, Duration>,
    ) -> Self {
        Self::new_at(list, state_file, windows, SystemTime::now())
    }

    /// [`Fallback::new`] with the current time supplied by the caller.
    pub fn new_at(
        list: Vec<ModelKey>,
        state_file: PathBuf,
        windows: HashMap<String, Duration>,
        now: SystemTime,
    ) -> Self {
        let exhausted = load(&state_file, now);
        Fallback {
            list,
            state_file,
            windows,
            exhausted,
        }
    }

    pub fn list(&self) -> &[ModelKey] {
        &self.list
    }

    /// The first model whose provider is not exhausted at `now`; otherwise the earliest reset
    /// among the list's providers (`now` for an empty list).
    pub fn current(&self, now: SystemTime) -> Result<&ModelKey, Exhausted> {
        let mut earliest: Option<SystemTime> = None;
        for key in &self.list {
            match self.exhausted.get(&key.provider) {
                Some(&until) if until > now => {
                    earliest = Some(earliest.map_or(until, |e| e.min(until)));
                }
                _ => return Ok(key),
            }
        }
        Err(Exhausted {
            until: earliest.unwrap_or(now),
        })
    }

    /// Marks the key's provider exhausted when `err` is a rate limit or a quota error: until
    /// the error's reset time if it lies ahead, else `now` plus the provider's window, else
    /// 60 seconds. Other errors change nothing.
    pub fn report(&mut self, key: &ModelKey, err: &ProviderError, now: SystemTime) {
        let reset = match err {
            ProviderError::RateLimited { reset } | ProviderError::QuotaExhausted { reset } => *reset,
            _ => return,
        };
        let until = reset.filter(|r| *r > now).unwrap_or_else(|| {
            now + self
                .windows
                .get(&key.provider)
                .copied()
                .unwrap_or(DEFAULT_WINDOW)
        });
        let slot = self.exhausted.entry(key.provider.clone()).or_insert(until);
        *slot = (*slot).max(until);
        self.save(now);
    }

    /// The provider's current exhaustion, if any.
    pub fn exhausted_until(&self, provider: &str, now: SystemTime) -> Option<SystemTime> {
        self.exhausted.get(provider).copied().filter(|u| *u > now)
    }

    /// Merges with what other instances wrote (the later reset wins) and writes the file.
    /// Best effort: a failure leaves the in-memory state in force.
    fn save(&mut self, now: SystemTime) {
        for (provider, until) in load(&self.state_file, now) {
            let slot = self.exhausted.entry(provider).or_insert(until);
            *slot = (*slot).max(until);
        }
        self.exhausted.retain(|_, until| *until > now);
        let map: BTreeMap<&str, u64> = self
            .exhausted
            .iter()
            .map(|(p, u)| (p.as_str(), millis(*u)))
            .collect();
        let Ok(text) = serde_json::to_string(&map) else {
            return;
        };
        if let Some(dir) = self.state_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.state_file.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() && std::fs::rename(&tmp, &self.state_file).is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn millis(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// `{"<provider>": <reset as Unix milliseconds>}`; unreadable files and expired entries are
/// dropped.
fn load(path: &Path, now: SystemTime) -> HashMap<String, SystemTime> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashMap::new();
    };
    let Ok(map) = serde_json::from_str::<HashMap<String, u64>>(&text) else {
        return HashMap::new();
    };
    map.into_iter()
        .map(|(p, ms)| (p, UNIX_EPOCH + Duration::from_millis(ms)))
        .filter(|(_, until)| *until > now)
        .collect()
}
