//! The security scan of the files a task changed: embedded rules, a baseline diff and optional external scanners.

mod baseline;
mod external;
mod pack;

use std::path::{Path, PathBuf};

use teff_gate::evidence::SecurityFinding;

pub use external::{ProcessSpawn, Spawn, tool_path};
pub use pack::rules;

use crate::{
    config::Checks,
    index::Lang,
    srule::{Finding, Severity, scan_source},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecurityConfig {
    pub enabled: bool,
    pub disable: Vec<String>,
    pub external: bool,
    pub opengrep_rules: Vec<String>,
    /// Teff home whose `rules/` folder holds user rules; `None` leaves them out.
    pub home: Option<PathBuf>,
    /// Whether the project's own `.teff/rules` may be read.
    pub project_trusted: bool,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            disable: Vec::new(),
            external: true,
            opengrep_rules: Vec::new(),
            home: None,
            project_trusted: false,
        }
    }
}

impl SecurityConfig {
    pub fn from_checks(checks: &Checks, home: Option<PathBuf>, project_trusted: bool) -> Self {
        Self {
            enabled: checks.security.enabled,
            disable: checks.security.disable.clone(),
            external: checks.security.external,
            opengrep_rules: checks.security.opengrep_rules.clone(),
            home,
            project_trusted,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolState {
    Used,
    Absent,
    NotApplicable,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolStatus {
    pub tool: &'static str,
    pub state: ToolState,
}

#[derive(Clone, Debug, Default)]
pub struct SecurityReport {
    pub findings: Vec<Finding>,
    pub tools: Vec<ToolStatus>,
}

impl SecurityReport {
    /// The findings as gate evidence (seam S3).
    pub fn gate_findings(&self) -> Vec<SecurityFinding> {
        self.findings
            .iter()
            .map(|f| SecurityFinding {
                rule: f.rule_id.clone(),
                severity: match f.severity {
                    Severity::Error => "error",
                    Severity::Warning => "warning",
                    Severity::Info => "info",
                }
                .to_owned(),
                path: f.path.clone(),
                line: f.line,
                message: f.message.clone(),
            })
            .collect()
    }

    /// One line per tool that failed; absent and inapplicable tools are not noted.
    pub fn notes(&self) -> Vec<String> {
        self.tools
            .iter()
            .filter_map(|t| match &t.state {
                ToolState::Failed(reason) => Some(format!("security: {} failed: {reason}", t.tool)),
                _ => None,
            })
            .collect()
    }
}

// [SOT:security:scan] Changed files are scanned and only findings new against HEAD are reported.
pub fn scan_changed(
    root: &Path,
    changed: &[String],
    cfg: &SecurityConfig,
    spawn: &dyn Spawn,
) -> SecurityReport {
    let mut report = SecurityReport::default();
    let (set, issues) = pack::ruleset(cfg, root);
    if !issues.is_empty() {
        let reasons = issues.iter().map(ToString::to_string).collect::<Vec<_>>();
        report.tools.push(ToolStatus {
            tool: "rules",
            state: ToolState::Failed(reasons.join("; ")),
        });
    }
    for rel in external::existing(root, changed) {
        let Some(lang) = Lang::from_path(&rel) else {
            continue;
        };
        let Ok(source) = std::fs::read_to_string(root.join(&rel)) else {
            continue;
        };
        let current = scan_source(&set, &rel, &source, lang);
        if current.is_empty() {
            continue;
        }
        let head = baseline::head_source(root, &rel);
        report
            .findings
            .extend(baseline::new_findings(current, head.as_deref(), |old| {
                scan_source(&set, &rel, old, lang)
            }));
    }
    if cfg.external {
        let (findings, tools) = external::run(root, changed, cfg, spawn);
        report.findings.extend(findings);
        report.tools.extend(tools);
    }
    report
}
