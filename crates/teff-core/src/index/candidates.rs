//! The files listed at the start of a request, each dropped after its first read.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use teff_store::Db;

use super::{CodeIndex, SymbolId, strip};
use crate::memory::tagging::resolve_phrase;
use crate::sot::Vocabulary;

struct Entry {
    file: String,
    score: u32,
    reason: String,
}

// [SOT:nav:candidates] Up to ten files likely to matter, with the reason for each; no symbols.
pub struct CandidateSet {
    items: std::sync::Mutex<Vec<Entry>>,
}

/// The candidate files for `prompt`, at most `max`; reads the index, the vocabulary and the store, never a model.
pub fn build(index: &CodeIndex, db: &Db, vocab: &Vocabulary, prompt: &str, max: usize) -> CandidateSet {
    let max = max.min(10);
    if max == 0 {
        return CandidateSet { items: std::sync::Mutex::new(Vec::new()) };
    }
    let indexed: BTreeSet<String> = index
        .read(|c| {
            let mut stmt = c
                .prepare("SELECT path FROM index_files WHERE lang IS NOT NULL AND error IS NULL ORDER BY path")?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows.into_iter().collect::<BTreeSet<String>>())
        })
        .unwrap_or_default();
    if indexed.is_empty() {
        return CandidateSet { items: std::sync::Mutex::new(Vec::new()) };
    }

    let mut hits: BTreeMap<String, Entry> = BTreeMap::new();

    let mut seen = BTreeSet::new();
    let words: Vec<&str> = prompt
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == ':' || c == '.'))
        .map(|w| w.trim_matches(|c| c == '.' || c == ':'))
        .filter(|w| is_identifier(*w))
        .filter(|w| seen.insert(*w))
        .take(20)
        .collect();
    for word in words {
        let Ok(syms) = index.resolve_name(word) else {
            continue;
        };
        let mut files = BTreeSet::new();
        for sym in syms {
            if indexed.contains(&sym.file) && files.insert(sym.file.clone()) {
                hit(&mut hits, &sym.file, 3, format!("names {word}"));
            }
        }
    }

    let mut named = BTreeSet::new();
    for raw in prompt.split_whitespace() {
        let trimmed = raw.trim_matches(|c| {
            matches!(c, '"' | '\'' | '`' | ',' | ';' | ':' | '(' | ')' | '[' | ']' | '<' | '>')
        });
        let mut word = trimmed.trim_end_matches('.').replace('\\', "/");
        if let Some(rest) = word.strip_prefix("./") {
            word = rest.to_string();
        }
        if indexed.contains(&word) && named.insert(word.clone()) {
            hit(&mut hits, &word, 3, "named in the request".to_string());
        }
    }

    let tags = resolve_phrase(vocab, prompt);
    for tag in &tags {
        for file in &indexed {
            if vocab.path_matches(tag, file) {
                hit(&mut hits, file, 2, format!("tag {tag}"));
            }
        }
    }

    let touched: Vec<String> = db
        .read(|c| {
            let mut stmt = c.prepare(
                r#"SELECT paths FROM turn_facts WHERE kind = 'tool' AND tool IN ('edit', 'write') AND error IS NULL AND (detail IS NULL OR detail NOT LIKE '%"denied":true%') ORDER BY created_at DESC, turn DESC, seq DESC LIMIT 100"#,
            )?;
            let rows = stmt
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap_or_default();
    let mut used = BTreeSet::new();
    for row in &touched {
        for path in serde_json::from_str::<Vec<String>>(row).unwrap_or_default() {
            if indexed.contains(&path) && used.insert(path.clone()) {
                hit(&mut hits, &path, 1, "touched earlier".to_string());
            }
        }
    }

    let mut items: Vec<Entry> = hits.into_values().collect();
    items.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.file.cmp(&b.file)));
    items.truncate(max);
    CandidateSet { items: std::sync::Mutex::new(items) }
}

/// Adds `weight` to `file`'s score; the first channel to hit a file names its reason.
fn hit(hits: &mut BTreeMap<String, Entry>, file: &str, weight: u32, reason: String) {
    match hits.entry(file.to_string()) {
        std::collections::btree_map::Entry::Occupied(mut o) => o.get_mut().score += weight,
        std::collections::btree_map::Entry::Vacant(v) => {
            v.insert(Entry { file: file.to_string(), score: weight, reason });
        }
    }
}

/// Whether `word` is a name worth resolving: snake_case, camelCase, `::` or a dot.
fn is_identifier(word: &str) -> bool {
    word.len() >= 3
        && (word.contains('_') || word.contains("::") || word.contains('.') || has_hump(word))
}

/// Whether an ASCII uppercase letter directly follows a lowercase one somewhere in `word`.
fn has_hump(word: &str) -> bool {
    word.as_bytes()
        .windows(2)
        .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase())
}

impl CandidateSet {
    /// The section text, or `None` when the set is empty.
    pub fn render(&self) -> Option<String> {
        let items = self.items.lock().unwrap_or_else(|p| p.into_inner());
        if items.is_empty() {
            return None;
        }
        let lines: Vec<String> = items.iter().map(|e| format!("- {}  {}", e.file, e.reason)).collect();
        Some(format!("candidates (each leaves the list when read):\n{}", lines.join("\n")))
    }

    /// Drops each of `paths` (project-relative) from the set; a path not in it changes nothing.
    pub fn retire(&self, paths: &[String]) {
        let mut items = self.items.lock().unwrap_or_else(|p| p.into_inner());
        items.retain(|e| !paths.contains(&e.file));
    }

    /// Retires what a finished `read` or `code` call opened: `paths` are its action paths, `input` its arguments.
    pub fn retire_call(&self, tool: &str, input: &Value, paths: &[String], index: Option<&CodeIndex>) {
        match tool {
            "read" => {
                self.retire(paths);
                let Some(ix) = index else { return };
                let Some(name) = input.get("symbol").and_then(Value::as_str) else {
                    return;
                };
                if let Ok(Some(sym)) = ix.symbol(&SymbolId(strip(name).to_string())) {
                    self.retire(&[sym.file]);
                } else if let Ok(syms) = ix.resolve_name(strip(name))
                    && syms.len() == 1
                {
                    self.retire(&[syms[0].file.clone()]);
                }
            }
            "code" => {
                let Some(ix) = index else { return };
                let ops: &[Value] =
                    input.get("ops").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
                for item in std::iter::once(input).chain(ops) {
                    if item.get("op").and_then(Value::as_str) != Some("show") {
                        continue;
                    }
                    let Some(id) = item.get("id").and_then(Value::as_str) else {
                        continue;
                    };
                    if let Ok(Some(sym)) = ix.symbol(&SymbolId(strip(id).to_string())) {
                        self.retire(&[sym.file]);
                    }
                }
            }
            _ => {}
        }
    }
}