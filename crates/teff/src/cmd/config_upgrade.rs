//! `teff config upgrade`: moves the removed workflow keys of one file pair to their replacements.

use teff_core::config::ConfigError;

// [SOT:cli:config-upgrade] `run` rewrites the removed keys of one workflow.toml and config.toml pair and reports each one.
#[allow(dead_code)]
pub fn run(_global: bool, _dry_run: bool) -> Result<(), ConfigError> {
    unimplemented!("46-07c: config_upgrade::run")
}
