use super::LifecycleError;
use crate::config::Settings;
use crate::engine::{CallGuard, TurnIo};
use crate::protocol::{ApprovalDecision, Event, SessionId};
use futures_util::future::BoxFuture;
use rusqlite::OptionalExtension;
use std::sync::Arc;
use teff_store::{Db, new_id, now_ms};

pub enum SpendScope<'a> {
    Session(&'a SessionId),
    Since { since_ms: i64 },
    All,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spend {
    pub usd: f64,
    pub unpriced_calls: i64,
}

// [SOT:budget:family] Sum priced calls and count unpriced calls (ok, with usage, no cost) across parent and handoff links.
pub fn family_spend(db: &Db, session: &SessionId) -> Result<Spend, LifecycleError> {
    db.flush()?;
    Ok(db.read(|c| {
        Ok(c.query_row(
            "WITH RECURSIVE family(id,parent_id,handoff_from) AS (
               SELECT id,parent_id,handoff_from FROM sessions WHERE id=?1
               UNION SELECT s.id,s.parent_id,s.handoff_from FROM sessions s JOIN family f
                 ON s.parent_id=f.id OR s.handoff_from=f.id OR s.id=f.parent_id OR s.id=f.handoff_from)
             SELECT COALESCE(SUM(cost_usd),0),
               COALESCE(SUM(outcome='ok' AND cost_usd IS NULL AND input+output+cache_read+cache_write+reasoning>0),0)
             FROM usage_log WHERE session_id IN (SELECT id FROM family)",
            [&session.0],
            |r| {
                Ok(Spend {
                    usd: r.get(0)?,
                    unpriced_calls: r.get(1)?,
                })
            },
        )?)
    })?)
}

/// Priced spend of a session and its descendants (subagents and handoff successors), not its parent or siblings.
pub fn descendants_usd(db: &Db, session: &SessionId) -> Result<f64, LifecycleError> {
    db.flush()?;
    Ok(db.read(|c| {
        Ok(c.query_row(
            "WITH RECURSIVE family(id) AS (
               SELECT id FROM sessions WHERE id=?1
               UNION SELECT s.id FROM sessions s JOIN family f ON s.parent_id=f.id OR s.handoff_from=f.id)
             SELECT COALESCE(SUM(cost_usd),0) FROM usage_log WHERE session_id IN (SELECT id FROM family)",
            [&session.0],
            |r| r.get(0),
        )?)
    })?)
}

