//! The answer cache: remote answers found again by source, model, question and card.

use std::sync::Arc;

use rusqlite::params;
use teff_gate::protocol::{Card, Question};
use teff_store::Db;

use crate::gate::store::{card_sha, question_sha};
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

/// The cache over the `judge_answers` rows the decision sink writes.
pub struct DbAnswerCache {
    db: Arc<Db>,
}

impl DbAnswerCache {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }
}

const HIT_SQL: &str = "SELECT probabilities FROM judge_answers
    WHERE source = ?1 AND judge_model = ?2 AND question_sha = ?3 AND card_sha = ?4
    AND judge = 'remote' AND cached = 0 ORDER BY created_at DESC LIMIT 1";

impl AnswerCache for DbAnswerCache {
    fn get(&self, key: &CacheKey) -> Option<Vec<f32>> {
        let stored = self
            .db
            .read(|c| {
                let mut stmt = c.prepare(HIT_SQL)?;
                let mut rows = stmt.query(params![
                    key.source.as_str(),
                    key.model,
                    key.question_sha,
                    key.card_sha
                ])?;
                match rows.next()? {
                    Some(row) => Ok(Some(row.get::<_, String>(0)?)),
                    None => Ok(None),
                }
            })
            .ok()??;
        let probabilities: Vec<f32> = serde_json::from_str(&stored).ok()?;
        if probabilities.is_empty() || probabilities.iter().any(|p| !p.is_finite() || *p < 0.0) {
            return None;
        }
        Some(probabilities)
    }
}

/// The key of one question about one card, from the card text after redaction.
pub fn key_for(source: Source, model: &str, card: &Card, q: &Question) -> CacheKey {
    CacheKey {
        source,
        model: model.to_string(),
        question_sha: question_sha(q),
        card_sha: card_sha(&card.text),
    }
}

/// Per item and question, the cached probabilities or `None`.
pub fn lookup(
    cache: &dyn AnswerCache,
    source: Source,
    model: &str,
    items: &[(Card, Vec<Question>)],
) -> Vec<Vec<Option<Vec<f32>>>> {
    items
        .iter()
        .map(|(card, questions)| {
            questions.iter().map(|q| cache.get(&key_for(source, model, card, q))).collect()
        })
        .collect()
}
