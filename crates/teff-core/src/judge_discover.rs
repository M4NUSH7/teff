//! Finds the decision model of every provider of the decision list that has a key.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use teff_provider::decision_family::{self, ListEntry};
use teff_provider::decisions::{Family, Picked};

use crate::judge_source::Inputs;

/// Takes the latest model of a family from a list; tests supply their own.
pub type PickFn = Arc<dyn Fn(Family, &[ListEntry]) -> Option<Picked> + Send + Sync>;

pub fn default_pick() -> PickFn {
    Arc::new(decision_family::pick)
}

/// The cached list of `provider` as entries; empty when nothing is cached.
pub fn listed(cache_dir: &Path, provider: &str) -> Vec<ListEntry> {
    teff_provider::model_list::cached(cache_dir, provider)
        .map(|file| file.models.into_iter().map(|id| ListEntry { id, ..Default::default() }).collect())
        .unwrap_or_default()
}

/// The vault id of the key typed on the decision-provider row itself.
pub fn row_key_id(provider: &str) -> String {
    format!("decisions-{provider}")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    NoKey,
    /// No list yet, or the probe has not answered.
    Checking,
    /// The list holds no model of a supported family.
    NoModel,
    Ok,
    /// The probe failed, with its reason.
    Rejected(String),
}

/// Where the key that was used came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyFrom {
    Row,
    Provider,
    Local,
}

/// One provider of the list and one family it serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub provider: String,
    /// `None` for a provider that serves no family.
    pub family: Option<Family>,
    pub picked: Option<Picked>,
    pub state: State,
    pub key_from: Option<KeyFrom>,
    /// Unix seconds of the last probe.
    pub checked_at: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Discovery {
    pub found: Vec<Found>,
    /// The provider that serves each family.
    pub serving: BTreeMap<Family, String>,
    /// Trace lines, one for each model that changed.
    pub changes: Vec<String>,
}

// [SOT:judge:discover] The list read, the pick and the probe of every provider with a key; nothing else is sent.
pub async fn discover(i: &Inputs<'_>) -> Discovery {
    let _ = i;
    unimplemented!("54-33: discover")
}
