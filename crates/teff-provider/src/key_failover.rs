//! Key failover: which stored key of a provider to use after the active one is rate limited.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::keys::KeyVault;

/// How long a rate limited key is skipped.
const LIMITED_FOR: Duration = Duration::from_secs(60);

// [SOT:creds:failover] A limited key is skipped for 60 s; a provider with one key never switches.
#[derive(Debug, Default)]
pub struct Failover {
    /// `(provider, key name)` to the moment the key may be tried again.
    limited: Mutex<HashMap<(String, String), Instant>>,
}

impl Failover {
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the active key of `provider` limited and returns the next name that is not, if any.
    pub fn next(&self, vault: &dyn KeyVault, provider: &str, now: Instant) -> Option<String> {
        let names = vault.names(provider);
        if names.len() < 2 {
            return None;
        }
        let active = vault.active(provider);
        let mut limited = self.limited.lock().unwrap_or_else(|p| p.into_inner());
        limited.insert((provider.to_string(), active.clone()), now + LIMITED_FOR);
        let start = names.iter().position(|n| *n == active).unwrap_or(names.len() - 1);
        (1..=names.len())
            .map(|step| &names[(start + step) % names.len()])
            .find(|name| {
                limited.get(&(provider.to_string(), (*name).clone())).is_none_or(|until| *until <= now)
            })
            .cloned()
    }
}
