//! The one token estimator for every budget and saving in teff.

use std::sync::LazyLock;

use tiktoken_rs::{CoreBPE, o200k_base};

static BPE: LazyLock<CoreBPE> = LazyLock::new(|| o200k_base().expect("o200k_base"));

/// Token count of `text` with the `o200k_base` encoding, loaded once.
pub fn count(text: &str) -> usize {
    BPE.encode_with_special_tokens(text).len()
}

#[cfg(test)]
mod tests {
    use super::count;

    #[test]
    fn empty_is_zero() {
        assert_eq!(count(""), 0);
    }

    #[test]
    fn counts_non_empty() {
        assert!(count("hello world") > 0);
    }
}
