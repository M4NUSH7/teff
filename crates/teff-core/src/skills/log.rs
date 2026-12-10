//! The invocation log: one `skill_invocations` row per load with the SKILL.md hash, and the
//! built-in `TurnEnd` hook that sets each row's outcome.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use teff_store::{Db, new_id, now_ms};

use super::Skill;
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::SessionId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// The harness loaded the body after the judge picked the skill.
    Auto,
    /// The model called the `skill` tool.
    Model,
    /// The user ran `/<name>`.
    User,
}

impl How {
    pub fn as_str(self) -> &'static str {
        match self {
            How::Auto => "auto",
            How::Model => "model",
            How::User => "user",
        }
    }
}

pub struct InvocationLog {
    db: Option<Arc<Db>>,
}

impl InvocationLog {
    /// Without a store nothing is logged.
    pub fn new(db: Option<Arc<Db>>) -> Self {
        InvocationLog { db }
    }

    /// Queues the row; never waits.
    pub fn record(&self, session: &SessionId, turn: u32, skill: &Skill, how: How) {
        let Some(db) = &self.db else { return };
        let (session, name, hash) = (session.0.clone(), skill.name.clone(), skill.hash.clone());
        db.submit(move |tx| {
            tx.execute(
                "INSERT INTO skill_invocations (id, session_id, turn, skill, hash, how, outcome, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7)",
                (new_id(), session, turn, name, hash, how.as_str(), now_ms()),
            )?;
            Ok(())
        });
    }

    /// Settles the turn's open rows as `error`: the turn ended in failure.
    pub fn fail(&self, session: &SessionId, turn: u32) {
        let Some(db) = &self.db else { return };
        let session = session.0.clone();
        db.submit(move |tx| {
            tx.execute(
                "UPDATE skill_invocations SET outcome = 'error' WHERE session_id = ?1 AND turn = ?2 AND outcome IS NULL",
                (session, turn),
            )?;
            Ok(())
        });
    }

    /// `error` when the turn has a fact with an error, else `ok`, for the turn's open rows.
    fn settle(&self, session: &SessionId, turn: u32) {
        let Some(db) = &self.db else { return };
        let session = session.0.clone();
        db.submit(move |tx| {
            tx.execute(
                "UPDATE skill_invocations SET outcome = CASE WHEN EXISTS (
                   SELECT 1 FROM turn_facts f WHERE f.session_id = ?1 AND f.turn = ?2
                     AND f.error IS NOT NULL AND f.error != '') THEN 'error' ELSE 'ok' END
                 WHERE session_id = ?1 AND turn = ?2 AND outcome IS NULL",
                (session, turn),
            )?;
            Ok(())
        });
    }
}

impl Hook for InvocationLog {
    fn name(&self) -> &str {
        "skill-outcome"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        kind == HookKind::TurnEnd
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            if let HookEvent::TurnEnd { session, turn } = ev {
                self.settle(session, *turn);
            }
            HookReply::default()
        })
    }
}

/// What `/skills` shows per skill.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub count: i64,
    /// The outcome of the latest invocation; `None` while it is open.
    pub last: Option<String>,
}

/// Invocation count and latest outcome per skill name, after every queued write has landed.
pub fn usage(db: &Db) -> Result<BTreeMap<String, Usage>, teff_store::StoreError> {
    db.flush()?;
    db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT skill, COUNT(*), (SELECT s2.outcome FROM skill_invocations s2 WHERE s2.skill = s1.skill
               ORDER BY s2.created_at DESC, s2.rowid DESC LIMIT 1)
             FROM skill_invocations s1 GROUP BY skill",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, Usage { count: r.get(1)?, last: r.get(2)? })))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
}
