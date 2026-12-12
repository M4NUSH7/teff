//! Candidates for recall: tag, path, time and keyword channels with no top-k cut and no cap (47-08).

use teff_store::Db;

use super::Result;
use super::recall::RecallIndex;
use super::route::Routed;

/// The ids the four channels found, deduplicated in channel order, and how many each channel added first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Candidates {
    pub ids: Vec<String>,
    /// Counts in channel order: tag, path, time, keyword.
    pub by_channel: [usize; 4],
}

impl Candidates {
    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }
}

// [SOT:mem:candidates] Four channels over the recall rows; no top-k and no cap.
pub fn gather(_index: &RecallIndex, _db: &Db, _routed: &Routed, _question: &str) -> Result<Candidates> {
    unimplemented!("47-08: gather")
}
