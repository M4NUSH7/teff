//! `routing` keys of `config.toml`: the difficulty score weights.

use super::super::Key;
use crate::config::rules::{RATIO, ValueKind};

pub fn rows() -> Vec<Key> {
    vec![
        Key::config("routing.difficulty.files", RATIO, "Weight of the number of files").d_float(0.25),
        Key::config("routing.difficulty.lines", RATIO, "Weight of the number of lines").d_float(0.20),
        Key::config("routing.difficulty.importers", RATIO, "Weight of the number of importers").d_float(0.20),
        Key::config("routing.difficulty.new_dependency", RATIO, "Weight of a new dependency").d_float(0.15),
        Key::config("routing.difficulty.risk_path", RATIO, "Weight of a risky path").d_float(0.10),
        Key::config("routing.difficulty.prior_failure", RATIO, "Weight of a prior failure").d_float(0.10),
        Key::config("routing.difficulty.risk_patterns", ValueKind::Text, "Globs of risky paths").with_range("glob[]").d_list(&["**/auth/**", "**/crypto/**", "**/migrations/**", "**/*.env*"]),
    ]
}
