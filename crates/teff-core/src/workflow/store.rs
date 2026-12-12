//! `routing_outcomes` rows and the gate-decision reads the difficulty needs.

use serde_json::Value;
use teff_store::{Db, new_id, now_ms};

use super::RoutedTask;
use crate::protocol::SessionId;

/// One attempt of one task, with the outcome it ended in.
pub(super) struct Row<'a> {
    pub session: &'a SessionId,
    pub turn: u32,
    pub task: &'a RoutedTask,
    pub static_difficulty: f32,
    pub judge_difficulty: Option<f32>,
    pub outcome: &'static str,
}

// [SOT:store:judge-names] The judge difficulty is stored in `routing_outcomes.judge_difficulty`.
pub(super) fn record(db: &Db, row: Row<'_>) {
    let (id, session, turn) = (new_id(), row.session.0.clone(), i64::from(row.turn));
    let (task, role) = (row.task.task.id.clone(), super::route::label(row.task.role));
    let (attempt, difficulty) = (i64::from(row.task.attempt), f64::from(row.task.difficulty));
    let (stat, judge) = (f64::from(row.static_difficulty), row.judge_difficulty.map(f64::from));
    let (confidence, outcome) = (f64::from(row.task.confidence), row.outcome);
    db.submit(move |tx| {
        tx.execute(
            "INSERT INTO routing_outcomes (id, session_id, turn, task_id, role, attempt, difficulty,
             static_difficulty, judge_difficulty, confidence, outcome, created_at, model, tokens, cost_usd)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
               (SELECT s.model FROM subagent_runs r JOIN sessions s ON s.id = r.session_id
                 WHERE r.parent_session = ?2 AND r.task_id = ?4 AND r.role = ?5 ORDER BY r.attempt DESC, r.rowid DESC LIMIT 1),
               (SELECT SUM(u.input + u.output + u.cache_read + u.cache_write) FROM usage_log u
                 WHERE u.session_id = (SELECT r.session_id FROM subagent_runs r
                   WHERE r.parent_session = ?2 AND r.task_id = ?4 AND r.role = ?5 ORDER BY r.attempt DESC, r.rowid DESC LIMIT 1)),
               (SELECT SUM(u.cost_usd) FROM usage_log u
                 WHERE u.session_id = (SELECT r.session_id FROM subagent_runs r
                   WHERE r.parent_session = ?2 AND r.task_id = ?4 AND r.role = ?5 ORDER BY r.attempt DESC, r.rowid DESC LIMIT 1)))",
            rusqlite::params![id, session, turn, task, role, attempt, difficulty, stat, judge, confidence, outcome, now_ms()],
        )?;
        Ok(())
    });
}

/// Paths a decision with outcome `failure` touched: the files of failed reviews and the write
/// set of a failed single-task plan.
pub(super) fn failed_paths(db: &Db) -> Vec<String> {
    let _ = db.flush();
    let rows: Vec<(String, Option<String>, String)> = db
        .read(|c| {
            let mut query = c.prepare(
                "SELECT phase, task_id, evidence FROM gate_decisions
                 WHERE outcome='failure' AND evidence IS NOT NULL ORDER BY rowid DESC LIMIT 200",
            )?;
            Ok(query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap_or_default();
    let mut paths = Vec::new();
    for (phase, task, evidence) in rows {
        let Ok(ev) = serde_json::from_str::<Value>(&evidence) else {
            continue;
        };
        let strings = |v: Option<&Value>| -> Vec<String> {
            v.and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
                .unwrap_or_default()
        };
        match phase.as_str() {
            "review" => paths.extend(strings(ev.get("changed"))),
            "plan" => {
                let tasks = ev.pointer("/plan/tasks").and_then(Value::as_array);
                for t in tasks.into_iter().flatten() {
                    if task.as_deref().is_some_and(|id| t.get("id").and_then(Value::as_str) == Some(id)) {
                        paths.extend(strings(t.get("write_set")));
                    }
                }
            }
            _ => {}
        }
    }
    paths.sort();
    paths.dedup();
    paths
}
