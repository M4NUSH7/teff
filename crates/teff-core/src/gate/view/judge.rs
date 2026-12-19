use std::collections::BTreeMap;

use teff_gate::ask::{CascadeCount, JudgeStatus, TierCount, Use};
use teff_gate::judge::{JudgeMode, Tier};
use teff_gate::protocol::{Answer, Decoded};
use teff_store::Db;

use crate::judge_privacy::destination;
use crate::plan_gate::REQUEST_TYPE_MIN_P;
use crate::trace::collect::use_name;
use crate::judge_router::{LaneReport, LaneReportState};
use crate::judge_transport::Source;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaneState {
    Ok,
    Open { reason: String, retry_in_s: u64 },
    Probe,
    NotConfigured,
}

// [SOT:judge:source-rows] One row per source: what it is, whether it may answer, and how it has done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRow {
    pub source: Source,
    pub configured: bool,
    pub state: LaneState,
    pub serving: bool,
    pub calibrated: Vec<Use>,
    pub rate_limited: u64,
    pub requests: u64,
}

pub fn source_rows(
    report: &[LaneReport],
    serving: Option<Source>,
    shares: &dyn Fn(Source) -> (u64, u64),
) -> Vec<SourceRow> {
    [Source::Google, Source::Jev]
        .into_iter()
        .map(|source| {
            let (rate_limited, requests) = shares(source);
            let Some(lane) = report.iter().find(|lane| lane.source == source) else {
                return SourceRow {
                    source,
                    configured: false,
                    state: LaneState::NotConfigured,
                    serving: serving == Some(source),
                    calibrated: Vec::new(),
                    rate_limited,
                    requests,
                };
            };
            let state = match &lane.state {
                LaneReportState::Closed => LaneState::Ok,
                LaneReportState::Open { reason } => LaneState::Open {
                    reason: reason.clone(),
                    retry_in_s: 0,
                },
                LaneReportState::Probe => LaneState::Probe,
            };
            SourceRow {
                source,
                configured: true,
                state,
                serving: serving == Some(source),
                calibrated: lane.calibrated.clone(),
                rate_limited,
                requests,
            }
        })
        .collect()
}

/// Puts the remaining cooldown of each open lane on its row.
pub fn set_retry(rows: &mut [SourceRow], retry: &dyn Fn(Source) -> Option<u64>) {
    for row in rows {
        if let LaneState::Open { retry_in_s, .. } = &mut row.state {
            *retry_in_s = retry(row.source).unwrap_or(0);
        }
    }
}

fn state_text(state: &LaneState) -> String {
    match state {
        LaneState::Ok => "ok".into(),
        LaneState::Open {
            reason,
            retry_in_s,
        } => format!("unavailable ({reason}), probe in {} s", (*retry_in_s).max(1)),
        LaneState::Probe => "probing".into(),
        LaneState::NotConfigured => "no key".into(),
    }
}

pub fn decisions_line(rows: &[SourceRow]) -> Option<String> {
    let configured: Vec<&SourceRow> = rows.iter().filter(|row| row.configured).collect();
    if configured.is_empty() {
        return None;
    }
    let active = rows
        .iter()
        .find(|row| row.serving)
        .or_else(|| rows.iter().find(|row| row.state == LaneState::Ok));
    let active = active.map_or("none", |row| row.source.as_str());
    let states = configured
        .iter()
        .map(|row| format!("{}: {}", row.source.as_str(), state_text(&row.state)))
        .collect::<Vec<_>>()
        .join("   ");
    Some(format!("decisions   active: {active}   {states}"))
}

