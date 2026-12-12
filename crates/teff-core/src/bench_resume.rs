//! Persistent live benchmark records and resume compatibility checks.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use teff_gate::ask::{ScriptedUseCount, Use};

use crate::bench_live::{Arm, BenchError, JudgeCounts, LiveRow, RoleUsage};
use crate::bench_record::Outcome;
use crate::config::Workflow;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub task_set: String,
    pub tasks: Vec<String>,
    #[serde(with = "arm_ids")]
    pub arms: Vec<Arm>,
    pub runs: u32,
    pub models: String,
    pub metadata: String,
    pub rows: Vec<RowRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RowRecord {
    pub task: String,
    #[serde(with = "arm_id")]
    pub arm: Arm,
    pub run: u32,
    pub success: bool,
    pub outcome: Outcome,
    pub input: u64,
    pub output: u64,
    #[serde(default)]
    pub reasoning: u64,
    #[serde(default)]
    pub model_calls: u64,
    #[serde(default)]
    pub tool_calls: u64,
    #[serde(default)]
    pub narration_chars: u64,
    #[serde(default)]
    pub stripped_chars: u64,
    #[serde(default)]
    pub continued: u64,
    #[serde(default)]
    pub duplicate_reads: u64,
    #[serde(default)]
    pub failed_edits: u64,
    #[serde(default)]
    pub cut_replies: u64,
    #[serde(default)]
    pub cache_misses: u64,
    #[serde(default)]
    pub prefix_changes: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub cost_usd: f64,
    pub tool_bytes: u64,
    pub seconds: f64,
    pub scripted_questions: u64,
    pub scripted_unknown: u64,
    pub scripted_use_counts: Vec<UseCountRecord>,
    pub unpriced_calls: u64,
    #[serde(default)]
    pub ttft_ms: Vec<u64>,
    #[serde(default)]
    pub roles: Vec<RoleUsage>,
    #[serde(default)]
    pub judge_tiers: JudgeCounts,
    #[serde(default)]
    pub tool_schema_tokens: u64,
    #[serde(default)]
    pub prefix_tokens: u64,
    #[serde(default)]
    pub first_turn_tokens: u64,
    pub failure: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UseCountRecord {
    pub use_: Use,
    pub questions: u64,
    pub unknown: u64,
    pub skipped: u64,
}

impl From<&LiveRow> for RowRecord {
    fn from(r: &LiveRow) -> Self {
        Self {
            task: r.task.clone(), arm: r.arm, run: r.run, success: r.success, outcome: r.outcome,
            input: r.input, output: r.output, cache_read: r.cache_read, cache_write: r.cache_write,
            reasoning: r.reasoning,
            model_calls: r.model_calls,
            tool_calls: r.tool_calls,
            narration_chars: r.narration_chars,
            stripped_chars: r.stripped_chars,
            continued: r.continued,
            duplicate_reads: r.duplicate_reads,
            failed_edits: r.failed_edits,
            cut_replies: r.cut_replies,
            cache_misses: r.cache_misses,
            prefix_changes: r.prefix_changes,
            cost_usd: r.cost_usd, tool_bytes: r.tool_bytes, seconds: r.seconds,
            scripted_questions: r.scripted_questions, scripted_unknown: r.scripted_unknown,
            scripted_use_counts: r.scripted_use_counts.iter().map(|(use_, c)| UseCountRecord {
                use_: *use_, questions: c.questions, unknown: c.unknown, skipped: c.skipped,
            }).collect(),
            unpriced_calls: r.unpriced_calls, failure: r.failure.clone(),
            ttft_ms: r.ttft_ms.clone(), roles: r.roles.clone(), judge_tiers: r.judge_tiers.clone(),
            tool_schema_tokens: r.tool_schema_tokens, prefix_tokens: r.prefix_tokens,
            first_turn_tokens: r.first_turn_tokens,
        }
    }
}

impl From<RowRecord> for LiveRow {
    fn from(r: RowRecord) -> Self {
        Self {
            task: r.task, arm: r.arm, run: r.run, success: r.success, outcome: r.outcome,
            input: r.input, output: r.output, cache_read: r.cache_read, cache_write: r.cache_write,
            reasoning: r.reasoning,
            model_calls: r.model_calls,
            tool_calls: r.tool_calls,
            narration_chars: r.narration_chars,
            stripped_chars: r.stripped_chars,
            continued: r.continued,
            duplicate_reads: r.duplicate_reads,
            failed_edits: r.failed_edits,
            cut_replies: r.cut_replies,
            cache_misses: r.cache_misses,
            prefix_changes: r.prefix_changes,
            cost_usd: r.cost_usd, tool_bytes: r.tool_bytes, seconds: r.seconds,
            scripted_questions: r.scripted_questions, scripted_unknown: r.scripted_unknown,
            scripted_use_counts: r.scripted_use_counts.into_iter().map(|c| (c.use_, ScriptedUseCount {
                questions: c.questions, unknown: c.unknown, skipped: c.skipped,
            })).collect(),
            unpriced_calls: r.unpriced_calls, failure: r.failure,
            ttft_ms: r.ttft_ms, roles: r.roles, judge_tiers: r.judge_tiers,
            tool_schema_tokens: r.tool_schema_tokens, prefix_tokens: r.prefix_tokens,
            first_turn_tokens: r.first_turn_tokens,
        }
    }
}

mod arm_id {
    use super::*;

    pub(super) fn id(arm: Arm) -> &'static str {
        arm.id()
    }

    pub fn serialize<S: serde::Serializer>(arm: &Arm, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(id(*arm))
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Arm, D::Error> {
        String::deserialize(deserializer)?.parse().map_err(serde::de::Error::custom)
    }
}

mod arm_ids {
    use super::*;

    pub fn serialize<S: serde::Serializer>(arms: &[Arm], serializer: S) -> Result<S::Ok, S::Error> {
        arms.iter().map(|a| arm_id::id(*a)).collect::<Vec<_>>().serialize(serializer)
    }

    pub fn deserialize<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<Arm>, D::Error> {
        Vec::<String>::deserialize(deserializer)?.into_iter()
            .map(|a| a.parse().map_err(serde::de::Error::custom)).collect()
    }
}

pub fn record_path(report: &Path) -> PathBuf {
    report.with_extension("json")
}

pub fn save(path: &Path, m: &Manifest) -> Result<(), BenchError> {
    let bytes = serde_json::to_vec_pretty(m).map_err(|e| BenchError::Invalid(e.to_string()))?;
    let mut temporary = path.as_os_str().to_os_string();
    temporary.push(".tmp");
    let temporary = PathBuf::from(temporary);
    fs::write(&temporary, bytes)?;
    fs::rename(temporary, path)?;
    Ok(())
}

pub fn load(path: &Path) -> Result<Manifest, BenchError> {
    let record = record_path(path);
    let bytes = fs::read(&record).map_err(|e| BenchError::Invalid(if e.kind() == std::io::ErrorKind::NotFound {
        format!("no record file next to {}", path.display())
    } else {
        format!("cannot read record file: {e}")
    }))?;
    let damaged = |e| BenchError::Invalid(format!("record file is damaged: {e}"));
    let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(damaged)?;
    if let Some(format) = value.get("format").and_then(serde_json::Value::as_u64)
        && format != 1
    {
        return Err(BenchError::Invalid(format!("record format {format} is not supported")));
    }
    let m: Manifest = serde_json::from_value(value).map_err(damaged)?;
    if m.tasks.is_empty() || m.arms.is_empty() || m.runs == 0
        || m.tasks.iter().enumerate().any(|(i, t)| m.tasks[..i].contains(t))
        || m.arms.iter().enumerate().any(|(i, a)| m.arms[..i].contains(a))
        || m.rows.iter().enumerate().any(|(i, r)| !m.tasks.contains(&r.task) || !m.arms.contains(&r.arm)
            || r.run == 0 || r.run > m.runs
            || m.rows[..i].iter().any(|p| (p.task.as_str(), p.arm, p.run) == (r.task.as_str(), r.arm, r.run)))
    {
        return Err(BenchError::Invalid("record file is damaged: invalid run plan".into()));
    }
    Ok(m)
}

pub fn model_fingerprint(role_lines: &str, wf: &Workflow) -> String {
    let mut hash = Sha256::new();
    hash.update(role_lines.as_bytes());
    hash.update(serde_json::to_vec(wf).expect("workflow serializes to JSON"));
    hash.finalize().iter().take(6).map(|b| format!("{b:02x}")).collect()
}

// [SOT:bench:resume] Refuse a resume when its tasks or configured models changed.
pub fn check_resume(m: &Manifest, revision_now: &str, models_now: &str) -> Result<(), BenchError> {
    if m.task_set != revision_now {
        return Err(BenchError::Invalid(format!("resume refused: the task set changed (recorded {}, now {revision_now})", m.task_set)));
    }
    if m.models != models_now {
        return Err(BenchError::Invalid(format!("resume refused: the configured models changed (recorded {}, now {models_now})", m.models)));
    }
    Ok(())
}
