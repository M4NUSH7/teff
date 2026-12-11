//! Live benchmark arms and the components they measure.

use std::fmt::Write as _;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::config::{Config, Harness, MaxOutput, Workflow};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Arm {
    Baseline,
    NoCompression,
    KeepNarration,
    NoNarrationBudget,
    NoOutputCaps,
    TightCaps,
    OutputOff,
    EffortLow,
    JudgeOff,
    JudgeRemote,
    SaversOff,
    CodeOff,
}

impl Arm {
    pub const ALL: [Self; 2] = [Self::Baseline, Self::NoCompression];
    pub const EVERY: [Self; 12] = [
        Self::Baseline,
        Self::NoCompression,
        Self::KeepNarration,
        Self::NoNarrationBudget,
        Self::NoOutputCaps,
        Self::TightCaps,
        Self::OutputOff,
        Self::EffortLow,
        Self::JudgeOff,
        Self::JudgeRemote,
        Self::SaversOff,
        Self::CodeOff,
    ];
    pub const OUTPUT: [Self; 7] = [
        Self::Baseline,
        Self::KeepNarration,
        Self::NoNarrationBudget,
        Self::NoOutputCaps,
        Self::TightCaps,
        Self::OutputOff,
        Self::EffortLow,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Baseline => "baseline",
            Self::NoCompression => "no-compression",
            Self::KeepNarration => "keep-narration",
            Self::NoNarrationBudget => "no-narration-budget",
            Self::NoOutputCaps => "no-output-caps",
            Self::TightCaps => "tight-caps",
            Self::OutputOff => "output-off",
            Self::EffortLow => "effort-low",
            Self::JudgeOff => "judge-off",
            Self::JudgeRemote => "judge-remote",
            Self::SaversOff => "savers-off",
            Self::CodeOff => "code-off",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Baseline => "Baseline",
            Self::NoCompression => "NoCompression",
            Self::KeepNarration => "KeepNarration",
            Self::NoNarrationBudget => "NoNarrationBudget",
            Self::NoOutputCaps => "NoOutputCaps",
            Self::TightCaps => "TightCaps",
            Self::OutputOff => "OutputOff",
            Self::EffortLow => "EffortLow",
            Self::JudgeOff => "JudgeOff",
            Self::JudgeRemote => "JudgeRemote",
            Self::SaversOff => "SaversOff",
            Self::CodeOff => "CodeOff",
        }
    }

    pub fn component(self) -> Option<Component> {
        match self {
            Self::Baseline => None,
            Self::NoCompression => Some(Component::ToolGuidance),
            Self::EffortLow => Some(Component::Prompt),
            Self::SaversOff | Self::CodeOff => Some(Component::ToolGuidance),
            _ => Some(Component::Guardrails),
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Self::Baseline => "Shipped workflow settings, compression enabled.",
            Self::NoCompression => "Overlay: harness.rtk=false, harness.cut=false, harness.read_trim=false, harness.search_shape=false.",
            Self::KeepNarration => "Keep narration in assistant history.",
            Self::NoNarrationBudget => "Set the narration character budget to zero.",
            Self::NoOutputCaps => "Set all five output caps and the continuation limit to zero.",
            Self::TightCaps => {
                "Cap orchestrator, implementor and worker at 2048, reviewer at 1024 and utility at 512 tokens."
            }
            Self::OutputOff => {
                "Keep narration, remove its budget and disable output caps and continuations together."
            }
            Self::EffortLow => "Set all five role reasoning levels to low.",
            Self::JudgeOff => "Disable every judge tier.",
            Self::JudgeRemote => "Require the remote judge model and consent.",
            Self::SaversOff => {
                "Overlay: all seven harness savers off (rtk, cut, read_trim, search_shape, stubs, compaction, memory_inject)."
            }
            Self::CodeOff => {
                "Overlay: index.enabled=false, so the code tool and its two shapers are not offered."
            }
        }
    }

    pub fn compression(self) -> bool {
        !matches!(self, Self::NoCompression | Self::SaversOff)
    }

    /// The harness settings overlay for this arm; unrelated controls keep their values.
    pub fn patch_harness(self, harness: &mut Harness) {
        let enabled = self.compression();
        harness.rtk = enabled;
        harness.cut = enabled;
        harness.read_trim = enabled;
        harness.search_shape = enabled;
        if self == Self::SaversOff {
            harness.stubs = false;
            harness.compaction = false;
            harness.memory_inject = false;
        }
    }

    /// The config overlay for this arm; only `code-off` changes the config.
    pub fn patch_config(self, config: &mut Config) {
        if self == Self::CodeOff {
            config.index.enabled = false;
        }
    }

    // [SOT:bench:arms] Patch only the workflow fields measured by this arm.
    pub fn patch(self, wf: &mut Workflow) {
        match self {
            Self::KeepNarration => wf.output.narration = "keep".into(),
            Self::NoNarrationBudget => wf.output.narration_chars = 0,
            Self::NoOutputCaps => {
                wf.output.max_output = MaxOutput {
                    orchestrator: 0,
                    implementor: 0,
                    worker: 0,
                    reviewer: 0,
                    utility: 0,
                };
                wf.output.continue_max = 0;
            }
            Self::TightCaps => {
                wf.output.max_output = MaxOutput {
                    orchestrator: 2048,
                    implementor: 2048,
                    worker: 2048,
                    reviewer: 1024,
                    utility: 512,
                };
            }
            Self::OutputOff => {
                Self::KeepNarration.patch(wf);
                Self::NoNarrationBudget.patch(wf);
                Self::NoOutputCaps.patch(wf);
            }
            Self::EffortLow => {
                wf.effort.orchestrator = "low".into();
                wf.effort.implementor = "low".into();
                wf.effort.worker = "low".into();
                wf.effort.reviewer = "low".into();
                wf.effort.utility = "low".into();
            }
            Self::Baseline
            | Self::NoCompression
            | Self::JudgeOff
            | Self::JudgeRemote
            | Self::SaversOff
            | Self::CodeOff => {}
        }
    }
}

