//! The `sot:` search filter (plan 26.4 row 7): `sot:NAME rest` searches `rest` in the files
//! under `NAME`'s path globs or carrying `[SOT:NAME]`.

use std::sync::Arc;

use super::SotState;
use super::vocab::check_name;
use crate::tools::SearchFilter;

pub struct SotFilter {
    state: Arc<SotState>,
}

impl SotFilter {
    pub fn new(state: Arc<SotState>) -> Self {
        SotFilter { state }
    }
}

impl SearchFilter for SotFilter {
    fn take(&self, pattern: &str) -> Option<(String, Arc<dyn Fn(&str) -> bool + Send + Sync>)> {
        let after = pattern.strip_prefix("sot:")?;
        let (name, rest) = match after.split_once(' ') {
            Some((name, rest)) => (name, rest),
            None => (after, ""),
        };
        check_name(name).ok()?;
        let name = name.to_string();
        let state = self.state.clone();
        let vocab = state.snapshot();
        let predicate = move |rel: &str| {
            vocab.path_matches(&name, rel)
                || state.file_tags(&state.root().join(rel)).contains(&name)
        };
        Some((rest.to_string(), Arc::new(predicate)))
    }
}
