//! Inserts a memory unless a live row already holds the same normalised text (47-16).

use rusqlite::{OptionalExtension, params};
use teff_store::now_ms;

use super::Result;
use super::hash::norm_sha;
use super::store::{MemoryStore, NewMemory, Trust};

/// What `insert_unique` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InsertOutcome {
    Created(String),
    Duplicate { existing: String, upgraded: bool },
}

/// How much a trust is worth when a duplicate could raise it.
fn rank(t: Trust) -> u8 {
    match t {
        Trust::User => 3,
        Trust::Harness => 2,
        Trust::Model => 1,
        Trust::Imported => 0,
    }
}

/// The live row with `sha` and its trust and why, if one holds it.
fn live_by_hash(store: &MemoryStore, sha: &str) -> Result<Option<(String, Trust, Option<String>)>> {
    Ok(store.db().read(|c| {
        Ok(c.query_row(
            "SELECT id, trust, why FROM memories WHERE norm_sha = ?1 AND deleted_at IS NULL
             ORDER BY created_at, id LIMIT 1",
            [sha],
            |r| {
                let trust: String = r.get(1)?;
                Ok((r.get(0)?, Trust::parse(&trust).unwrap_or_default(), r.get(2)?))
            },
        )
        .optional()?)
    })?)
}

impl MemoryStore {
    // [SOT:mem:dedupe] An equal normalised text is a duplicate; a duplicate raises trust and never lowers it.
    pub fn insert_unique(&self, new: NewMemory) -> Result<InsertOutcome> {
        self.backfill_norm_sha()?;
        let sha = norm_sha(&new.content);
        let Some((existing, trust, why)) = live_by_hash(self, &sha)? else {
            let m = self.insert(&new)?;
            self.remember_written(&m.id);
            return Ok(InsertOutcome::Created(m.id));
        };
        let upgraded = rank(new.trust) > rank(trust);
        let fill_why = why.is_none() && new.why.is_some();
        if upgraded || fill_why {
            let new_trust = upgraded.then_some(new.trust);
            let new_why = if fill_why { new.why } else { None };
            let id = existing.clone();
            self.db().write(move |tx| {
                tx.execute(
                    "UPDATE memories SET trust = COALESCE(?1, trust), why = COALESCE(?2, why), updated_at = ?3
                     WHERE id = ?4",
                    params![new_trust.map(Trust::as_str), new_why, now_ms(), id],
                )?;
                Ok(())
            })?;
        }
        if upgraded {
            self.remember_written(&existing);
        }
        Ok(InsertOutcome::Duplicate { existing, upgraded })
    }

    /// The id the last `Created` or upgraded duplicate wrote.
    pub fn last_written(&self) -> Option<String> {
        self.last_written.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    fn remember_written(&self, id: &str) {
        *self.last_written.lock().unwrap_or_else(|p| p.into_inner()) = Some(id.to_string());
    }
}