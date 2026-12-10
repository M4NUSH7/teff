//! The gate's hard checks and their proposal from the manifests at a project root (plan
//! section 6). Used by `teff setup` and `/init`.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// `checks` of `workflow.json`; each command optional.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Checks {
    pub typecheck: Option<String>,
    pub test: Option<String>,
    pub lint: Option<String>,
    /// `affected`, `full` or `off`: whether the review gate runs `test` after a plan's last task.
    pub test_at_end: String,
    pub security: SecurityChecks,
}

impl Default for Checks {
    fn default() -> Self {
        Self { typecheck: None, test: None, lint: None, test_at_end: "affected".into(), security: SecurityChecks::default() }
    }
}

/// `checks.security` of `workflow.json`: the review gate's security scan.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityChecks {
    pub enabled: bool,
    /// Built-in rule ids to leave out.
    pub disable: Vec<String>,
    /// Run installed external scanners.
    pub external: bool,
    /// Rule paths handed to Opengrep; it runs only when this is not empty.
    pub opengrep_rules: Vec<String>,
}

impl Default for SecurityChecks {
    fn default() -> Self {
        Self {
            enabled: true,
            disable: Vec::new(),
            external: true,
            opengrep_rules: Vec::new(),
        }
    }
}

/// Checks for the first manifest found at `root`, in the order `Cargo.toml`, `package.json`,
/// `pyproject.toml`, `go.mod`. No manifest: every check empty.
pub fn propose_checks(root: &Path) -> Checks {
    let some = |s: &str| Some(s.to_string());
    if root.join("Cargo.toml").is_file() {
        return Checks {
            typecheck: some("cargo check"),
            test: some("cargo test --no-fail-fast"),
            lint: some("cargo clippy -- -D warnings"),
            ..Default::default()
        };
    }
    if root.join("package.json").is_file() {
        let scripts = std::fs::read_to_string(root.join("package.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| v.get("scripts").cloned())
            .unwrap_or_default();
        let script = |name: &str| scripts.get(name).map(|_| format!("npm run {name}"));
        return Checks {
            typecheck: script("typecheck"),
            test: script("test"),
            lint: script("lint"),
            ..Default::default()
        };
    }
    if root.join("pyproject.toml").is_file() {
        let doc = std::fs::read_to_string(root.join("pyproject.toml"))
            .ok()
            .and_then(|t| toml::from_str::<toml::Table>(&t).ok())
            .unwrap_or_default();
        let tool = doc.get("tool");
        let has = |name: &str| tool.and_then(|t| t.get(name)).is_some();
        return Checks {
            typecheck: None,
            test: (has("pytest") || root.join("tests").is_dir()).then(|| "pytest".to_string()),
            lint: has("ruff").then(|| "ruff check".to_string()),
            ..Default::default()
        };
    }
    if root.join("go.mod").is_file() {
        return Checks {
            typecheck: some("go build ./..."),
            test: some("go test ./..."),
            lint: some("go vet ./..."),
            ..Default::default()
        };
    }
    Checks::default()
}
