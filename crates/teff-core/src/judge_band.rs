//! The unsure band of one source.

use crate::config::JudgeConfig;
use crate::judge_transport::Source;

// [SOT:judge:band-source] The band of a source, else the starting band, else (0.30, 0.90); the bool marks an invalid pair.
pub fn band_for_source(cfg: &JudgeConfig, source: Source) -> ((f32, f32), bool) {
    let _ = (cfg, source);
    unimplemented!()
}
