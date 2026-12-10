//! The security rules compiled into the binary and the overlay of user rules.

use std::{path::Path, sync::OnceLock};

use super::SecurityConfig;
use crate::srule::{LoadIssue, RuleSet, discover, embedded};

macro_rules! files {
    ($($id:literal),+ $(,)?) => {
        &[$(($id, include_str!(concat!("../../rules/security/", $id, ".toml")))),+]
    };
}

// [SOT:security:pack] Every shipped security rule is one TOML file listed here.
pub(super) const FILES: &[(&str, &str)] = files![
    "py-shell-injection",
    "py-eval-exec",
    "py-unsafe-deserialize",
    "py-sql-concat",
    "py-tls-verify-off",
    "py-weak-crypto",
    "js-eval",
    "js-shell-injection",
    "js-sql-concat",
    "js-path-join-input",
    "js-tls-verify-off",
    "js-weak-crypto",
    "rs-shell-format",
    "rs-sql-format",
    "rs-path-join-input",
    "rs-tls-verify-off",
    "rs-unsafe-block",
    "rs-weak-crypto",
    "go-shell-concat",
    "go-tls-skip-verify",
    "go-weak-crypto",
    "secret-known-token",
    "secret-literal-py",
    "secret-literal-js",
    "secret-literal-rs",
    "secret-literal-go",
];

/// The built-in pack, parsed once.
pub fn rules() -> &'static RuleSet {
    static PACK: OnceLock<RuleSet> = OnceLock::new();
    PACK.get_or_init(|| embedded(FILES))
}

/// The pack with user rules laid over it (same id replaces), minus the disabled ids.
pub(super) fn ruleset(cfg: &SecurityConfig, project: &Path) -> (RuleSet, Vec<LoadIssue>) {
    let base = rules().clone();
    let (set, issues) = match &cfg.home {
        Some(home) => discover(project, home, cfg.project_trusted, base),
        None => (base, Vec::new()),
    };
    (set.without(&cfg.disable), issues)
}
