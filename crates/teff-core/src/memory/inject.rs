//! Memories placed in a turn's request by the harness, in mode `auto`.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};

use teff_gate::ask::{Asker, Use};
use teff_gate::protocol::Decoded;
use teff_gate::templates::{self, TemplateId, Vars};

use super::keywords::{has_short_word, keywords_with};
use super::recall::{Hit, MatchOpts, Query, RecallIndex, RecallKind};
use crate::config::MemoryMode;
use crate::engine::Shared;
use crate::links::{self, Rec};
use crate::protocol::SessionId;

/// The fixed line over the placed header lines.
pub const HEADING: &str = "Memory that may apply (memory open <id> for the text):";

/// Most header lines placed in one turn.
const MAX_LINES: usize = 3;
/// Most characters the placed lines may cost together.
const MAX_CHARS: usize = 400;
/// Best candidates the recall query ranks before the relevance ask.
const CANDIDATES: usize = 5;

static SHOWN: LazyLock<Mutex<HashMap<String, HashSet<String>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

// [SOT:mem:auto-inject] Places up to three relevant memory headers after the user's message in mode auto.
/// The text placed after the user's message, or `None`; it runs at every turn.
pub async fn for_turn(shared: &Shared, session: &SessionId, prompt: &str) -> Option<String> {
    let settings = &shared.settings;
    if settings.config.memory.mode != MemoryMode::Auto {
        return None;
    }
    let shown: HashSet<String> = SHOWN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&session.0)
        .cloned()
        .unwrap_or_default();
    let index = RecallIndex::new(shared.db.clone(), settings.config.memory.recall.weights)
        .with_floor(settings.config.memory.recall.floor);
    let text = prompt.to_string();
    let session_branch = crate::git::branch_kind::head_branch(&shared.root);
    let default_branch = settings.workflow.git.base.clone();
    let candidates = tokio::task::spawn_blocking(move || -> Option<Vec<Hit>> {
        index.reindex(false).ok()?;
        let short = if has_short_word(&text) {
            index.short_keys().ok()?
        } else {
            Default::default()
        };
        let words = keywords_with(&text, &|w| short.contains(w));
        if words.is_empty() {
            return None;
        }
        let query = Query {
            words,
            limit: CANDIDATES,
            ..Query::default()
        };
        let mut hits = index.query_with(&query, &MatchOpts::recall()).ok()?;
        hits.retain(|hit| hit.kind == RecallKind::Memory && !shown.contains(&hit.id));
        if hits.is_empty() {
            return None;
        }
        index.prefer_branch(&mut hits, session_branch.as_deref(), &default_branch);
        Some(hits)
    })
    .await
    .ok()
    .flatten()?;
    let asker = shared.get::<Asker>().filter(|asker| asker.has_model_tier())?;
    let counter = asker.counter();
    let rendered = templates::render(TemplateId::MemoryRelevantPrompt, &Vars::new(counter).set("prompt", prompt));
    let items = vec![(rendered.card, rendered.questions)];
    let answers = tokio::task::spawn_blocking(move || asker.ask_batch(Use::MemoryRelevant, &items))
        .await
        .unwrap_or_default();
    if !answers.first().and_then(|row| row.first()).is_some_and(|a| a.decoded == Decoded::Noul(true)) {
        return None;
    }
    let mut lines: Vec<(String, String)> = Vec::new();
    let mut used = 0usize;
    for hit in candidates {
        if lines.len() == MAX_LINES {
            break;
        }
        let rec = Rec {
            id: hit.id.clone(),
            kind: hit.kind.as_str().to_string(),
            at: Some(hit.at),
            summary: hit.line.clone(),
            links: Vec::new(),
            stale: false,
        };
        let line = links::header(&rec);
        let size = line.chars().count() + usize::from(!lines.is_empty());
        if used + size > MAX_CHARS {
            continue;
        }
        used += size;
        lines.push((hit.id, line));
    }
    if lines.is_empty() {
        return None;
    }
    {
        let mut shown = SHOWN.lock().unwrap_or_else(|e| e.into_inner());
        let entry = shown.entry(session.0.clone()).or_default();
        entry.extend(lines.iter().map(|(id, _)| id.clone()));
    }
    let body: Vec<&str> = lines.iter().map(|(_, line)| line.as_str()).collect();
    Some(format!("{HEADING}\n{}", body.join("\n")))
}
