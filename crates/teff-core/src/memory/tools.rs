//! Read-only memory search and body lookup shared by the CLI and model tools.

use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::Value;
use teff_store::Db;

use super::ask::AskPipeline;
use super::recall::{DEFAULT_LIMIT, Filters, Hit, MessageHit, Query, RecallIndex, leave_prompt_rows_out};
use super::support::PacketLog;
use super::tool::MemoryTool;
use super::{LinkKind, MemoryError, MemoryStore, Result, archive, store::VerifyState, verify::Verifier};
use crate::config::{MemoryMode, Settings};
use crate::sot::SotState;
use crate::tool::{AgentInfo, Tool, ToolProvider};

// [SOT:mem:tools] The memory query surface behind the CLI and the one `memory` tool.
#[derive(Clone)]
pub struct MemoryTools {
    pub db: Arc<Db>,
    pub root: PathBuf,
    pub settings: Arc<Settings>,
    pub(super) pipeline: Option<Arc<dyn AskPipeline>>,
    pub(super) log: Option<Arc<PacketLog>>,
    pub(super) sot: Option<Arc<SotState>>,
}

impl MemoryTools {
    pub fn new(db: Arc<Db>, root: PathBuf, settings: Arc<Settings>) -> Self {
        MemoryTools { db, root, settings, pipeline: None, log: None, sot: None }
    }

    /// The pipeline `ask` answers through.
    pub fn with_pipeline(mut self, pipeline: Arc<dyn AskPipeline>) -> Self {
        self.pipeline = Some(pipeline);
        self
    }

    /// The log each `ask` packet is recorded in.
    pub fn with_log(mut self, log: Arc<PacketLog>) -> Self {
        self.log = Some(log);
        self
    }

    /// The vocabulary `note` tags by path with.
    pub fn with_sot(mut self, sot: Arc<SotState>) -> Self {
        self.sot = Some(sot);
        self
    }

    pub fn find(&self, query: &Query) -> Result<String> {
        let index = RecallIndex::new(self.db.clone(), self.settings.config.memory.recall.weights);
        let limit = if query.limit == 0 { DEFAULT_LIMIT } else { query.limit };
        let mut hits = index.query(&Query { limit: limit.saturating_mul(4), ..query.clone() })?;
        leave_prompt_rows_out(&mut hits, &query.words);
        hits.truncate(limit);
        let mut out = render_hits(&hits);
        if query.deep {
            out.push_str(&render_messages(&index.deep(query, hits.len())?));
        }
        Ok(out)
    }

