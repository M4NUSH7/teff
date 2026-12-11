//! The answer cache: remote answers found again by source, model, question and card.

use std::sync::Arc;

use teff_gate::protocol::{Card, Question};
use teff_store::Db;

use crate::judge_transport::Source;

/// What identifies one remembered answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey {
    pub source: Source,
    pub model: String,
    pub question_sha: String,
    pub card_sha: String,
}

// [SOT:judge:cache] A store-backed lookup of earlier remote answers; a miss is the only failure.
pub trait AnswerCache: Send + Sync {
    fn get(&self, key: &CacheKey) -> Option<Vec<f32>>;
}

/// The cache over the `laya_answers` rows the decision sink writes.
#[allow(dead_code)]
pub struct DbAnswerCache {
    db: Arc<Db>,
}

impl DbAnswerCache {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }
}

impl AnswerCache for DbAnswerCache {
    fn get(&self, key: &CacheKey) -> Option<Vec<f32>> {
        let _ = key;
        unimplemented!()
    }
}

/// The key of one question about one card, from the card text after redaction.
pub fn key_for(source: Source, model: &str, card: &Card, q: &Question) -> CacheKey {
    let _ = (source, model, card, q);
    unimplemented!()
}

/// Per item and question, the cached probabilities or `None`.
pub fn lookup(
    cache: &dyn AnswerCache,
    source: Source,
    model: &str,
    items: &[(Card, Vec<Question>)],
) -> Vec<Vec<Option<Vec<f32>>>> {
    let _ = (cache, source, model, items);
    unimplemented!()
}