// [SOT:budget:root] Limit, extensions and pause state live on the top of the parent/handoff chain.
pub fn family_root(db: &Db, session: &SessionId) -> Result<SessionId, LifecycleError> {
    db.flush()?;
    Ok(db.read(|c| {
        let mut seen = std::collections::HashSet::new();
        let mut at = session.0.clone();
        while seen.insert(at.clone()) {
            let up: Option<(Option<String>, Option<String>)> = c
                .query_row("SELECT parent_id,handoff_from FROM sessions WHERE id=?1", [&at], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            match up {
                Some((parent, from)) => match parent.or(from) {
                    Some(next) => at = next,
                    None => break,
                },
                None => break,
            }
        }
        Ok(SessionId(at))
    })?)
}

pub fn spent_usd(db: &Db, spend: SpendScope<'_>) -> Result<f64, LifecycleError> {
    if let SpendScope::Session(session) = spend {
        return Ok(family_spend(db, session)?.usd);
    }
    db.flush()?;
    Ok(db.read(|c| {
        Ok(match spend {
            SpendScope::Session(_) => unreachable!("session spend handled above"),
            SpendScope::Since { since_ms } => c.query_row("SELECT COALESCE(SUM(cost_usd),0) FROM usage_log WHERE created_at>=?1", [since_ms], |r| r.get(0))?,
            SpendScope::All => c.query_row("SELECT COALESCE(SUM(cost_usd),0) FROM usage_log", [], |r| r.get(0))?,
        })
    })?)
}

#[derive(Debug)]
pub struct BudgetState {
    pub limit_usd: Option<f64>,
    pub spent_usd: f64,
    pub unpriced_calls: i64,
    pub paused: bool,
}

pub fn state(
    db: &Db,
    session: &SessionId,
    settings: &Settings,
) -> Result<BudgetState, LifecycleError> {
    snapshot(db, session, settings.workflow.budget.session_usd)
}

fn snapshot(db: &Db, session: &SessionId, initial: f64) -> Result<BudgetState, LifecycleError> {
    let spent = family_spend(db, session)?;
    let root = family_root(db, session)?;
    let (limit, paused) = db.read(|c| {
        let limit: Option<f64> = c.query_row("SELECT amount_usd FROM budget_ledger WHERE session_id=?1 AND kind IN ('limit','extend') ORDER BY created_at DESC,rowid DESC LIMIT 1", [&root.0], |r| r.get(0)).optional()?;
        let latest: Option<String> = c.query_row("SELECT kind FROM budget_ledger WHERE session_id=?1 ORDER BY created_at DESC,rowid DESC LIMIT 1", [&root.0], |r| r.get(0)).optional()?;
        Ok((limit, latest.as_deref() == Some("pause")))
    })?;
    Ok(BudgetState {
        limit_usd: (initial > 0.0).then_some(limit.unwrap_or(initial)),
        spent_usd: spent.usd,
        unpriced_calls: spent.unpriced_calls,
        paused,
    })
}

/// The top-level sessions that spent since `since_ms`, ordered by session id, with `state`'s fields.
pub fn roots_since(
    db: &Db,
    since_ms: i64,
    settings: &Settings,
) -> Result<Vec<(SessionId, BudgetState)>, LifecycleError> {
    db.flush()?;
    let initial = settings.workflow.budget.session_usd;
    let rows = db.read(|c| {
        let roots: Vec<String> = {
            let mut stmt = c.prepare(
                "WITH RECURSIVE up(root, parent, handoff) AS (
                   SELECT s.id, s.parent_id, s.handoff_from FROM sessions s
                     WHERE s.id IN (SELECT DISTINCT session_id FROM usage_log WHERE created_at >= ?1)
                   UNION SELECT p.id, p.parent_id, p.handoff_from FROM up JOIN sessions p
                     ON p.id=up.parent OR p.id=up.handoff)
                 SELECT DISTINCT root FROM up WHERE parent IS NULL AND handoff IS NULL ORDER BY root",
            )?;
            stmt.query_map([since_ms], |r| r.get(0))?.collect::<rusqlite::Result<Vec<String>>>()?
        };
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        let mut spend: std::collections::HashMap<String, (f64, i64)> = std::collections::HashMap::new();
        {
            let mut stmt = c.prepare(
                "WITH RECURSIVE
                   up(root, parent, handoff) AS (
                     SELECT s.id, s.parent_id, s.handoff_from FROM sessions s
                       WHERE s.id IN (SELECT DISTINCT session_id FROM usage_log WHERE created_at >= ?1)
                     UNION SELECT p.id, p.parent_id, p.handoff_from FROM up JOIN sessions p
                       ON p.id=up.parent OR p.id=up.handoff),
                   roots(id) AS (SELECT DISTINCT root FROM up WHERE parent IS NULL AND handoff IS NULL),
                   family(root, id, parent_id, handoff_from) AS (
                     SELECT r.id, s.id, s.parent_id, s.handoff_from FROM roots r JOIN sessions s ON s.id=r.id
                     UNION SELECT f.root, s.id, s.parent_id, s.handoff_from FROM sessions s JOIN family f
                       ON s.parent_id=f.id OR s.handoff_from=f.id OR s.id=f.parent_id OR s.id=f.handoff_from)
                 SELECT f.root, COALESCE(SUM(u.cost_usd),0),
                   COALESCE(SUM(u.outcome='ok' AND u.cost_usd IS NULL AND u.input+u.output+u.cache_read+u.cache_write+u.reasoning>0),0)
                 FROM family f LEFT JOIN usage_log u ON u.session_id=f.id
                 GROUP BY f.root",
            )?;
            for row in stmt.query_map([since_ms], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?, r.get::<_, i64>(2)?)))? {
                let (root, usd, unpriced) = row?;
                spend.insert(root, (usd, unpriced));
            }
        }
        let mut limits: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
        let mut latest: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        {
            let mut stmt = c.prepare(
                "WITH RECURSIVE
                   up(root, parent, handoff) AS (
                     SELECT s.id, s.parent_id, s.handoff_from FROM sessions s
                       WHERE s.id IN (SELECT DISTINCT session_id FROM usage_log WHERE created_at >= ?1)
                     UNION SELECT p.id, p.parent_id, p.handoff_from FROM up JOIN sessions p
                       ON p.id=up.parent OR p.id=up.handoff),
                   roots(id) AS (SELECT DISTINCT root FROM up WHERE parent IS NULL AND handoff IS NULL)
                 SELECT session_id, kind, amount_usd FROM budget_ledger
                 WHERE session_id IN (SELECT id FROM roots)
                 ORDER BY session_id, created_at, rowid",
            )?;
            for row in stmt.query_map([since_ms], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, f64>(2)?)))? {
                let (session, kind, amount) = row?;
                if kind == "limit" || kind == "extend" {
                    limits.insert(session.clone(), amount);
                }
                latest.insert(session, kind);
            }
        }
        Ok(roots
            .into_iter()
            .map(|root| {
                let (spent_usd, unpriced_calls) = spend.get(&root).copied().unwrap_or((0.0, 0));
                let limit = limits.get(&root).copied();
                let paused = latest.get(&root).map(String::as_str) == Some("pause");
                (
                    SessionId(root),
                    BudgetState {
                        limit_usd: (initial > 0.0).then_some(limit.unwrap_or(initial)),
                        spent_usd,
                        unpriced_calls,
                        paused,
                    },
                )
            })
            .collect())
    })?;
    Ok(rows)
}

