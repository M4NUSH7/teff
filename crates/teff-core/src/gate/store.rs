use crate::protocol::{Event, TextKind};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashSet};
use std::sync::{Arc, Mutex};
use teff_gate::ask::{AnswerSink, Use};
use teff_gate::judge::{AnswerMeta, JudgeReply, Tier};
use teff_gate::{Attempt, GateResult};
use teff_gate::protocol::{Answer, Card, Decoded, Question};
use teff_store::{Db, new_id, now_ms};
use tokio::sync::mpsc::Sender;

use super::Outcome;
use crate::judge_router::RequestLog;
use crate::judge_transport::{Source, source_of};

thread_local! {
    // Gate scoring is synchronous on one blocking thread. Other oracle calls cannot join it.
    static CAPTURE: RefCell<Option<Vec<AnswerRow>>> = const { RefCell::new(None) };
}
pub(crate) struct AnswerRow {
    use_no: i32,
    card: String,
    question: String,
    kind: String,
    options: String,
    probabilities: String,
    decoded: String,
    checkpoint: String,
    cached: bool,
    judge: &'static str,
    judge_model: Option<String>,
    context_sha: Option<String>,
    latency_ms: Option<i64>,
    first_probabilities: Option<String>,
    cascade: Option<&'static str>,
    reviewer_model: Option<String>,
    source: Option<&'static str>,
    question_sha: String,
}

