use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GateVerdict {
    Yes,
    No,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Plan,
    Action,
    Review,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Behaviour {
    Proceed,
    FillGaps,
    Replan,
    Escalate,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Low,
    Medium,
    High,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckOutcome {
    pub name: String,
    pub task: Option<String>,
    pub score: Option<f32>,
    pub passed: bool,
    pub detail: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Missing {
    pub check: String,
    pub detail: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Conflict {
    pub memory_id: String,
    pub severity: Severity,
    pub summary: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GateResult {
    pub phase: Phase,
    pub verdict: GateVerdict,
    pub weight: f32,
    pub behaviour: Behaviour,
    pub hard: Vec<CheckOutcome>,
    pub soft: Vec<CheckOutcome>,
    pub missing: Vec<Missing>,
    pub conflicts: Vec<Conflict>,
    pub evidence_refs: Vec<String>,
    pub notes: Vec<String>,
}
impl GateResult {
    pub fn to_prompt_json(&self) -> String {
        serde_json::json!({"verdict": self.verdict, "confidence": self.weight,
            "missing": self.missing, "conflicts": self.conflicts,
            "evidence_refs": self.evidence_refs})
        .to_string()
    }
}
