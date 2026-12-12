//! Retrieval fits relevant or unfiltered BM25 memory lines from the recall index into the dynamic block's budget.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::future::BoxFuture;
use teff_gate::ask::{Asker, Use};
use teff_gate::card::{CardBuilder, Counter};
use teff_gate::protocol::{Decoded, Kind, Question};

use super::ask::AskPipeline;
use super::keywords::{has_short_word, keywords_with};
use super::recall::{Filters, Query, RecallIndex};
use super::store::{MemoryStore, Trust, VerifyState};
use super::verify::{PROMPT_GIT_CHECKS, Verifier};
use crate::config::RecallWeights;
use crate::context::{DynamicSection, TurnInfo, TurnPart};
use crate::tokens;

/// Candidates read from the store for one prompt.
const CANDIDATES: usize = 10;
/// Tokens of one judge card.
const CARD_TOKENS: usize = 800;
/// Tokens of the prompt in a card: the rest is the memory and the labels.
const PROMPT_TOKENS: usize = 700;

/// One memory line the index found: the memory id and its index line.
struct Line {
    id: String,
    content: String,
}

pub struct Retrieval {
    index: Arc<RecallIndex>,
    verifier: Arc<Verifier>,
    caught_up: Arc<AtomicBool>,
    asker: Option<Arc<Asker>>,
    budget: usize,
    unfiltered_max: usize,
    harness: crate::config::HarnessCell,
}

impl Retrieval {
    /// `budget` is `context.memory_budget`, in tokens.
    pub fn new(store: Arc<MemoryStore>, asker: Option<Arc<Asker>>, budget: usize) -> Self {
        let index = Arc::new(RecallIndex::new(store.db().clone(), RecallWeights::default()));
        let verifier = Arc::new(Verifier::new(store.db().clone(), store.root()).per_session(PROMPT_GIT_CHECKS));
        Retrieval {
            index,
            verifier,
            caught_up: Arc::new(AtomicBool::new(false)),
            asker,
            budget,
            unfiltered_max: 5,
            harness: crate::config::HarnessCell::default(),
        }
    }

    /// The bm25 column weights, `memory.recall.weights`.
    pub fn with_weights(mut self, weights: RecallWeights) -> Self {
        self.index = Arc::new(self.index.reweighted(weights));
        self
    }

    /// The project root citations are checked under; the working folder without one.
    pub fn with_root(mut self, root: PathBuf) -> Self {
        self.verifier = Arc::new(Verifier::new(self.verifier.db.clone(), root).per_session(PROMPT_GIT_CHECKS));
        self
    }

    /// Git processes the session's citation checks have started.
    pub fn git_checks(&self) -> usize {
        self.verifier.git_runs()
    }

    pub fn with_harness(mut self, harness: crate::config::HarnessCell) -> Self {
        self.harness = harness;
        self
    }

    /// The pipeline the section is asked of; without one the section is empty.
    pub fn with_pipeline(self, _pipeline: Arc<dyn AskPipeline>) -> Self {
        unimplemented!("47-12: with_pipeline")
    }

    pub fn with_unfiltered_max(mut self, max: usize) -> Self {
        self.unfiltered_max = max;
        self
    }

    /// The section text for `prompt`; `None` when nothing relevant was found.
    pub async fn build(&self, prompt: &str) -> Option<String> {
        let harness = self.harness.get();
        if self.budget == 0 || !harness.memory_inject || !harness.prompt.memory {
            return None;
        }
        let (index, caught_up, text) = (self.index.clone(), self.caught_up.clone(), prompt.to_string());
        let (verifier, limit) = (self.verifier.clone(), CANDIDATES.max(self.unfiltered_max));
        let found = tokio::task::spawn_blocking(move || lines(&index, &verifier, &caught_up, &text, limit))
            .await
            .ok()??;
        if found.is_empty() {
            return None;
        }
        let asker = self.asker.clone().filter(|a| a.has_model_tier());
        let (mut kept, unfiltered) = match asker {
            Some(asker) => {
                let mut found = found;
                let extra = found.split_off(found.len().min(CANDIDATES));
                let (mut kept, unfiltered) = filter(asker, prompt, found).await;
                if unfiltered {
                    kept.extend(extra);
                }
                (kept, unfiltered)
            }
            None => (found, true),
        };
        let header = if unfiltered {
            // [SOT:mem:fallback] No tier or all unknown answers uses bounded BM25 hits.
            kept.truncate(self.unfiltered_max);
            "memories (unfiltered):"
        } else {
            "memories:"
        };
        fit(header, &kept, self.budget)
    }
}

