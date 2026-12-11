//! The unsure band of one source.

use crate::config::{JudgeConfig, SourceBand};
use crate::judge_remote::unsure_band;
use crate::judge_transport::Source;

// [SOT:judge:band-source] The band of a source, else the starting band, else (0.30, 0.90); the bool marks an invalid pair.
pub fn band_for_source(cfg: &JudgeConfig, source: Source) -> ((f32, f32), bool) {
    let own = match source {
        Source::Google => cfg.google,
        Source::Jev => cfg.jev,
    };
    if let Some(SourceBand { unsure_low: Some(low), unsure_high: Some(high) }) = own {
        let (band, invalid) = unsure_band(low, high);
        if !invalid {
            return (band, false);
        }
    }
    unsure_band(cfg.unsure_low, cfg.unsure_high)
}