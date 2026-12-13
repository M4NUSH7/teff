//! Read-only queries behind `/gate` and `teff gate export`.

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::collections::BTreeMap;
use teff_store::Db;

/// The yes/no uses (coverage, scope, requirement) whose truth the task outcome settles.
pub const OUTCOME_USES: [i64; 3] = [2, 3, 9];
/// Difficulty bucket labels, in order.
pub const DIFFICULTY: [&str; 4] = ["<0.25", "0.25-0.5", "0.5-0.75", ">=0.75"];

pub struct DecisionRow {
    pub id: String,
    pub session_id: String,
    pub turn: i64,
    pub task_id: Option<String>,
    pub phase: String,
    pub attempt: i64,
    pub verdict: String,
    pub weight: f64,
    pub behaviour: String,
    pub hard: String,
    pub soft: String,
    pub missing: String,
    pub conflicts: String,
    pub evidence_refs: String,
    pub evidence: Option<String>,
    pub latency_ms: Option<i64>,
    pub outcome: Option<String>,
    pub outcome_notes: Option<String>,
    pub created_at: i64,
    pub outcome_at: Option<i64>,
}

const DECISION_COLUMNS: &str = "id, session_id, turn, task_id, phase, attempt, verdict, weight,
    behaviour, hard, soft, missing, conflicts, evidence_refs, evidence, latency_ms, outcome,
    outcome_notes, created_at, outcome_at";

fn decision(r: &rusqlite::Row<'_>) -> rusqlite::Result<DecisionRow> {
    Ok(DecisionRow {
        id: r.get(0)?,
        session_id: r.get(1)?,
        turn: r.get(2)?,
        task_id: r.get(3)?,
        phase: r.get(4)?,
        attempt: r.get(5)?,
        verdict: r.get(6)?,
        weight: r.get(7)?,
        behaviour: r.get(8)?,
        hard: r.get(9)?,
        soft: r.get(10)?,
        missing: r.get(11)?,
        conflicts: r.get(12)?,
        evidence_refs: r.get(13)?,
        evidence: r.get(14)?,
        latency_ms: r.get(15)?,
        outcome: r.get(16)?,
        outcome_notes: r.get(17)?,
        created_at: r.get(18)?,
        outcome_at: r.get(19)?,
    })
}

/// The newest decisions of the project, newest first.
pub fn recent(db: &Db, limit: usize) -> teff_store::Result<Vec<DecisionRow>> {
    db.flush()?;
    db.read(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {DECISION_COLUMNS} FROM gate_decisions ORDER BY created_at DESC, id DESC LIMIT ?1"
        ))?;
        let rows = stmt
            .query_map([limit as i64], decision)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
}

/// One decision by full id or by a prefix that names exactly one.
pub fn find(db: &Db, text: &str) -> Result<DecisionRow, String> {
    let text = text.trim();
    db.flush().map_err(|e| e.to_string())?;
    let mut found = db
        .read(|c| {
            let mut stmt = c.prepare(&format!(
                "SELECT {DECISION_COLUMNS} FROM gate_decisions WHERE id LIKE ?1 ESCAPE '\\' LIMIT 2"
            ))?;
            let pattern = format!(
                "{}%",
                text.replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            );
            let rows = stmt
                .query_map([pattern], decision)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .map_err(|e| e.to_string())?;
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err(format!("no gate decision `{text}`")),
        _ => Err(format!("`{text}` names more than one gate decision")),
    }
}

/// One answer to a yes/no question, with the outcome of the decision it fed.
pub struct Settled {
    pub use_no: i64,
    pub question: String,
    pub card: String,
    /// P(true); `None` when the answer was unknown (abstain band or no model).
    pub p: Option<f64>,
    /// The remote judge's own P(true), even when the band left the answer unsure or the reviewer settled it; `None` for other tiers and rows from before migration 0024.
    pub first_p: Option<f64>,
    /// What the task outcome says the answer should have been.
    pub truth: bool,
}

pub struct Answers {
    pub settled: Vec<Settled>,
    /// Answers whose decision has no success or failure outcome yet (partial and aborted too).
    pub no_outcome: usize,
}

pub(super) struct UseStats {
    pub use_no: i64,
    pub asked: u32,
    pub unknown: u32,
    pub calibration: Calibration,
}

/// Per-use counts; `settled` is the answers of uses 2, 3 and 9 already loaded by the caller.
pub(super) fn per_use(db: &Db, settled: &[Settled]) -> teff_store::Result<Vec<UseStats>> {
    db.flush()?;
    let mut stats = db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT use_no, COUNT(*), SUM(CASE WHEN decoded = '\"unknown\"' THEN 1 ELSE 0 END)
             FROM judge_answers GROUP BY use_no ORDER BY use_no",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(UseStats {
                    use_no: r.get(0)?,
                    asked: r.get(1)?,
                    unknown: r.get(2)?,
                    calibration: Calibration::default(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })?;
    let mut grouped: BTreeMap<i64, Vec<&Settled>> = BTreeMap::new();
    for s in settled {
        grouped.entry(s.use_no).or_default().push(s);
    }
    for stat in &mut stats {
        if OUTCOME_USES.contains(&stat.use_no) {
            stat.calibration = calibrate(grouped.get(&stat.use_no).into_iter().flatten().copied());
        }
    }
    Ok(stats)
}

