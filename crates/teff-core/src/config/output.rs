use serde::{Deserialize, Serialize};

// [SOT:output:config] History narration, per-role token caps and continuation limits.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OutputCfg {
    pub narration: String,
    pub narration_chars: u32,
    pub max_output: MaxOutput,
    pub continue_max: u32,
}

impl Default for OutputCfg {
    fn default() -> Self {
        Self {
            narration: "strip".into(),
            narration_chars: 600,
            max_output: MaxOutput::default(),
            continue_max: 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MaxOutput {
    pub orchestrator: u32,
    pub implementor: u32,
    pub worker: u32,
    pub reviewer: u32,
    pub utility: u32,
}

impl Default for MaxOutput {
    fn default() -> Self {
        Self {
            orchestrator: 8192,
            implementor: 0,
            worker: 8192,
            reviewer: 4096,
            utility: 1024,
        }
    }
}
