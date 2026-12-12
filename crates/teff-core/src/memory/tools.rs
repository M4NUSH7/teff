//! Read-only memory search and body lookup shared by the CLI and model tools.

use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, NaiveDate};
use futures_util::future::BoxFuture;
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{Value, json};
use teff_store::Db;

use super::ask::AskPipeline;
use super::recall::{Filters, Hit, MessageHit, Query, RecallIndex};
use super::support::PacketLog;
use super::{LinkKind, MemoryError, MemoryStore, Result, archive, store::VerifyState, verify::Verifier};
use crate::config::Settings;
use crate::sot::SotState;
use crate::tool::{Action, ActionError, ActionKind, AgentInfo, Tool, ToolCx, ToolDef, ToolOutput, ToolProvider};

// [SOT:mem:tools] Shared read-only query surface for memory_find and memory_show.
pub struct MemoryTools {
    pub db: Arc<Db>,
    pub root: PathBuf,
    pub settings: Arc<Settings>,
}

impl MemoryTools {
    pub fn new(db: Arc<Db>, root: PathBuf, settings: Arc<Settings>) -> Self {
        MemoryTools { db, root, settings }
    }

    /// The pipeline `ask` answers through.
    pub fn with_pipeline(self, _pipeline: Arc<dyn AskPipeline>) -> Self {
        unimplemented!("47-06a: with_pipeline")
    }

    /// The log each `ask` packet is recorded in.
    pub fn with_log(self, _log: Arc<PacketLog>) -> Self {
        unimplemented!("47-06a: with_log")
    }

    /// The vocabulary `note` tags by path with.
    pub fn with_sot(self, _sot: Arc<SotState>) -> Self {
        unimplemented!("47-06a: with_sot")
    }

    pub fn find(&self, query: &Query) -> Result<String> {
        let index = RecallIndex::new(self.db.clone(), self.settings.config.memory.recall.weights);
        let hits = index.query(query)?;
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

fn date(value: Option<String>) -> std::result::Result<Option<i64>, String> {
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShowInput {
    id: String,
    #[serde(default)]
    chain: bool,
}

fn show_input(input: &Value) -> std::result::Result<ShowInput, String> {
    let a: ShowInput = serde_json::from_value(input.clone()).map_err(|e| e.to_string())?;
    if a.id.trim().is_empty() {
        return Err("id must not be empty".into());
    }
    Ok(a)
}

impl ToolProvider for MemoryTools {
    fn tools(&self, _agent: &AgentInfo) -> Vec<Arc<dyn Tool>> {
        let mut properties = json!({"words": {"type": "array", "items": {"type": "string"}},
            "deep": {"type": "boolean", "default": false}, "limit": {"type": "integer", "minimum": 0, "default": 10}});
        for name in [
            "path", "symbol", "sot", "kind", "status", "role", "run", "since", "until", "as_of",
        ] {
            properties[name] = json!({"type": "string"});
        }
        [("memory_find", "Search memory; returns id, kind, date, tags, verify state and a 200-character line.",
            json!({"type": "object", "properties": properties, "additionalProperties": false})),
         ("memory_show", "Open a memory body, sources, links and verification; chain follows supersede and source links.",
            json!({"type": "object", "properties": {"id": {"type": "string"}, "chain": {"type": "boolean", "default": false}}, "required": ["id"], "additionalProperties": false}))]
            .into_iter().map(|(name, description, schema)| Arc::new(MemoryTool {
                def: ToolDef { name: name.into(), description: description.into(), schema, read_only: true },
                memory: MemoryTools::new(self.db.clone(), self.root.clone(), self.settings.clone()),
            }) as Arc<dyn Tool>).collect()
    }
}

struct MemoryTool {
    def: ToolDef,
    memory: MemoryTools,
}

impl Tool for MemoryTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        input
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| input.get("words").map(Value::to_string).unwrap_or_default())
            .chars()
            .take(80)
            .collect()
    }

    fn actions(&self, input: &Value, _cx: &ToolCx) -> std::result::Result<Vec<Action>, ActionError> {
        if self.def.name == "memory_find" {
            find_query(input)?;
        } else {
            show_input(input)?;
        }
        Ok(vec![Action::new(
            ActionKind::Read,
            format!("{} {}", self.def.name, self.target(input)),
        )])
    }

    fn call<'a>(&'a self, input: Value, _cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let memory = MemoryTools::new(
                self.memory.db.clone(),
                self.memory.root.clone(),
                self.memory.settings.clone(),
            );
            let find = self.def.name == "memory_find";
            let work = if find {
                match find_query(&input) {
                    Ok(query) => tokio::task::spawn_blocking(move || memory.find(&query)),
                    Err(e) => return ToolOutput::failed(e),
                }
            } else {
                match show_input(&input) {
                    Ok(a) => tokio::task::spawn_blocking(move || memory.show(&a.id, a.chain)),
                    Err(e) => return ToolOutput::failed(e),
                }
            };
            match work.await {
                Ok(Ok(text)) => ToolOutput::ok(text),
                Ok(Err(e)) => ToolOutput::failed(e.to_string()),
                Err(e) => ToolOutput::failed(e.to_string()),
            }
        })
    }
}