/// The yes/no answers of uses 2, 3 and 9, oldest first, split by whether an outcome settles them.
pub fn answers(db: &Db, use_no: Option<i64>) -> teff_store::Result<Answers> {
    db.flush()?;
    db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT a.use_no, a.question, a.card, a.probabilities, a.decoded, d.outcome,
                    CASE WHEN a.judge = 'remote' THEN a.first_probabilities END
             FROM judge_answers a LEFT JOIN gate_decisions d ON d.id = a.gate_decision_id
             WHERE a.use_no IN (2, 3, 9) AND a.kind = 'noul' AND (?1 IS NULL OR a.use_no = ?1)
             ORDER BY a.created_at, a.id",
        )?;
        let mut out = Answers {
            settled: vec![],
            no_outcome: 0,
        };
        let mut rows = stmt.query([use_no])?;
        while let Some(r) = rows.next()? {
            let outcome: Option<String> = r.get(5)?;
            let truth = match outcome.as_deref() {
                Some("success") => true,
                Some("failure") => false,
                _ => {
                    out.no_outcome += 1;
                    continue;
                }
            };
            let probabilities: String = r.get(3)?;
            let decoded: String = r.get(4)?;
            let first: Option<String> = r.get(6)?;
            out.settled.push(Settled {
                use_no: r.get(0)?,
                question: r.get(1)?,
                card: r.get(2)?,
                p: p_true(&probabilities, &decoded),
                first_p: first.as_deref().and_then(first_p),
                truth,
            });
        }
        Ok(out)
    })
}

fn first_p(probabilities: &str) -> Option<f64> {
    serde_json::from_str::<Vec<f64>>(probabilities).ok()?.first().copied().filter(|p| p.is_finite())
}

fn p_true(probabilities: &str, decoded: &str) -> Option<f64> {
    let decoded: Value = serde_json::from_str(decoded).ok()?;
    decoded.get("noul")?.as_bool()?;
    serde_json::from_str::<Vec<f64>>(probabilities)
        .ok()?
        .first()
        .copied()
}

#[derive(Default)]
pub struct Calibration {
    /// Per tenth of P(true): answers and how many agreed with the outcome.
    pub buckets: [(u32, u32); 10],
    pub unknown: u32,
}

pub fn calibrate<'a>(settled: impl IntoIterator<Item = &'a Settled>) -> Calibration {
    let mut cal = Calibration::default();
    for s in settled {
        let Some(p) = s.p else {
            cal.unknown += 1;
            continue;
        };
        let bucket = ((p * 10.0) as usize).min(9);
        cal.buckets[bucket].0 += 1;
        cal.buckets[bucket].1 += u32::from((p >= 0.5) == s.truth);
    }
    cal
}

/// Settled yes/no answers `teff gate calibrate` needs before it suggests a band.
pub const MIN_SETTLED: usize = 30;
/// Answers a bound must rest on.
const MIN_BACKING: usize = 10;

/// A suggested band; `None` keeps the current bound (no value reached the target on enough answers).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Suggested {
    pub low: Option<f64>,
    pub high: Option<f64>,
}