    pub fn show(&self, id: &str, chain: bool) -> Result<String> {
        self.db.flush()?;
        let store = MemoryStore::new(self.db.clone());
        let verifier = Verifier::new(self.db.clone(), self.root.clone());
        let mut pending = VecDeque::from([id.to_string()]);
        let mut seen = BTreeSet::new();
        let mut out = String::new();
        while let Some(id) = pending.pop_front() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let row = self.db.read(|c| {
                Ok(c.query_row(
                    "SELECT kind, coalesce(nullif(body, ''), line), source_ref FROM recall_rows WHERE id = ?1",
                    [&id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                )
                .optional()?)
            })?;
            let Some((kind, mut body, source)) = row else {
                if out.is_empty() {
                    return Err(MemoryError::NotFound(id));
                }
                let _ = writeln!(out, "{id} unavailable");
                continue;
            };
            let archived = [&id, &source].into_iter().find(|s| s.starts_with("archive:")).cloned();
            let verify = match &archived {
                Some(reference) => {
                    let library = self.db.path().parent().map(PathBuf::from).unwrap_or_default();
                    match archive::read_entry(&library, reference) {
                        Ok(Some(text)) => {
                            body = text;
                            VerifyState::Verified
                        }
                        Ok(None) => VerifyState::Unchecked,
                        Err(error) => {
                            body = format!("{body}\n[archive entry unavailable: {error}]");
                            VerifyState::Stale
                        }
                    }
                }
                None => verifier.check_id(&id)?,
            };
            let mut sources = vec![source];
            let mut links = Vec::new();
            let mut follow = Vec::new();
            if let Some(raw) = id.strip_prefix("mem:") {
                if let Some(memory) = store.get(raw)? {
                    body = memory.content;
                    sources.extend(memory.sources);
                    if let Some(previous) = memory.supersedes {
                        let previous = format!("mem:{previous}");
                        links.push(format!("supersedes {previous}"));
                        follow.push(previous);
                    }
                }
                for link in store.links(raw)? {
                    let other = if link.source == raw { &link.target } else { &link.source };
                    links.push(format!(
                        "{} mem:{} -> mem:{}",
                        link.kind.as_str(),
                        link.source,
                        link.target
                    ));
                    if link.kind == LinkKind::Supersedes {
                        follow.push(format!("mem:{other}"));
                    }
                }
                let newer: Vec<String> = self.db.read(|c| {
                    let mut stmt = c.prepare("SELECT id FROM memories WHERE supersedes = ?1 ORDER BY id")?;
                    Ok(stmt.query_map([raw], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
                })?;
                for newer in newer {
                    links.push(format!("superseded-by mem:{newer}"));
                    follow.push(format!("mem:{newer}"));
                }
            }
            sources.retain(|s| !s.is_empty());
            sources.sort();
            sources.dedup();
            links.sort();
            links.dedup();
            let _ = writeln!(
                out,
                "{id} {kind}\n{body}\nsources: {}\nlinks: {}\nverify: {}\n",
                sources.join(", "),
                links.join(", "),
                verify.as_str()
            );
            if chain {
                for source in sources {
                    let resolved = self.db.read(|c| {
                        Ok(c.query_row("SELECT id FROM recall_rows WHERE id IN (?1, 'dec:' || ?1, 'turn:' || ?1, 'mem:' || ?1) ORDER BY id = ?1 DESC, id LIMIT 1", [&source], |r| r.get::<_, String>(0)).optional()?)
                    })?;
                    if let Some(source) = resolved {
                        follow.push(source);
                    }
                }
                pending.extend(follow);
            }
        }
        Ok(out)
    }
}

pub fn render_hits(hits: &[Hit]) -> String {
    let mut out = String::new();
    for hit in hits {
        let date = DateTime::from_timestamp_millis(hit.at)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| hit.at.to_string());
        let line: String = hit
            .line
            .chars()
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .take(200)
            .collect();
        let _ = writeln!(
            out,
            "{} {} {date} [{}] {} {line}",
            hit.id,
            hit.kind.as_str(),
            hit.tags.join(","),
            hit.verify.as_str()
        );
    }
    out
}

/// Message hits, one per line, each marked `message` with its session and turn as the id.
pub fn render_messages(hits: &[MessageHit]) -> String {
    let mut out = String::new();
    for hit in hits {
        let date = DateTime::from_timestamp_millis(hit.at)
            .map(|d| d.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| hit.at.to_string());
        let line: String = hit.line.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).take(200).collect();
        let _ = writeln!(out, "msg:{}:{} message {date} [] unchecked {line}", hit.session, hit.turn);
    }
    out
}

pub(super) fn date(value: Option<String>) -> std::result::Result<Option<i64>, String> {
    value
        .map(|s| {
            s.parse::<i64>()
                .ok()
                .or_else(|| DateTime::parse_from_rfc3339(&s).ok().map(|d| d.timestamp_millis()))
                .or_else(|| {
                    NaiveDate::parse_from_str(&s, "%Y-%m-%d")
                        .ok()
                        .and_then(|d| d.and_hms_opt(0, 0, 0))
                        .map(|d| d.and_utc().timestamp_millis())
                })
                .ok_or_else(|| format!("invalid date `{s}`; use YYYY-MM-DD, RFC3339 or epoch milliseconds"))
        })
        .transpose()
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FindInput {
    words: Vec<String>,
    path: Option<String>,
    symbol: Option<String>,
    sot: Option<String>,
    kind: Option<String>,
    status: Option<String>,
    role: Option<String>,
    run: Option<String>,
    since: Option<String>,
    until: Option<String>,
    #[serde(alias = "as-of")]
    as_of: Option<String>,
    deep: bool,
    limit: Option<usize>,
}

pub fn find_query(input: &Value) -> std::result::Result<Query, String> {
    let a: FindInput = serde_json::from_value(input.clone()).map_err(|e| e.to_string())?;
    Ok(Query {
        words: a.words,
        filters: Filters {
            path: a.path,
            symbol: a.symbol,
            sot: a.sot,
            kind: a.kind,
            status: a.status,
            role: a.role,
            run: a.run,
            since: date(a.since)?,
            until: date(a.until)?,
            as_of: date(a.as_of)?,
            ..Filters::default()
        },
        deep: a.deep,
        limit: a.limit.unwrap_or(10),
        content_only: false,
    })
}

impl ToolProvider for MemoryTools {
    fn tools(&self, _agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        if self.settings.config.memory.mode == MemoryMode::Off {
            return Vec::new();
        }
        vec![Arc::new(MemoryTool::new(self.clone())) as Arc<dyn Tool>]
    }
}
