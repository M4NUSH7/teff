//! Retrieval puts the pipeline's packet text into the dynamic block's memories section when the relevance gate passes.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::future::BoxFuture;
use teff_gate::ask::{Asker, Use};
use teff_gate::card::{CardBuilder, Counter};
use teff_gate::protocol::{Decoded, Kind, Question};

use super::ask::{AskAnswer, AskPipeline, AskRequest};
use super::keywords::{has_short_word, keywords_with};
use super::ledger::{self, Known};
use super::recall::RecallIndex;
use super::store::{MemoryStore, VerifyState};
use super::verify::{PROMPT_GIT_CHECKS, Verifier};
use crate::config::RecallWeights;
use crate::context::{DynamicSection, TurnInfo, TurnPart};
use teff_store::now_ms;

/// Tokens of the gate card.
const CARD_TOKENS: usize = 800;
/// Tokens of the prompt in the card: the rest is the label.
const PROMPT_TOKENS: usize = 700;

// [SOT:mem:inject] The memories section: one relevance gate on the prompt, then one pipeline call; no unfiltered fallback.
pub struct Retrieval {
    index: Arc<RecallIndex>,
    verifier: Arc<Verifier>,
    caught_up: Arc<AtomicBool>,
    asker: Option<Arc<Asker>>,
    pipeline: Option<Arc<dyn AskPipeline>>,
    budget: usize,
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
            pipeline: None,
            budget,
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
    pub fn with_pipeline(mut self, pipeline: Arc<dyn AskPipeline>) -> Self {
        self.pipeline = Some(pipeline);
        self
    }

    /// The section text for `prompt`; `None` when the gate, the pipeline or the budget gives nothing.
    pub async fn build(&self, prompt: &str) -> Option<String> {
        let harness = self.harness.get();
        if self.budget == 0 || !harness.memory_inject || !harness.prompt.memory {
            return None;
        }
        let (index, caught_up, text) = (self.index.clone(), self.caught_up.clone(), prompt.to_string());
        let keyed = tokio::task::spawn_blocking(move || has_keywords(&index, &caught_up, &text)).await.ok()?;
        if !keyed {
            return None;
        }
        let pipeline = self.pipeline.clone()?;
        let asker = self.asker.clone().filter(|a| a.has_model_tier())?;
        if !relevant(asker, prompt).await {
            return None;
        }
        let (request, budget) = (AskRequest { question: prompt.to_string(), ..AskRequest::default() }, self.budget);
        let verifier = self.verifier.clone();
        let text = tokio::task::spawn_blocking(move || pipeline.ask(&request, budget).ok().and_then(|a| verified(&verifier, a, budget)))
            .await
            .ok()??;
        (crate::tokens::count(&text) <= self.budget).then_some(text)
    }
}

// [SOT:mem:verify] A stale memory, or one that cannot be checked, is never injected (D5).
fn verified(verifier: &Verifier, mut answer: AskAnswer, budget: usize) -> Option<String> {
    if answer.packet.no_record {
        return None;
    }
    verifier.begin_prompt();
    let store = MemoryStore::new(verifier.db.clone());
    let before = answer.packet.items.len();
    answer.packet.items.retain(|item| holds(verifier, &store, &item.id));
    if answer.packet.items.len() == before {
        return Some(answer.text);
    }
    if answer.packet.items.is_empty() {
        return None;
    }
    answer.packet.coverage.passed = answer.packet.items.len();
    let exhaustive = answer.text.lines().next().is_some_and(|line| line.contains(", exhaustive"));
    Some(answer.packet.render_marked(budget, exhaustive))
}

/// Whether the record `id` may be injected: a stored memory needs the ledger's word, a live `valid_to` and fresh citations.
fn holds(verifier: &Verifier, store: &MemoryStore, id: &str) -> bool {
    let Some(key) = id.strip_prefix("mem:") else { return true };
    match store.get(key) {
        Ok(None) => true,
        Ok(Some(m)) => {
            m.valid_to.is_none_or(|t| t > now_ms())
                && ledger::known(store.db(), key) == Known::Yes
                && verifier.check_id(id).is_ok_and(|state| state != VerifyState::Stale)
        }
        Err(_) => false,
    }
}

/// True when the prompt has a keyword the index can match; the first call also indexes older rows.
fn has_keywords(index: &RecallIndex, caught_up: &AtomicBool, text: &str) -> bool {
    if !caught_up.swap(true, Ordering::Relaxed) && index.reindex(false).is_err() {
        return false;
    }
    let short = if has_short_word(text) {
        match index.short_keys() {
            Ok(keys) => keys,
            Err(_) => return false,
        }
    } else {
        Default::default()
    };
    // No keyword, no memory.
    !keywords_with(text, &|w| short.contains(w)).is_empty()
}

/// Whether the gate says the project's memory bears on the prompt.
async fn relevant(asker: Arc<Asker>, prompt: &str) -> bool {
    let counter = asker.counter();
    let prompt = head_within(prompt, &counter, PROMPT_TOKENS);
    let mut card = CardBuilder::new(counter, CARD_TOKENS);
    card.field("prompt", &prompt, 1);
    let question = Question {
        kind: Kind::Noul,
        text: "relevant: does the project's memory bear on the prompt?".into(),
        options: Vec::new(),
    };
    let items = vec![(card.build(), vec![question])];
    let answers = tokio::task::spawn_blocking(move || asker.ask_batch(Use::MemoryRelevant, &items))
        .await
        .unwrap_or_default();
    answers.first().and_then(|row| row.first()).is_some_and(|a| a.decoded == Decoded::Noul(true))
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

impl TurnPart for Retrieval {
    fn section(&self) -> DynamicSection {
        DynamicSection::Memories
    }

    fn render<'a>(&'a self, t: &'a TurnInfo) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move { self.build(&t.prompt).await })
    }
}
