//! The decision log: every prompt that is not a command, stored verbatim, and the one
//! understanding line the plan step may attach to the turn's decision.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use teff_store::{Db, StoreError, new_id, now_ms};

use super::{MAX_CONTENT, MemoryError, Result};
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::SessionId;

pub struct DecisionLog {
    db: Arc<Db>,
    current: Mutex<HashMap<String, String>>,
}

impl DecisionLog {
    pub fn new(db: Arc<Db>) -> Self {
        DecisionLog {
            db,
            current: Mutex::new(HashMap::new()),
        }
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.current.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// This turn's decision id for `session`.
    pub fn current(&self, session: &SessionId) -> Option<String> {
        self.slots().get(&session.0).cloned()
    }

    /// Writes the one-line understanding of the turn's decision: at most 200 characters.
    pub fn set_understanding(&self, session: &SessionId, text: &str) -> Result<()> {
        let n = text.chars().count();
        if n > MAX_CONTENT {
            return Err(MemoryError::Store(StoreError::Invalid(format!(
                "an understanding is at most {MAX_CONTENT} characters; this one has {n}"
            ))));
        }
        let id = self
            .current(session)
            .ok_or_else(|| MemoryError::NotFound(format!("a decision for session {}", session.0)))?;
        let text = text.to_string();
        Ok(self.db.write(move |tx| {
            let changed = tx.execute(
                "UPDATE decisions SET understanding = ?1, updated_at = ?2 WHERE id = ?3",
                (text, now_ms(), &id),
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound(id));
            }
            Ok(())
        })?)
    }

    fn record(&self, session: &SessionId, turn: u32, prompt: &str) {
        if prompt.trim_start().starts_with('/') {
            self.slots().remove(&session.0);
            return;
        }
        let id = new_id();
        self.slots().insert(session.0.clone(), id.clone());
        let (session, input, now) = (session.0.clone(), prompt.to_string(), now_ms());
        self.db.submit(move |tx| {
            tx.execute(
                "INSERT INTO decisions (id, session_id, turn, input, understanding, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?5)",
                (id, session, turn, input, now),
            )?;
            Ok(())
        });
    }
}

// The plan tool caps the understanding at 200 characters, so an error here means no decision row.
impl crate::workflow::Understanding for DecisionLog {
    fn set(&self, session: &SessionId, text: &str) {
        let _ = self.set_understanding(session, text);
    }
}

impl Hook for DecisionLog {
    fn name(&self) -> &str {
        "decision-log"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        matches!(kind, HookKind::UserPrompt | HookKind::SessionEnd)
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            match ev {
                HookEvent::UserPrompt {
                    session,
                    turn,
                    prompt,
                } => self.record(session, *turn, prompt),
                HookEvent::SessionEnd { session } => {
                    self.slots().remove(&session.0);
                }
                _ => {}
            }
            HookReply::default()
        })
    }
}
