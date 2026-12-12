//! One structured call that turns a span of prompts, facts and diffs into memory rows (47-04a).

use std::collections::BTreeSet;

use teff_gate::judge::Redactor;
use teff_store::Db;

use super::{MemoryError, MemoryStore, MemoryType, Result, RunMark};
use crate::models::Models;
use crate::protocol::SessionId;

/// One user prompt of a span: its decision id, turn and text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpanPrompt {
    pub decision_id: String,
    pub turn: u32,
    pub text: String,
}

/// What the scribe reads: the prompts after the mark, the tool facts of their turns and the commits since.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScribeSpan {
    pub session: SessionId,
    pub turns: Vec<u32>,
    pub prompts: Vec<SpanPrompt>,
    pub facts: Vec<String>,
    pub diff: Vec<String>,
    pub paths: Vec<String>,
    pub last_decision: Option<String>,
}

/// One validated row of the scribe's reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScribeRow {
    pub kind: MemoryType,
    pub content: String,
    pub why: Option<String>,
    pub supersedes: Option<String>,
}

/// What one scribe call did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScribeReport {
    pub created: usize,
    pub duplicates: usize,
    pub superseded: usize,
    pub rejected: usize,
    pub unverified: usize,
}

/// Why a scribe call stored nothing.
#[derive(Debug, thiserror::Error)]
pub enum ScribeError {
    /// No utility model is configured; the text is the hint to set one.
    #[error("{0}")]
    NoModel(String),
    /// The reply failed validation twice.
    #[error("the scribe reply was not usable: {0}")]
    Invalid(String),
    #[error(transparent)]
    Memory(#[from] MemoryError),
}

/// The prompts of `session` after the decision `mark` names (at most 30), their tool facts and the commits since.
pub fn load_span(_db: &Db, _session: &SessionId, _mark: &RunMark) -> Result<ScribeSpan> {
    unimplemented!("47-04a: load_span")
}

/// The rows of a JSON reply; the error names the first rule broken.
pub fn parse_reply(_text: &str, _known: &BTreeSet<String>) -> std::result::Result<Vec<ScribeRow>, String> {
    unimplemented!("47-04a: parse_reply")
}

// [SOT:mem:scribe] One utility call per span; rows go through insert_unique after the redactor.
pub async fn run_scribe(
    _models: &dyn Models,
    _store: &MemoryStore,
    _span: &ScribeSpan,
    _tags: &[String],
    _redactor: Option<&dyn Redactor>,
) -> std::result::Result<ScribeReport, ScribeError> {
    unimplemented!("47-04a: run_scribe")
}
