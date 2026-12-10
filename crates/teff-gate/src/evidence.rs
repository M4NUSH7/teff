use crate::plan::{Plan, TaskPlan};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct FileFacts {
    pub bytes: u64,
    pub lines: u32,
    pub symbols: Vec<String>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NameStatus {
    Found,
    Missing,
    Unindexed,
}
/// Whether an id a plan cites (memory id, ADR number, commit sha, symbol) resolves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClaimStatus {
    Resolved,
    Missing,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemoryRef {
    pub id: String,
    pub content: String,
    pub kind: String,
    pub tags: Vec<String>,
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PlanEvidence {
    pub request: String,
    pub plan: Plan,
    pub files: BTreeMap<String, Option<FileFacts>>,
    pub names: BTreeMap<String, NameStatus>,
    pub memories: BTreeMap<String, Vec<MemoryRef>>,
    pub task_tags: BTreeMap<String, Vec<String>>,
    pub lockfile: BTreeMap<String, Option<String>>,
    pub failures: BTreeMap<String, Vec<String>>,
    pub checks_configured: bool,
    /// Ids cited in the plan text and whether each resolves (24/07).
    #[serde(default)]
    pub claims: BTreeMap<String, ClaimStatus>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ActionEvidence {
    pub task: Option<String>,
    pub path: String,
    pub applies: bool,
    pub inside_write_set: bool,
    pub lease_held: bool,
    /// Write-check violation descriptions; empty when every tag is active.
    pub sot: Vec<String>,
    pub lines_changed: u32,
    pub planned_lines: Option<u32>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckRun {
    pub command: String,
    pub ok: bool,
    pub first_error: Option<String>,
    pub tail: String,
}
/// One finding of the security scan; `severity` is error, warning or info (seam S3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecurityFinding {
    pub rule: String,
    pub severity: String,
    pub path: String,
    pub line: u32,
    pub message: String,
}
/// One code-quality finding on new or changed code (advice, never a failed check).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualityFinding {
    pub rule: String,
    pub path: String,
    pub line: u32,
    pub message: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReviewEvidence {
    pub task: TaskPlan,
    pub typecheck: Option<CheckRun>,
    pub verification: Vec<CheckRun>,
    pub lint: Option<CheckRun>,
    pub changed: Vec<String>,
    pub diff_summary: String,
    pub sot: Vec<String>,
    #[serde(default)]
    pub security: Vec<SecurityFinding>,
    #[serde(default)]
    pub security_notes: Vec<String>,
    #[serde(default)]
    pub quality: Vec<QualityFinding>,
    #[serde(default)]
    pub quality_notes: Vec<String>,
}