/// Fresh, non-imported memory lines for `text` whose citations still hold, best first; the first call also indexes older rows.
fn lines(index: &RecallIndex, verifier: &Verifier, caught_up: &AtomicBool, text: &str, limit: usize) -> Option<Vec<Line>> {
    if !caught_up.swap(true, Ordering::Relaxed) {
        index.reindex(false).ok()?;
    }
    let short = if has_short_word(text) { index.short_keys().ok()? } else { Default::default() };
    let words = keywords_with(text, &|w| short.contains(w));
    // No keyword, no memory: the index would answer a filter-only query with its newest rows.
    if words.is_empty() {
        return None;
    }
    let filters = Filters {
        kind: Some("memory".into()),
        status: Some("fresh".into()),
        exclude_trust: Some(Trust::Imported),
        ..Filters::default()
    };
    // Twice the limit, so rows dropped as stale leave the section as full as the index allows.
    let hits = index.query(&Query { words, filters, limit: limit.saturating_mul(2), deep: false, content_only: true }).ok()?;
    verifier.begin_prompt();
    let lines: Vec<Line> = hits
        .into_iter()
        // [SOT:mem:verify] Verify before step 0: a stale memory, or one that cannot be read back, is never injected (D5).
        .filter(|h| verifier.check_id(&h.id).is_ok_and(|state| state != VerifyState::Stale))
        .take(limit)
        .map(|h| Line { id: h.id.strip_prefix("mem:").unwrap_or(&h.id).to_string(), content: h.line })
        .collect();
    (!lines.is_empty()).then_some(lines)
}

/// The candidates the judge calls relevant, most probable first, ties in BM25 order.
async fn filter(asker: Arc<Asker>, prompt: &str, found: Vec<Line>) -> (Vec<Line>, bool) {
    let counter = asker.counter();
    let prompt = head_within(prompt, &counter, PROMPT_TOKENS);
    let items: Vec<_> = found
        .iter()
        .map(|m| {
            let mut card = CardBuilder::new(counter.clone(), CARD_TOKENS);
            card.field("prompt", &prompt, 1).field("memory", &m.content, 2);
            let q = Question {
                kind: Kind::Noul,
                text: "relevant: does the memory bear on the prompt?".into(),
                options: Vec::new(),
            };
            (card.build(), vec![q])
        })
        .collect();
    let answers = tokio::task::spawn_blocking(move || asker.ask_batch(Use::MemoryRelevant, &items))
        .await
        .unwrap_or_default();
    if answers.iter().all(|row| row.first().is_none_or(|a| a.decoded == Decoded::Unknown)) {
        return (found, true);
    }
    let mut kept: Vec<(f32, usize)> = answers
        .iter()
        .enumerate()
        .filter_map(|(i, row)| {
            let a = row.first()?;
            (a.decoded == Decoded::Noul(true)).then(|| (a.probabilities.first().copied().unwrap_or(0.0), i))
        })
        .collect();
    kept.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut found: Vec<Option<Line>> = found.into_iter().map(Some).collect();
    (kept.into_iter().filter_map(|(_, i)| found.get_mut(i)?.take()).collect(), false)
}

/// The longest head of `text` that `count` puts within `max` tokens, found once so the card
/// builder never has to trim a long prompt word by word.
fn head_within(text: &str, count: &Counter, max: usize) -> String {
    let text: String = text.chars().take(max * 12).collect();
    if count(&text) <= max {
        return text;
    }
    let chars: Vec<char> = text.chars().collect();
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if count(&chars[..mid].iter().collect::<String>()) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect()
}

/// `header` and one line per memory, as many as the budget holds; the header counts.
fn fit(header: &str, memories: &[Line], budget: usize) -> Option<String> {
    let mut text = header.to_string();
    let mut any = false;
    for m in memories {
        let next = format!("{text}\n- [{}] {}", m.id, m.content);
        if tokens::count(&next) > budget {
            break;
        }
        text = next;
        any = true;
    }
    any.then_some(text)
}

impl TurnPart for Retrieval {
    fn section(&self) -> DynamicSection {
        DynamicSection::Memories
    }

    fn render<'a>(&'a self, t: &'a TurnInfo) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move { self.build(&t.prompt).await })
    }
}