pub fn row_text(row: &SourceRow) -> String {
    let uses = if row.calibrated.is_empty() {
        "none".to_string()
    } else {
        row.calibrated
            .iter()
            .map(|use_| format!("{use_:?}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let share = if row.requests == 0 {
        "no requests in the last day".to_string()
    } else {
        format!(
            "rate-limited {} of {} requests in the last day",
            rate(row.rate_limited, row.requests),
            row.requests
        )
    };
    format!(
        "{}: {}, calibrated for {}, {share}, {}",
        row.source.as_str(),
        if row.configured {
            "configured"
        } else {
            "not configured"
        },
        uses,
        state_text(&row.state)
    )
}

pub fn source_change_text(from: Option<Source>, to: Source, reason: Option<&str>) -> String {
    match (from, reason) {
        (Some(from), Some(reason)) if from != to => {
            format!("decisions: {} ({} unavailable: {reason})", to.as_str(), from.as_str())
        }
        (Some(from), None) if from == to => {
            format!("decisions: {} (available again)", to.as_str())
        }
        _ => format!("decisions: {}", to.as_str()),
    }
}

// [SOT:judge:verdict-shown] The line the user reads when the model decided a change needs a plan: source, answer, score.
pub fn verdict_text(source: Source, use_: Use, answer: &Answer) -> Option<String> {
    let Decoded::Choice(i) = answer.decoded else { return None };
    let p = *answer.probabilities.get(i)?;
    // request types 2 and 3 are a feature and a fix
    let needs_plan = use_ == Use::NeedsPlan && matches!(i, 2 | 3) && p >= REQUEST_TYPE_MIN_P;
    let name = match source {
        Source::Google => "Google",
        Source::Jev => "Jev",
    };
    needs_plan.then(|| format!("{name}: needs a plan ({p:.2})"))
}

pub const NO_VERDICT: &str = "No decision yet in this session.";

struct Verdict {
    at: i64,
    use_no: i64,
    source: String,
    options: String,
    probabilities: String,
    decoded: String,
    behaviour: Option<String>,
}

/// The answer in words, its score, and what it led to where no gate result says so.
fn verdict_parts(v: &Verdict) -> (String, String, &'static str) {
    let probabilities: Vec<f32> = serde_json::from_str(&v.probabilities).unwrap_or_default();
    let options: Vec<String> = serde_json::from_str(&v.options).unwrap_or_default();
    let decoded: serde_json::Value = serde_json::from_str(&v.decoded).unwrap_or_default();
    let index = |key: &str| decoded.get(key).and_then(serde_json::Value::as_u64).map(|i| i as usize);
    let (answer, score, chosen) = if let Some(i) = index("choice").or_else(|| index("score")) {
        let option = options.get(i).and_then(|o| o.split(':').next()).map_or_else(|| i.to_string(), str::to_string);
        (option, probabilities.get(i), Some(i))
    } else if let Some(yes) = decoded.get("noul").and_then(serde_json::Value::as_bool) {
        (if yes { "yes" } else { "no" }.to_string(), probabilities.first(), None)
    } else {
        return ("unknown".into(), "-".into(), "rule: fixed rules decided");
    };
    let action = match chosen {
        Some(i) if v.use_no == Use::NeedsPlan as i64 => match score {
            Some(p) if *p < REQUEST_TYPE_MIN_P => "rule: fixed rules decided",
            _ if i >= 2 => "plan with steps",
            _ => "one-line plan",
        },
        _ => "answer used",
    };
    (answer, score.map_or_else(|| "-".into(), |p| format!("{p:.2}")), action)
}

/// The last 20 decisions a model made in `session`, newest first; empty when there is none.
pub fn verdict_lines(db: &Db, session: &str) -> Result<Vec<String>, String> {
    db.flush().map_err(|e| e.to_string())?;
    let verdicts = db
        .read(|c| {
            let mut statement = c.prepare(
                "SELECT a.created_at, a.use_no, COALESCE(a.source, a.judge), a.options, a.probabilities, a.decoded, d.behaviour
                 FROM judge_answers a LEFT JOIN gate_decisions d ON d.id = a.gate_decision_id
                 WHERE (a.session_id = ?1 OR (a.session_id IS NULL AND a.created_at >= (SELECT created_at FROM sessions WHERE id = ?1)))
                 AND a.judge <> 'fallback'
                 ORDER BY a.created_at DESC, a.rowid DESC LIMIT 20",
            )?;
            Ok(statement
                .query_map([session], |row| {
                    Ok(Verdict {
                        at: row.get(0)?,
                        use_no: row.get(1)?,
                        source: row.get(2)?,
                        options: row.get(3)?,
                        probabilities: row.get(4)?,
                        decoded: row.get(5)?,
                        behaviour: row.get(6)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .map_err(|e| e.to_string())?;
    let now = teff_store::now_ms();
    let lines = verdicts.iter().map(|v| {
        let (answer, score, action) = verdict_parts(v);
        format!(
            "  {}  {}  {}  {answer}  {score}  {}",
            crate::when::local(v.at, now, crate::when::offset_at(v.at)),
            use_name(v.use_no),
            v.source,
            v.behaviour.as_deref().unwrap_or(action)
        )
    });
    let mut out: Vec<String> = lines.collect();
    if !out.is_empty() {
        out.insert(0, "verdicts of this session (time, use, source, answer, score, action)".into());
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTier {
    pub use_no: i64,
    pub judge: String,
    pub questions: i64,
    pub unknown: i64,
}

pub fn overview_line(status: &JudgeStatus) -> String {
    if status.mode == JudgeMode::Off {
        return "judge   no judge: rules and fallbacks   nothing leaves this machine".into();
    }
    if let Some(remote) = destination(status) {
        return format!(
            "judge   {}: remote {remote}   cards leave this machine",
            status.mode.as_str()
        );
    }
    if status.tiers.contains(&Tier::Scripted) {
        "judge   scripted answers only   nothing leaves this machine".into()
    } else {
        "judge   no judge: rules and fallbacks   nothing leaves this machine".into()
    }
}

/// The reviewer cascade totals of this session.
pub fn cascade_line(counts: &[(Use, CascadeCount)]) -> String {
    let mut total = CascadeCount::default();
    for (_, count) in counts {
        total += *count;
    }
    format!(
        "cascade  {} unsure, {} resolved by the reviewer, {} left unknown",
        total.unsure, total.resolved, total.unresolved
    )
}

pub fn rate(unknown: u64, questions: u64) -> String {
    if questions == 0 {
        "-".into()
    } else {
        format!(
            "{}%",
            (u128::from(unknown) * 100 + u128::from(questions) / 2) / u128::from(questions)
        )
    }
}

fn table(rows: impl IntoIterator<Item = (i64, TierCount)>) -> Vec<String> {
    let mut lines =
        vec!["use  questions  remote  scripted  fallback  remote unknown  scripted unknown".into()];
    lines.extend(rows.into_iter().map(|(use_no, count)| {
        format!(
            "{use_no:<5}{:<11}{:<8}{:<10}{:<10}{:<16}{}",
            count.remote + count.scripted + count.fallback,
            count.remote,
            count.scripted,
            count.fallback,
            rate(count.remote_unknown, count.remote),
            rate(count.scripted_unknown, count.scripted),
        )
    }));
    if lines.len() == 1 {
        lines.push("  no questions".into());
    }
    lines
}

pub fn section(
    status: &JudgeStatus,
    live: &[(Use, TierCount)],
    stored: &[StoredTier],
    redactions: u64,
) -> Vec<String> {
    section_with_patterns(status, live, stored, redactions, 0)
}

pub fn section_with_patterns(
    status: &JudgeStatus,
    live: &[(Use, TierCount)],
    stored: &[StoredTier],
    redactions: u64,
    patterns: usize,
) -> Vec<String> {
    let tiers = if status.mode == JudgeMode::Off {
        "no judge: rules and fallbacks; nothing leaves this machine".into()
    } else if let Some(remote) = destination(status) {
        format!("remote {remote} (cards leave this machine)  then use fallback")
    } else if status.tiers.contains(&Tier::Scripted) {
        "scripted (no model)  then use fallback; nothing leaves this machine".into()
    } else {
        "no judge: rules and fallbacks; nothing leaves this machine".into()
    };
    let mut lines = vec![
        format!(
            "judge  mode {}   redact: {patterns} user patterns, {redactions} redactions this session",
            status.mode.as_str()
        ),
        format!("tiers  {tiers}"),
        "this session".into(),
    ];
    lines.extend(table(
        live.iter().map(|(use_, count)| (*use_ as i64, *count)),
    ));
    lines.push("last 7 days".into());
    let mut counts: BTreeMap<i64, TierCount> = BTreeMap::new();
    for row in stored {
        let count = counts.entry(row.use_no).or_default();
        let (questions, unknown) = (row.questions.max(0) as u64, row.unknown.max(0) as u64);
        match row.judge.as_str() {
            "remote" => {
                count.remote += questions;
                count.remote_unknown += unknown;
            }
            // stored value of the scripted tier
            "scripted" => {
                count.scripted += questions;
                count.scripted_unknown += unknown;
            }
            _ => count.fallback += questions,
        }
    }
    lines.extend(table(counts));
    lines
}

pub fn stored_tiers(db: &Db, since_ms: i64) -> Result<Vec<StoredTier>, String> {
    db.flush().map_err(|e| e.to_string())?;
    db.read(|c| {
        let mut statement = c.prepare(
            "SELECT use_no, judge, COUNT(*), SUM(CASE WHEN decoded = '\"unknown\"' THEN 1 ELSE 0 END)
             FROM judge_answers WHERE created_at >= ?1 GROUP BY use_no, judge ORDER BY use_no, judge",
        )?;
        Ok(statement.query_map([since_ms], |row| Ok(StoredTier {
            use_no: row.get(0)?, judge: row.get(1)?, questions: row.get(2)?, unknown: row.get(3)?,
        }))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).map_err(|e| e.to_string())
}

pub(super) fn snapshot(cx: &crate::engine::CommandCx<'_>) -> (JudgeStatus, u64, usize) {
    use crate::judge_privacy::{JudgeRefresh, RegexRedactor};
    if let Some(refresh) = cx.get::<JudgeRefresh>() {
        refresh.refresh();
    }
    let status = cx.get::<teff_gate::ask::Asker>().map_or_else(
        || JudgeStatus {
            mode: cx.settings().config.judge.mode,
            tiers: vec![],
            remote: None,
            leaves_machine: false,
        },
        |ask| ask.judge_status(),
    );
    let (redactions, patterns) = cx
        .get::<RegexRedactor>()
        .map_or((0, 0), |r| (r.redactions(), r.pattern_count()));
    (status, redactions, patterns)
}

pub(super) fn lanes(cx: &crate::engine::CommandCx<'_>) -> (Vec<LaneReport>, Option<Source>) {
    cx.get::<crate::judge_source::SourceState>()
        .map_or_else(|| (Vec::new(), None), |state| (state.report(), state.serving()))
}