fn record(db: &Db, session: &SessionId, kind: &str, limit: f64, spent: f64) -> Result<(), LifecycleError> {
    let (session, kind, id) = (session.0.clone(), kind.to_string(), new_id());
    db.write(move |tx| {
        tx.execute("INSERT INTO budget_ledger (id,session_id,kind,amount_usd,spent_usd,created_at) VALUES (?1,?2,?3,?4,?5,?6)", (id, session, kind, limit, spent, now_ms()))?;
        Ok(())
    })?;
    Ok(())
}

pub struct BudgetGuard {
    db: Arc<Db>,
    initial: f64,
}

impl BudgetGuard {
    pub fn new(db: Arc<Db>, session_usd: f64) -> Self {
        Self {
            db,
            initial: session_usd,
        }
    }

    /// The run's spend, limit and pause state as `snapshot` reads them, for the status line.
    pub fn state(&self, session: &SessionId) -> Result<BudgetState, LifecycleError> {
        snapshot(&self.db, session, self.initial)
    }

    async fn check(&self, session: &SessionId, io: &TurnIo, kernel: bool) -> Result<(), LifecycleError> {
        if self.initial <= 0.0 {
            return Ok(());
        }
        let budget = snapshot(&self.db, session, self.initial)?;
        let session = &family_root(&self.db, session)?;
        let mut limit = budget.limit_usd.expect("positive budget");
        let recorded: bool = self.db.read(|c| Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM budget_ledger WHERE session_id=?1 AND kind IN ('limit','extend'))", [&session.0], |r| r.get(0))?))?;
        if !recorded {
            record(&self.db, session, "limit", limit, budget.spent_usd)?;
        }
        if budget.spent_usd < limit {
            return Ok(());
        }
        if !budget.paused {
            record(&self.db, session, "pause", limit, budget.spent_usd)?;
        }
        // In kernel mode only the call that makes the pause says so.
        if !kernel || !budget.paused {
            io.emit(Event::Paused {
                reason: format!(
                    "budget ${limit:.2} reached (${:.2} spent)",
                    budget.spent_usd
                ),
                until: None,
            })
            .await;
        }
        // [SOT:kernel:pause] The kernel never asks: the pause row ends the run at the next tool boundary.
        if kernel {
            return Ok(());
        }
        let decision = io
            .approve(
                format!("continue for another ${:.2}", self.initial),
                "budget reached".into(),
            )
            .await;
        if decision == ApprovalDecision::Deny || io.cancelled() {
            return Err(LifecycleError::Invalid("budget reached; next: ask the user to continue with /budget or end the session".into()));
        }
        limit += self.initial;
        record(&self.db, session, "extend", limit, budget.spent_usd)?;
        record(&self.db, session, "resume", limit, budget.spent_usd)?;
        io.emit(Event::Resumed).await;
        Ok(())
    }
}