impl FromStr for Arm {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::EVERY
            .into_iter()
            .find(|arm| arm.id() == s)
            .ok_or_else(|| {
                format!(
                    "unknown live arm: {s}; known ids: {}",
                    Self::EVERY.map(Self::id).join(", ")
                )
            })
    }
}

pub fn parse_arms(names: &[String]) -> Result<Vec<Arm>, String> {
    let mut arms = Vec::new();
    for (i, name) in names.iter().enumerate() {
        if names[..i].contains(name) {
            return Err(format!("duplicate live arm: {name}"));
        }
        let expanded = if name == "output" {
            Arm::OUTPUT.to_vec()
        } else {
            vec![name.parse()?]
        };
        for arm in expanded {
            if !arms.contains(&arm) {
                arms.push(arm);
            }
        }
    }
    Ok(arms)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Component {
    Prompt,
    Guardrails,
    Memory,
    ToolGuidance,
    Subagents,
    Skills,
    Scripts,
    Plugins,
}

impl Component {
    pub fn name(self) -> &'static str {
        match self {
            Self::Prompt => "Prompt",
            Self::Guardrails => "Guardrails",
            Self::Memory => "Memory",
            Self::ToolGuidance => "Tool guidance",
            Self::Subagents => "Subagents",
            Self::Skills => "Skills",
            Self::Scripts => "Scripts",
            Self::Plugins => "Plugins",
        }
    }
}

pub struct ChecklistRow {
    pub component: Component,
    pub arms: Vec<Arm>,
    pub note: &'static str,
}

// [SOT:bench:components] Map every measured arm and every remaining component gap.
pub fn checklist() -> Vec<ChecklistRow> {
    use Arm::*;
    use Component::*;
    vec![
        ChecklistRow {
            component: Prompt,
            arms: vec![EffortLow],
            note: "reasoning level only; no system-prompt variant exists to compare",
        },
        ChecklistRow {
            component: Guardrails,
            arms: vec![
                KeepNarration,
                NoNarrationBudget,
                NoOutputCaps,
                TightCaps,
                OutputOff,
                JudgeOff,
                JudgeRemote,
            ],
            note: "output rules and judge tiers; the plan gate, hard checks and permissions have no arm",
        },
        ChecklistRow {
            component: Memory,
            arms: vec![],
            note: "no arm: no switch turns memory recall off in a bench session",
        },
        ChecklistRow {
            component: ToolGuidance,
            arms: vec![NoCompression, SaversOff, CodeOff],
            note: "result shaping and compression; tool descriptions are not varied",
        },
        ChecklistRow {
            component: Subagents,
            arms: vec![],
            note: "no arm: the subagent cap is not varied",
        },
        ChecklistRow {
            component: Skills,
            arms: vec![],
            note: "no arm: a bench session never reads user skills and built-in skills are not varied",
        },
        ChecklistRow {
            component: Scripts,
            arms: vec![],
            note: "no arm: teff has no script component; hooks are the nearest and are not varied",
        },
        ChecklistRow {
            component: Plugins,
            arms: vec![],
            note: "no arm: MCP configuration is not varied; configured servers remain available",
        },
    ]
}

pub fn render_checklist() -> String {
    let mut text = String::from(
        "Baseline (`baseline`) is the reference for every component.\n\n| Component | Arms | Note |\n|---|---|---|\n",
    );
    for row in checklist() {
        let arms = row
            .arms
            .iter()
            .map(|a| a.id())
            .collect::<Vec<_>>()
            .join(", ");
        let _ = writeln!(
            text,
            "| {} | {} | {} |",
            row.component.name(),
            if arms.is_empty() { "none" } else { &arms },
            row.note
        );
    }
    text
}

pub fn render_arm_table() -> String {
    let mut text = String::from("| Id | Component | What it changes |\n|---|---|---|\n");
    for arm in Arm::EVERY {
        let _ = writeln!(
            text,
            "| {} | {} | {} |",
            arm.id(),
            arm.component().map_or("All (reference)", Component::name),
            arm.describe()
        );
    }
    for row in checklist().into_iter().filter(|r| r.arms.is_empty()) {
        let _ = writeln!(text, "| none | {} | {} |", row.component.name(), row.note);
    }
    text
}