pub struct DecisionSink {
    db: Arc<Db>,
    state: Mutex<WarningState>,
    events: Mutex<Option<Sender<Event>>>,
}
#[derive(Default)]
struct WarningState {
    session: Option<String>,
    initial: Option<String>,
    seen: HashSet<String>,
    pending: BTreeMap<String, String>,
    notices: Vec<String>,
}
impl DecisionSink {
    pub fn new(db: Arc<Db>) -> Self {
        Self {
            db,
            state: Mutex::new(WarningState::default()),
            events: Mutex::new(None),
        }
    }
    pub fn session(&self, session: &str) {
        let (initial, early) = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            if state.session.as_deref() == Some(session) {
                return;
            }
            let early = if state.session.is_none() {
                std::mem::take(&mut state.pending)
            } else {
                BTreeMap::new()
            };
            state.session = Some(session.into());
            state.seen.clear();
            state.pending.clear();
            (state.initial.clone(), early)
        };
        if let Some(message) = initial {
            self.warn("judge setup", message);
        }
        for (cause, message) in early {
            self.warn(&cause, message);
        }
    }
    pub(crate) fn initial_warning(&self, message: String) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).initial = Some(message);
    }
    fn warn(&self, cause: &str, message: String) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if !state.seen.insert(cause.into()) {
            return;
        }
        state.pending.insert(cause.into(), message.clone());
        if let Some(session) = &state.session {
            let row = teff_store::rows::ErrorRow {
                id: new_id(),
                session_id: Some(session.clone()),
                kind: "internal".into(),
                code: Some("gate_warning".into()),
                message,
                context: Some(json!({"cause":cause}).to_string()),
                created_at: now_ms(),
            };
            self.db
                .submit(move |tx| teff_store::rows::insert_error(tx, &row));
        }
    }
    pub fn set_events(&self, events: Sender<Event>) {
        *self.events.lock().unwrap_or_else(|p| p.into_inner()) = Some(events);
    }
    pub async fn show_warnings(&self) {
        let events = self
            .events
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let Some(events) = events else { return };
        let (warnings, notices) = {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            (std::mem::take(&mut state.pending), std::mem::take(&mut state.notices))
        };
        for text in notices {
            let _ = events
                .send(Event::Text { kind: TextKind::Finding, text: format!("{text}\n"), done: true })
                .await;
        }
        for message in warnings.into_values() {
            let _ = events
                .send(Event::Text {
                    kind: TextKind::Finding,
                    text: format!("warning  {message}\n"),
                    done: true,
                })
                .await;
        }
    }
}
/// Writes one `judge_requests` row per wire request on the sink's database.
struct DbRequestLog(Arc<Db>);
impl RequestLog for DbRequestLog {
    fn record(&self, source: Source, status: RequestStatus, questions: u32) {
        record_request(&self.0, source, status, questions);
    }
}
impl DecisionSink {
    // [SOT:judge:notice-sink] A router notice is one transcript line; it waits when the event channel is not set.
    pub fn notice(&self, text: &str) {
        let events = self.events.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let sent = events.is_some_and(|events| {
            events
                .try_send(Event::Text { kind: TextKind::Finding, text: format!("{text}\n"), done: true })
                .is_ok()
        });
        if !sent {
            self.state.lock().unwrap_or_else(|p| p.into_inner()).notices.push(text.into());
        }
    }
    pub fn request_log(&self) -> Arc<dyn RequestLog> {
        Arc::new(DbRequestLog(self.db.clone()))
    }
    pub(crate) fn db(&self) -> Arc<Db> {
        self.db.clone()
    }
}
impl AnswerSink for DecisionSink {
    fn warning(&self, cause: &str) {
        self.warn(cause, format!("gate: {cause}; using unknown answers"));
    }
    fn record(&self, use_: Use, card: &Card, q: &Question, a: &Answer) {
        let tier = if a.checkpoint == "none" { Tier::Fallback } else { Tier::Scripted };
        self.record_judged(use_, card, q, a, &AnswerMeta::new(tier));
    }
    // [SOT:judge:record] Tier, model, context hash and latency are stored with each answer.
    fn record_judged(&self, use_: Use, card: &Card, q: &Question, a: &Answer, meta: &AnswerMeta) {
        let row = AnswerRow {
            use_no: use_ as i32,
            card: card.text.clone(),
            question: q.text.clone(),
            kind: q.kind.type_name().into(),
            options: json!(q.options).to_string(),
            probabilities: serde_json::to_string(&a.probabilities).unwrap_or_else(|_| "[]".into()),
            checkpoint: a.checkpoint.clone(),
            cached: a.cached,
            decoded: match a.decoded {
                Decoded::Choice(i) => json!({"choice": i}),
                Decoded::Score(i) => json!({"score": i}),
                Decoded::Noul(b) => json!({"noul": b}),
                Decoded::Unknown => json!("unknown"),
            }
            .to_string(),
            judge: meta.tier.as_str(),
            judge_model: meta.model.clone(),
            context_sha: meta.context_sha.clone(),
            latency_ms: meta.latency_ms.map(|ms| ms as i64),
            first_probabilities: meta
                .cascade
                .as_ref()
                .and_then(|c| serde_json::to_string(&c.first_probabilities).ok()),
            // [SOT:judge:calibrate] 'reviewer' when the reviewer resolved it, 'unresolved' when it was sent and not.
            cascade: meta.cascade.as_ref().and_then(|c| match (c.resolved, &c.reviewer_model) {
                (true, _) => Some("reviewer"),
                (false, Some(_)) => Some("unresolved"),
                (false, None) => None,
            }),
            reviewer_model: meta
                .cascade
                .as_ref()
                .and_then(|c| c.reviewer_model.clone())
                .filter(|m| !m.is_empty()),
            source: meta
                .provider
                .as_deref()
                .filter(|_| meta.tier == Tier::Remote)
                .map(|provider| source_of(provider).as_str()),
            question_sha: question_sha(q),
        };
        let row = CAPTURE.with(|slot| {
            let mut slot = slot.borrow_mut();
            if let Some(rows) = slot.as_mut() {
                rows.push(row);
                None
            } else {
                Some(row)
            }
        });
        if let Some(row) = row {
            let session = self
                .state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .session
                .clone();
            self.db
                .submit(move |tx| insert_answer(tx, session.as_deref(), None, &row));
        }
    }
    fn session_id(&self) -> Option<String> {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).session.clone()
    }
    fn usage(&self, _use_: Use, reply: &JudgeReply) {
        let Some(used) = &reply.usage else { return };
        let Some(session) = self.state.lock().unwrap_or_else(|p| p.into_inner()).session.clone() else {
            return;
        };
        let row = teff_store::rows::Usage {
            id: new_id(),
            session_id: session,
            provider: reply.provider.clone(),
            model_requested: reply.model.clone(),
            input: used.input_tokens as i64,
            output: used.output_tokens as i64,
            cost_usd: used.cost_usd,
            latency_ms: Some(reply.latency_ms as i64),
            created_at: now_ms(),
            agent_type: Some("judge".into()),
            ..Default::default()
        };
        self.db.submit(move |tx| teff_store::rows::insert_usage(tx, &row));
    }
}
pub(crate) fn capture<T>(f: impl FnOnce() -> T) -> (T, Vec<AnswerRow>) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            CAPTURE.with(|s| *s.borrow_mut() = None);
        }
    }
    CAPTURE.with(|s| *s.borrow_mut() = Some(vec![]));
    let _reset = Reset;
    let result = f();
    let answers = CAPTURE.with(|s| s.borrow_mut().take().unwrap_or_default());
    (result, answers)
}
fn insert_answer(
    c: &Connection,
    session: Option<&str>,
    gate: Option<&str>,
    row: &AnswerRow,
) -> teff_store::Result<()> {
    // [SOT:store:judge-names] Answers are written to `judge_answers`.
    // [SOT:judge:answer-source] Each answer row stores its source and question hash.
    c.execute(
        "INSERT INTO judge_answers (id, session_id, use_no, card_sha, card, question, kind, options,
        probabilities, decoded, checkpoint, cached, gate_decision_id, created_at, judge, judge_model,
        context_sha, latency_ms, first_probabilities, cascade, reviewer_model, source, question_sha)
        VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23)",
        params![
            new_id(),
            session,
            row.use_no,
            card_sha(&row.card),
            row.card,
            row.question,
            row.kind,
            row.options,
            row.probabilities,
            row.decoded,
            row.checkpoint,
            row.cached,
            gate,
            now_ms(),
            row.judge,
            row.judge_model,
            row.context_sha,
            row.latency_ms,
            row.first_probabilities,
            row.cascade,
            row.reviewer_model,
            row.source,
            row.question_sha
        ],
    )?;
    Ok(())
}

