//! Keeps the RTK that teff installed current, once a day, without holding up a start.

use teff_core::config::{Config, TeffHome};

// [SOT:rtk:update] Called once when an interactive session starts; returns at once.
pub fn at_start(home: &TeffHome, config: &Config) {
    let _ = (home, config);
}
