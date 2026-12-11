//! Key failover: which stored key of a provider to use after the active one is rate limited.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Instant;

use crate::keys::KeyVault;

// [SOT:creds:failover] A limited key is skipped for 60 s; a provider with one key never switches.
#[derive(Debug, Default)]
#[allow(dead_code)]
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
        let _ = (vault, provider, now);
        unimplemented!()
    }
}
