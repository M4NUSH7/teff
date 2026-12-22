//! Resolves a refusal of an overridable rule: token, prefilter, intent check, then Path B.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use rusqlite::params;
use teff_store::{Db, new_id, now_ms};

use super::intent::{IntentOracle, IntentRequest};
use super::log::UserInputLog;
use super::prefilter::{Prefilter, prefilter, verbs_for};
use super::token::{TOKEN_TTL_MS, Tokens};
use super::{GrantPath, Refused, Resolution};
use crate::protocol::Role;

const PENDING_KEPT: usize = 3;
const NO_USER: &str = "override unavailable (no user); next: run it again in an interactive session";

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    /// 1 is the newest.
    pub n: usize,
    pub action: String,
    pub rule: String,
    pub at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenInfo {
    pub action: String,
    pub rule: String,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverrideRow {
    pub id: String,
    pub rule: String,
    pub action: String,
    pub path: String,
    pub outcome: String,
    pub judge_answer: Option<String>,
    pub created_at: i64,
}

struct Held {
    refused: Refused,
    hash: String,
    at_ms: i64,
}

#[derive(Default)]
struct State {
    tokens: Tokens,
    /// Newest first.
    pending: Vec<Held>,
}

struct NewRow {
    id: String,
    session: Option<String>,
    rule: String,
    hash: String,
    action: String,
    path: &'static str,
    user_text: Option<String>,
    judge: &'static str,
    outcome: &'static str,
    created_at: i64,
    expires_at: Option<i64>,
    used_at: Option<i64>,
}

pub struct OverrideGate {
    log: Arc<UserInputLog>,
    db: Option<Arc<Db>>,
    oracle: RwLock<Option<Arc<dyn IntentOracle>>>,
    interactive: AtomicBool,
    clock: RwLock<Option<Clock>>,
    state: Mutex<State>,
}

impl OverrideGate {
    pub fn new(db: Option<Arc<Db>>, log: Arc<UserInputLog>) -> Self {
        Self {
            log,
            db,
            oracle: RwLock::new(None),
            interactive: AtomicBool::new(true),
            clock: RwLock::new(None),
            state: Mutex::new(State::default()),
        }
    }

    pub fn log(&self) -> &Arc<UserInputLog> {
        &self.log
    }

    pub fn set_intent(&self, o: Arc<dyn IntentOracle>) {
        *self.oracle.write().unwrap_or_else(|p| p.into_inner()) = Some(o);
    }

    pub fn set_interactive(&self, on: bool) {
        self.interactive.store(on, Ordering::SeqCst);
    }

    pub fn set_clock(&self, f: Arc<dyn Fn() -> i64 + Send + Sync>) {
        *self.clock.write().unwrap_or_else(|p| p.into_inner()) = Some(f);
    }

    fn now(&self) -> i64 {
        let clock = self.clock.read().unwrap_or_else(|p| p.into_inner()).clone();
        clock.map_or_else(now_ms, |f| f())
    }

    fn oracle(&self) -> Option<Arc<dyn IntentOracle>> {
        self.oracle.read().unwrap_or_else(|p| p.into_inner()).clone().filter(|o| o.ready())
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn insert(&self, row: NewRow) {
        let Some(db) = &self.db else { return };
        db.submit(move |tx| {
            tx.execute(
                "INSERT INTO overrides (id, session_id, rule, action_hash, action, path, user_text,
                judge_answer, outcome, created_at, expires_at, used_at)
                VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
                params![
                    row.id, row.session, row.rule, row.hash, row.action, row.path, row.user_text, row.judge,
                    row.outcome, row.created_at, row.expires_at, row.used_at
                ],
            )?;
            Ok(())
        });
    }

    fn mark(&self, id: Option<String>, outcome: &'static str, used_at: Option<i64>) {
        let (Some(db), Some(id)) = (&self.db, id) else { return };
        // Only a granted row moves on; a row already used or expired stays as it is.
        db.submit(move |tx| {
            tx.execute(
                "UPDATE overrides SET outcome=?2, used_at=COALESCE(?3, used_at) WHERE id=?1 AND outcome='granted'",
                params![id, outcome, used_at],
            )?;
            Ok(())
        });
    }

    fn session_id(&self, session: Option<&str>) -> Option<String> {
        session.map(str::to_string).or_else(|| self.log.last_session())
    }

    /// Resolves a refusal: an active token, the prefilter and intent check on the user's words, else a prompt.
    pub async fn resolve(&self, r: &Refused, role: Role, session: Option<&str>) -> Resolution {
        let (now, hash, rule) = (self.now(), r.hash(), r.rule.as_str());
        let session_id = self.session_id(session);
        let row = |path: &'static str, judge: &'static str, outcome: &'static str, text: Option<String>| NewRow {
            id: new_id(),
            session: session_id.clone(),
            rule: rule.clone(),
            hash: hash.clone(),
            action: r.action.clone(),
            path,
            user_text: text,
            judge,
            outcome,
            created_at: now,
            expires_at: None,
            used_at: None,
        };
        let swept = {
            let mut state = self.state();
            state.pending.retain(|h| h.hash != hash);
            state.pending.insert(0, Held { refused: r.clone(), hash: hash.clone(), at_ms: now });
            state.pending.truncate(PENDING_KEPT);
            if !self.interactive.load(Ordering::SeqCst) {
                None
            } else {
                let expired = state.tokens.sweep(now);
                Some((expired, state.tokens.consume(&hash, &rule, now)))
            }
        };
        let Some((expired, hit)) = swept else {
            self.insert(row("B", "skipped", "refused", None));
            return Resolution::Refuse { reason: NO_USER.into() };
        };
        for token in expired {
            self.mark(token.row_id, "expired", None);
        }
        if let Some(token) = hit {
            self.mark(token.row_id, "used", Some(now));
            return Resolution::Granted { path: GrantPath::Token };
        }
        let turn = self.log.current_turn(session);
        let text = turn.iter().map(|e| e.text.as_str()).collect::<Vec<_>>().join("\n\n");
        let ask = || Resolution::Ask { reason: format!("override needed: {}. Allow this exact action once?", r.rule.label()) };
        let oracle = self.oracle();
        let verbs = verbs_for(&r.rule, r.command.as_deref());
        let candidate = role == Role::Orchestrator && !turn.is_empty() && matches!(prefilter(&text, &verbs), Prefilter::Pass { .. });
        let (Some(oracle), true) = (oracle, candidate) else {
            self.insert(row("B", "skipped", "asked", (!text.is_empty()).then_some(text)));
            return ask();
        };
        let detail = if r.detail.is_empty() { r.rule.label() } else { format!("{} ({})", r.rule.label(), r.detail) };
        let answer = oracle.authorises(IntentRequest { user_text: &text, action: &r.action, rule: &detail }).await;
        match answer {
            Some(true) => {
                // Minted and consumed at once: Path A leaves no token behind.
                let mut state = self.state();
                state.tokens.mint(&hash, &rule, &r.action, now, None);
                state.tokens.consume(&hash, &rule, now);
                drop(state);
                let mut used = row("A", "yes", "used", Some(text));
                used.expires_at = Some(now + TOKEN_TTL_MS);
                used.used_at = Some(now);
                self.insert(used);
                Resolution::Granted { path: GrantPath::Intent }
            }
            other => {
                let judge = if other == Some(false) { "no" } else { "unknown" };
                self.insert(row("B", judge, "asked", Some(text)));
                ask()
            }
        }
    }

    /// `/override [n] <text>`: mints an active token for pending refusal `n` when the judge agrees.
    pub async fn grant_from_command(&self, n: usize, text: &str) -> Result<String, String> {
        if !self.interactive.load(Ordering::SeqCst) {
            return Err(NO_USER.into());
        }
        let held = {
            let state = self.state();
            n.checked_sub(1).and_then(|i| state.pending.get(i)).map(|h| (h.refused.clone(), h.hash.clone()))
        };
        let Some((r, hash)) = held else { return Err("nothing was refused recently; next: retry the refused action, then /override".into()) };
        let (now, rule) = (self.now(), r.rule.as_str());
        let session_id = self.session_id(None);
        let verbs = verbs_for(&r.rule, r.command.as_deref());
        let log = |judge: &'static str, outcome: &'static str, id: String, expires_at: Option<i64>| NewRow {
            id,
            session: session_id.clone(),
            rule: rule.clone(),
            hash: hash.clone(),
            action: r.action.clone(),
            path: "command",
            user_text: Some(text.to_string()),
            judge,
            outcome,
            created_at: now,
            expires_at,
            used_at: None,
        };
        let refuse = |judge: &'static str, cause: String| {
            self.insert(log(judge, "refused", new_id(), None));
            Err(cause)
        };
        match prefilter(text, &verbs) {
            Prefilter::Negated { .. } => return refuse("skipped", "the message says not to".into()),
            Prefilter::NoVerb => {
                let names = verbs.iter().map(|v| v.name()).collect::<Vec<_>>().join(" or ");
                let names = if names.is_empty() { "the action".into() } else { names };
                return refuse("skipped", format!("the message does not name {names}"));
            }
            Prefilter::Pass { .. } => {}
        }
        let Some(oracle) = self.oracle() else { return refuse("skipped", "no judge is available".into()) };
        let detail = if r.detail.is_empty() { r.rule.label() } else { format!("{} ({})", r.rule.label(), r.detail) };
        match oracle.authorises(IntentRequest { user_text: text, action: &r.action, rule: &detail }).await {
            Some(true) => {
                let id = new_id();
                self.state().tokens.mint(&hash, &rule, &r.action, now, Some(id.clone()));
                self.insert(log("yes", "granted", id, Some(now + TOKEN_TTL_MS)));
                Ok(format!("override ready for {}, expires in 10 minutes; ask the model to retry it", r.action))
            }
            Some(false) => refuse("no", "the judge did not read the message as permission; next: say plainly in a message what to allow, then /override".into()),
            None => refuse("unknown", "the judge was unsure; next: retry the action and approve it at the prompt".into()),
        }
    }

    /// The newest refusals, 1 first.
    pub fn pending(&self) -> Vec<Pending> {
        let state = self.state();
        state
            .pending
            .iter()
            .enumerate()
            .map(|(i, h)| Pending { n: i + 1, action: h.refused.action.clone(), rule: h.refused.rule.as_str(), at_ms: h.at_ms })
            .collect()
    }

    pub fn active(&self) -> Vec<TokenInfo> {
        let now = self.now();
        let state = self.state();
        state
            .tokens
            .active(now)
            .map(|t| TokenInfo { action: t.action.clone(), rule: t.rule.clone(), expires_at_ms: t.expires_at })
            .collect()
    }

    /// The newest rows; an expired `granted` row reads as `expired`.
    pub fn recent(&self, limit: usize) -> Vec<OverrideRow> {
        let Some(db) = &self.db else { return vec![] };
        let _ = db.flush();
        let now = self.now();
        db.read(|c| {
            let mut s = c.prepare(
                "SELECT id, rule, action, path, outcome, judge_answer, created_at, expires_at
                FROM overrides ORDER BY created_at DESC, id DESC LIMIT ?1",
            )?;
            let rows = s.query_map([limit as i64], |r| {
                let outcome: String = r.get(4)?;
                let expires: Option<i64> = r.get(7)?;
                let expired = outcome == "granted" && expires.is_some_and(|e| e <= now);
                Ok(OverrideRow {
                    id: r.get(0)?,
                    rule: r.get(1)?,
                    action: r.get(2)?,
                    path: r.get(3)?,
                    outcome: if expired { "expired".into() } else { outcome },
                    judge_answer: r.get(5)?,
                    created_at: r.get(6)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap_or_default()
    }
}
