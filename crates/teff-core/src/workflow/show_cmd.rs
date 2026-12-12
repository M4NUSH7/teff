//! `teff workflow show` and `teff workflow keys`: the resolved workflow with the layer of each value, and the key reference from the registry.

use crate::config::schema::Registry;
use crate::config::{Settings, Sources};

/// The lines to print and the exit code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub lines: Vec<String>,
    pub code: i32,
}

/// The format of the key reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Md,
    Json,
}

// [SOT:cmd:workflow] `show` lists every `workflow.` and `hooks.` value with its layer, then what is off.
pub fn show(settings: &Settings, sources: &Sources) -> Report {
    let _ = (settings, sources);
    unimplemented!()
}

/// The key reference of `Registry::shared()`.
pub fn keys(format: Format) -> String {
    keys_of(Registry::shared(), format)
}

/// The key reference of `registry`, so a test can add a row and see it in both formats.
pub fn keys_of(registry: &Registry, format: Format) -> String {
    let _ = (registry, format);
    unimplemented!()
}
