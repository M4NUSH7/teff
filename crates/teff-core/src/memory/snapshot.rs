//! Snapshots, export and import: fresh memories as JSONL (a header line, then one memory per
//! line) or as markdown, and the import that moves them into another project.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use teff_store::now_ms;

use super::store::{Filter, Memory, MemoryStore, MemoryType, NewMemory, Staleness, Trust, check_why};
use super::{MAX_CONTENT, MemoryError, Result};
use crate::sot::SotState;

/// `<folder>/.compile-memory-<project>`, the snapshot `/compile-memory` writes.
pub fn snapshot_path(folder: &Path, project: &str) -> PathBuf {
    let name: String = project
        .chars()
        .map(|c| if c.is_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '_' })
        .collect();
    folder.join(format!(".compile-memory-{name}"))
}

/// The fresh memories, oldest first.
fn fresh(store: &MemoryStore) -> Result<Vec<Memory>> {
    let mut all = store.list(&Filter {
        staleness: Some(Staleness::Fresh),
        ..Default::default()
    })?;
    all.reverse();
    Ok(all)
}

/// The header line, then one line per fresh memory.
pub fn export_jsonl(store: &MemoryStore, project: &str) -> Result<String> {
    let mut out = json!({"teff_memory": 1, "project": project, "exported_at": now_ms()}).to_string();
    out.push('\n');
    for m in fresh(store)? {
        let mut line = json!({
            "id": m.id,
            "content": m.content,
            "type": m.kind.as_str(),
            "confidence": m.confidence,
            "sot_tags": m.sot_tags,
            "symbols": m.symbols,
            "staleness": m.staleness.as_str(),
            "created_at": m.created_at,
            "origin": m.origin,
        });
        if let Some(why) = &m.why {
            line["why"] = json!(why);
        }
        if let Some(sha) = &m.file_sha {
            line["file_sha"] = json!(sha);
        }
        out.push_str(&line.to_string());
        out.push('\n');
    }
    Ok(out)
}

/// `- {content} ({type}; {tags})` per line under a heading per type: a readable view.
pub fn export_markdown(store: &MemoryStore) -> Result<String> {
    let all = fresh(store)?;
    let mut out = String::new();
    for kind in MemoryType::ALL {
        let mine: Vec<&Memory> = all.iter().filter(|m| m.kind == kind).collect();
        if mine.is_empty() {
            continue;
        }
        out.push_str(&format!("## {}\n", kind.as_str()));
        for m in mine {
            let tags = if m.sot_tags.is_empty() { String::new() } else { format!("; {}", m.sot_tags.join(", ")) };
            out.push_str(&format!("- {} ({}{tags})\n", m.content, kind.as_str()));
        }
        out.push('\n');
    }
    Ok(out)
}

/// What the importing project knows: its active keywords and its code index.
pub struct ImportContext {
    pub is_active: Box<dyn Fn(&str) -> bool + Send + Sync>,
    pub symbol_exists: Box<dyn Fn(&str) -> bool + Send + Sync>,
}

impl ImportContext {
    /// The vocabulary of `sot` (no keyword is active without one) and the `symbols` table.
    pub fn for_project(store: &MemoryStore, sot: Option<Arc<SotState>>) -> Self {
        let db = store.db().clone();
        ImportContext {
            is_active: Box::new(move |tag| sot.as_ref().is_some_and(|s| s.is_active(tag))),
            symbol_exists: Box::new(move |id| {
                db.read(|c| {
                    Ok(c.query_row("SELECT count(*) FROM cited_symbols WHERE symbol_id = ?1", [id], |r| r.get::<_, i64>(0))? > 0)
                })
                .unwrap_or(false)
            }),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub added: usize,
    /// Contents already stored here.
    pub duplicates: usize,
    /// Tags not active in this project.
    pub tags_dropped: usize,
    /// Symbol ids this project's index does not hold.
    pub symbols_dropped: usize,
    /// Lines that were not a usable memory.
    pub invalid: usize,
    pub project: String,
}

impl ImportReport {
    pub fn line(&self) -> String {
        format!(
            "imported {} from {}: {} already present, {} tags dropped, {} symbols dropped, {} lines skipped",
            self.added, self.project, self.duplicates, self.tags_dropped, self.symbols_dropped, self.invalid
        )
    }
}

#[derive(Deserialize)]
struct Line {
    id: Option<String>,
    content: String,
    #[serde(rename = "type")]
    kind: String,
    confidence: Option<f32>,
    #[serde(default)]
    sot_tags: Vec<String>,
    #[serde(default)]
    symbols: Vec<String>,
    staleness: Option<String>,
    created_at: Option<i64>,
    #[serde(default)]
    why: Option<String>,
    #[serde(default)]
    file_sha: Option<String>,
}

/// Imports an export. A file without the header line is refused. Contents already present are
/// skipped; `origin` is the exporting project; tags and symbols this project lacks are dropped.
pub fn import_jsonl(store: &MemoryStore, text: &str, cx: &ImportContext) -> Result<ImportReport> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let refuse = || MemoryError::Invalid("not a teff memory export: the first line must be the {\"teff_memory\": 1} header".into());
    let header: Value = lines.next().and_then(|l| serde_json::from_str(l).ok()).ok_or_else(refuse)?;
    if header.get("teff_memory").and_then(Value::as_i64) != Some(1) {
        return Err(refuse());
    }
    let project = header.get("project").and_then(Value::as_str).unwrap_or("unknown").to_string();
    let mut have: HashSet<String> = store
        .list(&Filter::default())?
        .into_iter()
        .map(|m| m.content)
        .collect();
    let mut report = ImportReport {
        project: project.clone(),
        ..Default::default()
    };
    for raw in lines {
        let Ok(line) = serde_json::from_str::<Line>(raw) else {
            report.invalid += 1;
            continue;
        };
        let content = line.content.trim().to_string();
        let kind = MemoryType::parse(&line.kind);
        let usable = kind.is_some()
            && !content.is_empty()
            && content.chars().count() <= MAX_CONTENT
            && line.why.as_deref().is_none_or(|why| check_why(why).is_ok());
        let Some(kind) = kind.filter(|_| usable) else {
            report.invalid += 1;
            continue;
        };
        if !have.insert(content.clone()) {
            report.duplicates += 1;
            continue;
        }
        let mut new = NewMemory::new(&content, kind).by(super::ledger::Writer::Import);
        new.confidence = line.confidence.unwrap_or(1.0).clamp(0.0, 1.0);
        for tag in line.sot_tags {
            if (cx.is_active)(&tag) {
                new.sot_tags.push(tag);
            } else {
                report.tags_dropped += 1;
            }
        }
        for symbol in line.symbols {
            if (cx.symbol_exists)(&symbol) {
                new.symbols.push(symbol);
            } else {
                report.symbols_dropped += 1;
            }
        }
        new.staleness = line.staleness.as_deref().and_then(Staleness::parse).unwrap_or(Staleness::Fresh);
        new.created_at = line.created_at;
        new.id = line.id;
        new.why = line.why;
        new.file_sha = line.file_sha;
        new.origin = Some(project.clone());
        new.trust = Trust::Imported;
        store.insert(&new)?;
        report.added += 1;
    }
    Ok(report)
}
