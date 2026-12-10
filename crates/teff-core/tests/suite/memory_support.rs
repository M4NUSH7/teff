//! Shared setup for the `memory_*` tests: a temporary database, rows written straight into it,
//! scripted utility models and scripted judge answers. Included with `#[path]`.

#![allow(dead_code)]

use std::sync::Arc;

use teff_core::models::{Models, PickError, Picked};
use teff_core::protocol::Role;
use teff_gate::ask::Asker;
use teff_gate::protocol::{Answer, Card, Decoded, Question};
use teff_provider::fallback::ModelKey;
use teff_provider::{ProviderError, Usage};
use teff_store::Db;

pub use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};

pub fn open_db() -> (tempfile::TempDir, Arc<Db>) {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&tmp.path().join("teff.db")).unwrap());
    (tmp, db)
}

pub fn session(db: &Db, id: &str, agent: Option<&str>, role: &str) {
    let (id, agent, role) = (id.to_string(), agent.map(str::to_string), role.to_string());
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO sessions (id, role, agent_name, mode, output_style, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'auto', 'efficient', 0, 0)",
            (id, role, agent),
        )?;
        Ok(())
    })
    .unwrap();
}

/// A user message and an assistant message for `turn`.
pub fn turn(db: &Db, session: &str, turn: u32, prompt: &str, answer: &str) {
    let (session, prompt, answer) = (session.to_string(), prompt.to_string(), answer.to_string());
    db.write(move |tx| {
        for (seq, role, text) in [(0, "user", prompt), (1, "assistant", answer)] {
            tx.execute(
                "INSERT INTO messages (id, session_id, turn, seq, role, content, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0)",
                (format!("{session}-{turn}-{seq}"), &session, turn, seq, role, text),
            )?;
        }
        Ok(())
    })
    .unwrap();
}

pub fn decision(db: &Db, id: &str, session: &str, turn: u32, input: &str, tags: &[&str], created_at: i64) {
    let (id, session, input) = (id.to_string(), session.to_string(), input.to_string());
    let tags = serde_json::to_string(tags).unwrap();
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO decisions (id, session_id, turn, input, understanding, created_at, updated_at, sot_tags)
             VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?5, ?6)",
            (id, session, turn, input, created_at, tags),
        )?;
        Ok(())
    })
    .unwrap();
}

pub fn summary(db: &Db, session: &str, turn: u32, status: &str, text: &str, tags: &[&str], created_at: i64) {
    let (session, status, text) = (session.to_string(), status.to_string(), text.to_string());
    let tags = serde_json::to_string(tags).unwrap();
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO turn_summaries (session_id, turn, status, summary, sot_tags, model, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
            (session, turn, status, text, tags, created_at),
        )?;
        Ok(())
    })
    .unwrap();
}

pub fn count(db: &Db, sql: &str) -> i64 {
    db.flush().unwrap();
    db.read(|c| Ok(c.query_row(sql, [], |r| r.get::<_, i64>(0))?)).unwrap()
}

/// A scripted provider answering with these texts in order, and the models over it.
pub fn models(replies: &[&str]) -> (ScriptedProvider, StaticModels) {
    let script = ScriptedProvider::new(replies.iter().map(|r| text_reply(r)).collect());
    (script.clone(), StaticModels::new(Arc::new(script)))
}

pub fn answer(decoded: Decoded, p: f32) -> Answer {
    Answer {
        probabilities: vec![p],
        decoded,
        checkpoint: "test".into(),
        cached: false,
    }
}

pub fn yes() -> Answer {
    answer(Decoded::Noul(true), 0.95)
}

pub fn no() -> Answer {
    answer(Decoded::Noul(false), 0.05)
}

pub fn unknown() -> Answer {
    answer(Decoded::Unknown, 0.5)
}

pub fn choice(i: usize) -> Answer {
    answer(Decoded::Choice(i), 0.9)
}

/// An asker whose answers come from `f(card text, question index)`.
pub fn asker(f: impl Fn(&str, usize) -> Answer + Send + Sync + 'static) -> Arc<Asker> {
    Arc::new(Asker::scripted(Arc::new(move |_use, card: &Card, qs: &[Question]| {
        (0..qs.len()).map(|i| f(&card.text, i)).collect()
    })))
}

/// Models with nothing configured for any role.
pub struct NoModels;

impl Models for NoModels {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        Err(PickError::NoModel { role, hint: "set the utility role".into() })
    }

    fn report(&self, _key: &ModelKey, _err: &ProviderError) {}

    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        None
    }
}
