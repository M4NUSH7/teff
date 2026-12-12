//! Content hashes taken from git for clean tracked files.

use std::collections::HashMap;
use std::path::Path;

use crate::git::Git;

// [SOT:nav:git-blob] Relative path to git blob id for every tracked file the working tree has not changed; `None` when git cannot answer.
pub async fn tracked_clean(_git: &Git, _root: &Path) -> Option<HashMap<String, String>> {
    None
}
