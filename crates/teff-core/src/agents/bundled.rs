//! The agent files that ship inside the binary: a user copies one and edits the copy.

// [SOT:agents:bundled] The shipped agent files as (file name, text), in name order.
pub fn files() -> [(&'static str, &'static str); 3] {
    [
        ("explore.scout.toml", include_str!("bundled/explore.scout.toml")),
        ("reviewer.verifier.toml", include_str!("bundled/reviewer.verifier.toml")),
        ("utility.scribe.toml", include_str!("bundled/utility.scribe.toml")),
    ]
}