impl CallGuard for BudgetGuard {
    fn before_model_call<'a>(
        &'a self,
        session: &'a SessionId,
        model: &'a crate::models::Picked,
        settings: &'a Settings,
        io: &'a TurnIo,
    ) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if settings.workflow.budget.unpriced == "block" && model.entry.price.is_none() {
                self.db.flush().map_err(|e| e.to_string())?;
                let provider = &model.key.provider;
                let requested = &model.key.model;
                let reported: bool = self
                    .db
                    .read(|c| {
                        Ok(c.query_row(
                            "SELECT EXISTS(SELECT 1 FROM usage_log WHERE provider=?1
                         AND model_requested=?2 AND cost_usd IS NOT NULL)",
                            (provider, requested),
                            |r| r.get(0),
                        )?)
                    })
                    .map_err(|e| e.to_string())?;
                if !reported {
                    return Err(format!("unpriced model {} blocked by budget.unpriced", model.key));
                }
            }
            self.check(session, io, settings.workflow.kernel.enabled).await.map_err(|e| e.to_string())
        })
    }

    fn before_call<'a>(
        &'a self,
        session: &'a SessionId,
        io: &'a TurnIo,
    ) -> BoxFuture<'a, Result<(), String>> {
        // No settings here, so this path keeps the asking stop.
        Box::pin(async move { self.check(session, io, false).await.map_err(|e| e.to_string()) })
    }
}

/// Writes an `extend` row (limit plus `amount_usd`) and a `resume` row, so the ledger is not paused.
pub fn extend_and_resume(db: &Db, session: &SessionId, amount_usd: f64) -> Result<(), LifecycleError> {
    extend_from(db, session, amount_usd, None)
}

fn extend_from(db: &Db, session: &SessionId, amount_usd: f64, initial: Option<f64>) -> Result<(), LifecycleError> {
    let spent = family_spend(db, session)?.usd;
    let root = family_root(db, session)?;
    let current: Option<f64> = db.read(|c| Ok(c.query_row("SELECT amount_usd FROM budget_ledger WHERE session_id=?1 AND kind IN ('limit','extend') ORDER BY created_at DESC,rowid DESC LIMIT 1", [&root.0], |r| r.get(0)).optional()?))?;
    let limit = current.or(initial).ok_or_else(|| LifecycleError::Invalid("no budget limit to extend".into()))? + amount_usd;
    record(db, &root, "extend", limit, spent)?;
    record(db, &root, "resume", limit, spent)
}

/// `extend_and_resume`, falling back to `initial_usd` when no limit row exists.
pub fn extend_and_resume_with(db: &Db, session: &SessionId, amount_usd: f64, initial_usd: f64) -> Result<(), LifecycleError> {
    extend_from(db, session, amount_usd, Some(initial_usd))
}
