//! The content hash of a memory (47-03).

// [SOT:mem:hash] SHA-256 of the lower-cased content with whitespace folded to single spaces.
pub fn norm_sha(content: &str) -> String {
    let folded = content.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
    crate::sha::sha256_hex(folded.as_bytes())
}
