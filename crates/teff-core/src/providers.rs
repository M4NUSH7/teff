//! Config to provider layer: `[providers.*]` from `config.toml` become the provider crate's
//! plain settings and, with the catalogue, a [`Registry`].

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

use teff_provider::catalogue::Catalogue;
use teff_provider::provider::ConfigError;
use teff_provider::{ProviderSettings, Registry};

use crate::config;

pub fn provider_settings(cfg: &config::Config) -> BTreeMap<String, ProviderSettings> {
    cfg.providers.clone()
}

pub fn registry(cfg: &config::Config, catalogue: &Catalogue) -> Result<Registry, ConfigError> {
    Registry::from_catalogue(catalogue, &provider_settings(cfg))
}

/// Plan windows from `[providers.<id>] window` (`5h`, `30m`, `1h30m`, `90s`, `1d`); a value
/// that does not parse is left out, so the 60 second default applies.
pub fn windows(cfg: &config::Config) -> HashMap<String, Duration> {
    cfg.providers
        .iter()
        .filter_map(|(id, p)| Some((id.clone(), parse_window(p.window.as_deref()?)?)))
        .collect()
}

pub fn parse_window(text: &str) -> Option<Duration> {
    let mut total = 0u64;
    let mut digits = String::new();
    for c in text.trim().chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        let n: u64 = digits.parse().ok()?;
        digits.clear();
        total += n * match c {
            's' => 1,
            'm' => 60,
            'h' => 3600,
            'd' => 86_400,
            _ => return None,
        };
    }
    (digits.is_empty() && total > 0).then(|| Duration::from_secs(total))
}