// [SOT:judge:question-sha] Hex SHA-256 of kind, text and options joined by the unit separator.
pub fn question_sha(q: &Question) -> String {
    let options = q.options.join("\u{1f}");
    card_sha(&format!("{}\u{1f}{}\u{1f}{options}", q.kind.type_name(), q.text))
}

/// Hex SHA-256 of the card text.
pub fn card_sha(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestStatus {
    Ok,
    RateLimited,
    Error,
}

// [SOT:judge:request-log] One `judge_requests` row per wire request.
pub fn record_request(db: &Db, source: Source, status: RequestStatus, questions: u32) {
    let status = match status {
        RequestStatus::Ok => "ok",
        RequestStatus::RateLimited => "rate_limited",
        RequestStatus::Error => "error",
    };
    let (id, at) = (new_id(), now_ms());
    db.submit(move |tx| {
        tx.execute(
            "INSERT INTO judge_requests (id, source, status, questions, created_at) VALUES (?1,?2,?3,?4,?5)",
            params![id, source.as_str(), status, questions, at],
        )?;
        Ok(())
    });
}

/// `(rate_limited, total)` of the rows of `source` with `created_at >= since_ms`.
pub fn rate_limited_share(db: &Db, source: Source, since_ms: i64) -> Result<(u64, u64), String> {
    db.flush().map_err(|e| e.to_string())?;
    db.read(|c| {
        Ok(c.query_row(
            "SELECT COALESCE(SUM(status = 'rate_limited'), 0), COUNT(*) FROM judge_requests
            WHERE source = ?1 AND created_at >= ?2",
            params![source.as_str(), since_ms],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)),
        )?)
    })
    .map_err(|e| e.to_string())
}

