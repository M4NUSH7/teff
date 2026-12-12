//! Inserts a memory unless a live row already holds the same normalised text (47-16).

use rusqlite::{OptionalExtension, params};
use teff_store::now_ms;

use super::Result;
use super::hash::norm_sha;
use super::store::{MemoryStore, NewMemory, Trust, insert_in};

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

impl MemoryStore {
    // [SOT:mem:dedupe] An equal normalised text is a duplicate; a duplicate raises trust and never lowers it.
    pub fn insert_unique(&self, new: NewMemory) -> Result<InsertOutcome> {
        self.backfill_norm_sha()?;
        let sha = norm_sha(&new.content);
        let prepared = self.prepared(&new)?;
        let found = self.db().write(move |tx| {
            let hit = tx
                .query_row(
                    "SELECT id, trust, why, type FROM memories WHERE norm_sha = ?1 AND deleted_at IS NULL
                     ORDER BY created_at, id LIMIT 1",
                    [&sha],
                    |r| {
                        let trust: String = r.get(1)?;
                        let trust = Trust::parse(&trust).unwrap_or_default();
                        Ok((r.get::<_, String>(0)?, trust, r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?))
                    },
                )
                .optional()?;
            match hit {
                Some(hit) => Ok(Ok(hit)),
                None => Ok(Err(insert_in(tx, &prepared)?)),
            }
        })?;
        let (existing, trust, why, kind) = match found {
            Ok(hit) => hit,
            Err(m) => {
                self.remember_written(&m.id, m.kind.as_str());
                return Ok(InsertOutcome::Created(m.id));
            }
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
            self.remember_written(&existing, &kind);
        }
        Ok(InsertOutcome::Duplicate { existing, upgraded })
    }

    /// The id the last `Created` or upgraded duplicate wrote.
    pub fn last_written(&self) -> Option<String> {
        self.last_written.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Drains the `(id, kind)` of every entry written since the last call, oldest first.
    pub fn take_written(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.written.lock().unwrap_or_else(|p| p.into_inner()))
    }

    fn remember_written(&self, id: &str, kind: &str) {
        *self.last_written.lock().unwrap_or_else(|p| p.into_inner()) = Some(id.to_string());
        self.written.lock().unwrap_or_else(|p| p.into_inner()).push((id.to_string(), kind.to_string()));
    }
}