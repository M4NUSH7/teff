//! The one SHA-256 function of the crate.

use sha2::{Digest, Sha256};

// [SOT:hash:sha256] the one SHA-256 hex helper of the crate.
/// SHA-256 of `bytes` as 64 lower-case hex characters.
pub fn sha256_hex(bytes: &[u8]) -> String {
    crate::hexid::hex(&Sha256::digest(bytes))
}