pub(crate) struct Decision<'a> {
    pub session: &'a str,
    pub turn: u32,
    pub task: Option<&'a str>,
    pub at: Attempt,
    pub result: &'a GateResult,
    pub evidence: Value,
    pub latency: u64,
}
pub(crate) fn record(db: &Db, decision: Decision<'_>, answers: Vec<AnswerRow>) {
    let id = new_id();
    let (session, task, r) = (
        decision.session.to_string(),
        decision.task.map(str::to_owned),
        decision.result.clone(),
    );
    db.submit(move |tx| {
        tx.execute(
            "INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,
            behaviour,hard,soft,missing,conflicts,evidence_refs,evidence,latency_ms,created_at)
            VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
            params![
                id,
                session,
                decision.turn,
                task,
                label(&r.phase),
                1 + decision.at.fill_rounds + decision.at.replans,
                label(&r.verdict),
                r.weight,
                label(&r.behaviour),
                json!(r.hard).to_string(),
                json!(r.soft).to_string(),
                json!(r.missing).to_string(),
                json!(r.conflicts).to_string(),
                json!(r.evidence_refs).to_string(),
                decision.evidence.to_string(),
                decision.latency as i64,
                now_ms()
            ],
        )?;
        for answer in &answers {
            insert_answer(tx, Some(&session), Some(&id), answer)?;
        }
        Ok(())
    });
}
pub(crate) fn outcome(
    db: &Db,
    task: &str,
    session: Option<String>,
    outcome: Outcome,
    notes: Option<&str>,
) {
    let Some(session) = session else { return };
    let (task, notes) = (task.to_string(), notes.map(str::to_owned));
    db.submit(move |tx| {
        tx.execute(
            "UPDATE gate_decisions SET outcome=?1,outcome_notes=?2,outcome_at=?3
            WHERE session_id=?5 AND (
              rowid=(SELECT MAX(g.rowid) FROM gate_decisions g WHERE g.session_id=?5
                AND g.phase='plan' AND EXISTS (SELECT 1 FROM json_each(g.evidence,'$.plan.tasks')
                  WHERE json_extract(value,'$.id')=?4))
              OR (task_id=?4 AND rowid>=COALESCE((SELECT MAX(g.rowid) FROM gate_decisions g
                WHERE g.session_id=?5 AND g.phase='plan'
                  AND EXISTS (SELECT 1 FROM json_each(g.evidence,'$.plan.tasks')
                    WHERE json_extract(value,'$.id')=?4)),rowid)))",
            params![label(&outcome), notes, now_ms(), task, session],
        )?;
        Ok(())
    });
}
pub(crate) fn label(value: &impl serde::Serialize) -> String {
    serde_json::to_value(value)
        .unwrap_or(Value::Null)
        .as_str()
        .unwrap_or("unknown")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unbound_outcome_leaves_same_task_in_two_sessions_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Db::open(&tmp.path().join("gate.db")).unwrap();
        db.submit(|tx| {
            for session in ["first", "second"] {
                tx.execute(
                    "INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at)
                    VALUES (?1,'orchestrator','auto','efficient',0,0)",
                    [session],
                )?;
            }
            Ok(())
        });
        let result = teff_gate::action_gate(&teff_gate::evidence::ActionEvidence {
            task: Some("T1".into()),
            path: "a.rs".into(),
            applies: true,
            inside_write_set: true,
            lease_held: true,
            sot: vec![],
            lines_changed: 1,
            planned_lines: None,
        });
        for session in ["first", "second"] {
            record(
                &db,
                Decision {
                    session,
                    turn: 1,
                    task: Some("T1"),
                    at: Attempt::default(),
                    result: &result,
                    evidence: json!({}),
                    latency: 0,
                },
                vec![],
            );
        }
        outcome(&db, "T1", None, Outcome::Failure, Some("unbound"));
        db.flush().unwrap();
        let unchanged = || {
            db.read(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM gate_decisions WHERE outcome IS NULL
                AND outcome_notes IS NULL AND outcome_at IS NULL",
                    [],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .unwrap()
        };
        assert_eq!(unchanged(), 2);
        outcome(
            &db,
            "T1",
            Some("first".into()),
            Outcome::Success,
            Some("bound"),
        );
        db.flush().unwrap();
        assert_eq!(unchanged(), 1);
        assert_eq!(
            db.read(|c| Ok(c.query_row(
                "SELECT outcome FROM gate_decisions WHERE session_id='first'",
                [],
                |r| r.get::<_, String>(0)
            )?))
            .unwrap(),
            "success"
        );
    }
}
