use std::collections::BTreeMap;

use teff_gate::ask::{CascadeCount, JudgeStatus, TierCount, Use};
use teff_gate::judge::{JudgeMode, Tier};
use teff_store::Db;

use crate::judge_privacy::destination;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredTier {
    pub use_no: i64,
    pub judge: String,
    pub questions: i64,
    pub unknown: i64,
}

pub fn overview_line(status: &JudgeStatus, consent: bool) -> String {
    if status.mode == JudgeMode::Off {
        return "judge   no judge: rules and fallbacks   nothing leaves this machine".into();
    }
    if consent && let Some(remote) = destination(status) {
        let next = if status.tiers.contains(&Tier::Scripted) {
            " then laya"
        } else {
            ""
        };
        return format!(
            "judge   {}: remote {remote}{next}   cards leave this machine",
            status.mode.as_str()
        );
    }
    if status.tiers.contains(&Tier::Scripted) {
        "judge   laya only   nothing leaves this machine".into()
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
        vec!["use  questions  remote  laya  fallback  remote unknown  laya unknown".into()];
    lines.extend(rows.into_iter().map(|(use_no, count)| {
        format!(
            "{use_no:<5}{:<11}{:<8}{:<6}{:<10}{:<16}{}",
            count.remote + count.laya + count.fallback,
            count.remote,
            count.laya,
            count.fallback,
            rate(count.remote_unknown, count.remote),
            rate(count.laya_unknown, count.laya),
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
    consent: bool,
) -> Vec<String> {
    section_with_patterns(status, live, stored, redactions, consent, 0)
}

pub fn section_with_patterns(
    status: &JudgeStatus,
    live: &[(Use, TierCount)],
    stored: &[StoredTier],
    redactions: u64,
    consent: bool,
    patterns: usize,
) -> Vec<String> {
    let tiers = if status.mode == JudgeMode::Off {
        "no judge: rules and fallbacks; nothing leaves this machine".into()
    } else if consent && let Some(remote) = destination(status) {
        format!(
            "remote {remote} (cards leave this machine){}  then use fallback",
            if status.tiers.contains(&Tier::Scripted) {
                "  then laya (local)"
            } else {
                ""
            }
        )
    } else if status.tiers.contains(&Tier::Scripted) {
        "laya (local)  then use fallback; nothing leaves this machine".into()
    } else {
        "no judge: rules and fallbacks; nothing leaves this machine".into()
    };
    let mut lines = vec![
        format!(
            "judge  mode {}   consent {}   redact: {patterns} user patterns, {redactions} redactions this session",
            status.mode.as_str(),
            if consent { "yes" } else { "no" }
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
            "laya" => {
                count.laya += questions;
                count.laya_unknown += unknown;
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
             FROM laya_answers WHERE created_at >= ?1 GROUP BY use_no, judge ORDER BY use_no, judge",
        )?;
        Ok(statement.query_map([since_ms], |row| Ok(StoredTier {
            use_no: row.get(0)?, judge: row.get(1)?, questions: row.get(2)?, unknown: row.get(3)?,
        }))?.collect::<rusqlite::Result<Vec<_>>>()?)
    }).map_err(|e| e.to_string())
}

pub(super) fn snapshot(cx: &crate::engine::CommandCx<'_>) -> (JudgeStatus, bool, u64, usize) {
    use crate::judge_privacy::{ConsentGate, RegexRedactor};
    let consent =
        cx.get::<ConsentGate>()
            .map_or(cx.settings().config.local.judge_remote_ok, |gate| {
                gate.refresh();
                gate.consent()
            });
    let status = cx.get::<teff_gate::ask::Asker>().map_or_else(
        || JudgeStatus {
            mode: cx
                .settings()
                .config
                .local
                .judge
                .with_remote_consent(consent),
            tiers: vec![],
            remote: None,
            leaves_machine: false,
        },
        |ask| ask.judge_status(),
    );
    let (redactions, patterns) = cx
        .get::<RegexRedactor>()
        .map_or((0, 0), |r| (r.redactions(), r.pattern_count()));
    (status, consent, redactions, patterns)
}