/// [SOT:judge:calibrate] The band the user's own answers support; `Err(n)` when only `n` answers carry a probability.
pub fn suggest(settled: &[Settled], target: f64) -> Result<Suggested, usize> {
    let ps: Vec<(f64, bool)> = settled.iter().filter_map(|s| Some((s.first_p?, s.truth))).collect();
    if ps.len() < MIN_SETTLED {
        return Err(ps.len());
    }
    let step = |k: u32| f64::from(k) / 100.0;
    // Smallest high bound whose answers at or above it agree with a true outcome.
    let high = (50..=99).map(step).find(|&t| {
        let above: Vec<_> = ps.iter().filter(|(p, _)| *p >= t - 1e-9).collect();
        above.len() >= MIN_BACKING
            && above.iter().filter(|(_, truth)| *truth).count() as f64 >= target * above.len() as f64 - 1e-9
    });
    // Largest low bound whose answers at or below it agree with a false outcome.
    let low = (1..=50).rev().map(step).find(|&t| {
        let below: Vec<_> = ps.iter().filter(|(p, _)| *p <= t + 1e-9).collect();
        below.len() >= MIN_BACKING
            && below.iter().filter(|(_, truth)| !*truth).count() as f64 >= target * below.len() as f64 - 1e-9
    });
    Ok(Suggested { low, high })
}

/// The share of answers with a probability that fall inside the band (the ones the reviewer would get).
pub fn unsure_share(settled: &[Settled], low: f64, high: f64) -> Option<f64> {
    let ps: Vec<f64> = settled.iter().filter_map(|s| s.first_p).collect();
    (!ps.is_empty()).then(|| ps.iter().filter(|p| **p >= low - 1e-9 && **p <= high + 1e-9).count() as f64 / ps.len() as f64)
}

/// Tasks and successes per difficulty bucket, by role.
pub type Roles = BTreeMap<String, [(u32, u32); 4]>;

/// Per role: tasks and successes per difficulty bucket. `None` when `routing_outcomes` is absent.
pub fn routing(db: &Db) -> teff_store::Result<Option<Roles>> {
    db.flush()?;
    db.read(|c| {
        if !has_table(c, "routing_outcomes")? {
            return Ok(None);
        }
        let mut stmt = c.prepare(
            "SELECT role, difficulty, outcome FROM routing_outcomes
             WHERE difficulty IS NOT NULL AND outcome IS NOT NULL",
        )?;
        let mut roles = Roles::new();
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let (role, difficulty, outcome): (String, f64, String) =
                (r.get(0)?, r.get(1)?, r.get(2)?);
            let bucket = match difficulty {
                d if d < 0.25 => 0,
                d if d < 0.5 => 1,
                d if d < 0.75 => 2,
                _ => 3,
            };
            let cell = &mut roles.entry(role).or_default()[bucket];
            cell.0 += 1;
            cell.1 += u32::from(outcome == "success");
        }
        Ok(Some(roles))
    })
}

fn has_table(c: &Connection, name: &str) -> rusqlite::Result<bool> {
    Ok(c.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [name],
        |_| Ok(()),
    )
    .optional()?
    .is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calibration_uses_only_remote_answers_written_after_migration_0024() {
        let dir = tempfile::tempdir().expect("tmp");
        let db = Db::open(&dir.path().join("teff.db")).expect("db");
        db.write(|tx| {
            tx.execute(
                "INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s','orchestrator','auto','efficient',0,0)",
                [],
            )?;
            tx.execute(
                "INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,behaviour,hard,soft,missing,conflicts,evidence_refs,outcome,created_at)
                 VALUES ('d','s',1,'T','plan',1,'yes',0.9,'proceed','[]','[]','[]','[]','[]','success',1)",
                [],
            )?;
            // (judge, stored probabilities, first_probabilities): a local row, a local row with a stray
            // first value, a remote row from before the migration, and a remote row after it.
            let rows = [
                ("scripted", "[0.55]", None),
                ("scripted", "[0.55]", Some("[0.70]")),
                ("remote", "[0.60]", None),
                ("remote", "[0.50]", Some("[0.40]")),
            ];
            for (n, (judge, p, first)) in rows.iter().enumerate() {
                tx.execute(
                    "INSERT INTO judge_answers (id,session_id,use_no,card_sha,card,question,kind,options,probabilities,decoded,checkpoint,cached,gate_decision_id,created_at,judge,first_probabilities)
                     VALUES (?1,'s',2,'sha','card','q','noul','[]',?2,'\"unknown\"','ck',0,'d',?3,?4,?5)",
                    rusqlite::params![format!("a{n}"), p, n as i64, judge, first],
                )?;
            }
            Ok(())
        })
        .expect("seed");
        let found = answers(&db, None).expect("answers");
        assert_eq!(found.settled.len(), 4);
        let firsts: Vec<Option<f64>> = found.settled.iter().map(|s| s.first_p).collect();
        assert_eq!(firsts, [None, None, None, Some(0.40)], "only the remote row with its own first probabilities");
        assert_eq!(unsure_share(&found.settled, 0.3, 0.9), Some(1.0));
    }
}
