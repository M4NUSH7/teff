//! `/gate`: the bands, the latest decisions, calibration per probability bucket and routing.

mod data;
pub mod judge;

pub use data::{
    Answers, Calibration, DecisionRow, MIN_SETTLED, OUTCOME_USES, Settled, Suggested, answers, calibrate, suggest,
    unsure_share,
};

use crate::commands::{
    Command, CommandSpec, close_menu, complain, format_time, menu_key, menu_row, open_menu,
    say_lines,
};
use crate::config::Gate;
use crate::engine::CommandCx;
use crate::judge_transport::Source;
use crate::protocol::{Menu, MenuAct, RowMark};
use futures_util::future::BoxFuture;
use teff_gate::{CheckOutcome, Conflict, Missing};
use teff_store::Db;

const MENU: &str = "gate";
const LAST: usize = 10;

pub struct GateCommand {
    spec: CommandSpec,
}

impl Default for GateCommand {
    fn default() -> Self {
        Self {
            // The listed words are offered; a decision id is free text, so other words are not refused.
            spec: CommandSpec::new(
                "gate",
                "gate bands, decisions, calibration, routing",
                "/gate [stats | judge | calibration [use] | <decision id>]",
            )
            .with_args(&["stats", "judge", "calibration"])
            .with_free_args(),
        }
    }
}

impl Command for GateCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let (db, gate) = (cx.db().clone(), cx.settings().workflow.gate.clone());
            let arg = args.trim();
            let (word, rest) = arg.split_once(char::is_whitespace).unwrap_or((arg, ""));
            let (status, redactions, patterns) = judge::snapshot(cx);
            let (report, serving) = judge::lanes(cx);
            let router = cx.get::<crate::judge_source::SourceState>().and_then(|state| state.router());
            let retries = [Source::Google, Source::Jev].map(|source| router.as_ref().and_then(|r| r.retry_in_s(source)));
            let retry = move |source: Source| match source {
                Source::Google => retries[0],
                Source::Jev => retries[1],
            };
            let judge = &cx.settings().config.judge;
            let (band, _) = crate::judge_remote::unsure_band(judge.unsure_low, judge.unsure_high);
            let session = cx.session().0.clone();
            // printed beside the menu of gate decisions, which does not hold them
            let mut verdicts = Vec::new();
            let shown = match word {
                "" | "stats" => {
                    let menu_wanted = word.is_empty();
                    let found = blocking(move || {
                        let (mut lines, rows) = overview(&db, &gate)?;
                        let verdicts = judge::verdict_lines(&db, &session)?;
                        let mut source_rows = judge::source_rows(&report, serving, &day_shares(&db));
                        judge::set_retry(&mut source_rows, &retry);
                        lines.insert(1, judge::overview_line(&status));
                        if let Some(line) = judge::decisions_line(&source_rows) {
                            lines.insert(2, line);
                        }
                        if verdicts.is_empty() {
                            lines.push(judge::NO_VERDICT.into());
                        } else {
                            lines.extend(verdicts.iter().cloned());
                        }
                        Ok((lines, if menu_wanted { rows } else { Vec::new() }, verdicts))
                    })
                    .await;
                    found.map(|(lines, rows, found)| {
                        verdicts = found;
                        (lines, rows)
                    })
                }
                "judge" => blocking(move || {
                    let stored = judge::stored_tiers(&db, teff_store::now_ms() - 7 * 24 * 60 * 60 * 1000)?;
                    let mut lines = judge::section_with_patterns(&status, &teff_gate::ask::judge_tier_counts(), &stored, redactions, patterns);
                    lines.insert(2, judge::cascade_line(&teff_gate::ask::judge_cascade_counts()));
                    let mut source_rows = judge::source_rows(&report, serving, &day_shares(&db));
                    judge::set_retry(&mut source_rows, &retry);
                    let decisions = judge::decisions_line(&source_rows);
                    if let Some(text) = decisions.as_deref().and_then(|line| line.strip_prefix("decisions   ")) {
                        lines.insert(2, format!("sources  {text}"));
                    }
                    Ok(lines)
                }).await.map(|lines| (lines, Vec::new())),
                "calibration" => match parse_use(rest.trim()) {
                    Ok(use_no) => blocking(move || calibration_block(&db, use_no, band))
                        .await
                        .map(|lines| (lines, Vec::new())),
                    Err(e) => Err(e),
                },
                id => {
                    let id = id.to_string();
                    blocking(move || data::find(&db, &id).map(|row| detail_lines(&row)))
                        .await
                        .map(|lines| (lines, Vec::new()))
                }
            };
            match shown {
                // the decisions are a menu and print nothing; with none, the text says so
                Ok((lines, rows)) if rows.is_empty() => say_lines(cx, &lines).await,
                Ok((_, rows)) => {
                    if !verdicts.is_empty() {
                        say_lines(cx, &verdicts).await;
                    }
                    open_menu(cx, "gate", menu(&rows));
                }
                Err(e) => complain(cx, &e),
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if act.key != "enter" {
                return;
            }
            let Some(id) = act.row.clone() else { return };
            close_menu(cx, &act.menu);
            let db = cx.db().clone();
            match blocking(move || data::find(&db, &id).map(|row| detail_lines(&row))).await {
                Ok(lines) => say_lines(cx, &lines).await,
                Err(e) => complain(cx, &e),
            }
        })
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("the lookup failed: {e}"))?
}

/// The rate-limited share of one source over the last day; an error counts as none.
fn day_shares(db: &Db) -> impl Fn(Source) -> (u64, u64) + '_ {
    let since = teff_store::now_ms() - 24 * 60 * 60 * 1000;
    move |source| crate::gate::store::rate_limited_share(db, source, since).unwrap_or((0, 0))
}

fn parse_use(text: &str) -> Result<Option<i64>, String> {
    match text {
        "" => Ok(None),
        "2" | "coverage" => Ok(Some(2)),
        "3" | "scope" => Ok(Some(3)),
        "9" | "requirement" => Ok(Some(9)),
        other => Err(format!(
            "unknown use `{other}`: 2 (coverage), 3 (scope) or 9 (requirement)"
        )),
    }
}

/// One decision as a row: the mark of its verdict, the check, when it ran in the user's time, and what followed.
fn decision_row(d: &DecisionRow) -> crate::protocol::MenuRow {
    let name = format!("{} {}", d.task_id.as_deref().unwrap_or("-"), d.phase);
    let when = crate::when::local(d.created_at, teff_store::now_ms(), crate::when::offset_at(d.created_at));
    let result = match d.outcome.as_deref() {
        Some(outcome) => format!("{}, {outcome}", d.behaviour),
        None => d.behaviour.clone(),
    };
    let mut row = menu_row(&d.id, vec![name, when, result]);
    row.mark = match d.verdict.as_str() {
        "yes" => RowMark::On,
        "no" => RowMark::Fail,
        _ => RowMark::Warn,
    };
    row
}

fn menu(rows: &[DecisionRow]) -> Menu {
    Menu {
        menu: MENU.into(),
        title: "Gate decisions".into(),
        columns: Vec::new(),
        rows: rows.iter().map(decision_row).collect(),
        keys: vec![menu_key("enter", "details"), menu_key("esc", "close")],
        footer: Some("The tables are in /gate stats".into()),
        selected: None,
        ..Menu::default()
    }
}

/// The text blocks of `/gate`, and the decisions the menu lists.
fn overview(db: &Db, gate: &Gate) -> Result<(Vec<String>, Vec<DecisionRow>), String> {
    let rows = data::recent(db, LAST).map_err(|e| e.to_string())?;
    let mut lines = vec![bands_line(gate)];
    lines.extend(last_lines(&rows));
    let found = data::answers(db, None).map_err(|e| e.to_string())?;
    lines.extend(calibration_lines(&data::calibrate(&found.settled), None));
    lines.extend(match data::per_use(db, &found.settled) {
        Ok(stats) => per_use_lines(&stats),
        Err(e) => vec![format!("per-use   unavailable: {e}")],
    });
    lines.extend(match data::routing(db) {
        Ok(found) => routing_lines(found),
        Err(e) => vec![format!("routing   unavailable: {e}")],
    });
    Ok((lines, rows))
}

fn calibration_block(db: &Db, use_no: Option<i64>, band: (f32, f32)) -> Result<Vec<String>, String> {
    let found = data::answers(db, use_no).map_err(|e| e.to_string())?;
    Ok(calibration_lines(&data::calibrate(&found.settled), Some(band)))
}

fn bands_line(g: &Gate) -> String {
    format!(
        "bands     proceed >= {:.2}   fill {:.2}-{:.2} (max {} rounds)   replan below or no (max {})   missing plan: {}",
        g.pass, g.fill, g.pass, g.max_fill_rounds, g.max_replans, g.on_missing_plan
    )
}

fn last_lines(rows: &[DecisionRow]) -> Vec<String> {
    if rows.is_empty() {
        return vec!["last      no decisions yet".into()];
    }
    let count =
        |json: &str| serde_json::from_str::<Vec<serde_json::Value>>(json).map_or(0, |v| v.len());
    rows.iter()
        .enumerate()
        .map(|(i, d)| {
            format!(
                "{}{:<4}{:<8}{:<4}{:.2}  {:<10}  {} missing  {} conflicts   {}",
                if i == 0 { "last      " } else { "          " },
                d.task_id.as_deref().unwrap_or("-"),
                d.phase,
                d.verdict,
                d.weight,
                d.behaviour,
                count(&d.missing),
                count(&d.conflicts),
                format_time(d.created_at)
            )
        })
        .collect()
}

// `band` names the unsure band in force in the header; `/gate` leaves it out.
fn calibration_lines(cal: &Calibration, band: Option<(f32, f32)>) -> Vec<String> {
    let header = match band {
        Some((low, high)) => format!("calibration (answers with a known outcome; unsure band {low:.2}-{high:.2})"),
        None => "calibration (answers with a known outcome)".to_string(),
    };
    let mut lines = vec![
        header,
        "  bucket     answers  accuracy".to_string(),
    ];
    for (i, (n, agree)) in cal.buckets.iter().enumerate() {
        let accuracy = if *n == 0 {
            "-".to_string()
        } else {
            format!("{:.0}%", f64::from(*agree) * 100.0 / f64::from(*n))
        };
        let label = if i == 9 {
            "0.9-1.0".to_string()
        } else {
            format!("0.{i}-0.{}", i + 1)
        };
        lines.push(format!("  {label:<9}{n:>9}  {accuracy:>8}"));
    }
    lines.push(format!(
        "unknown   {} answers in the abstain band (not counted)",
        cal.unknown
    ));
    lines
}

fn per_use_lines(stats: &[data::UseStats]) -> Vec<String> {
    let mut lines = vec![
        "per-use answers (accuracy where an outcome settles the answer)".into(),
        "  use  questions  unknown  0.0-0.1  0.1-0.2  0.2-0.3  0.3-0.4  0.4-0.5  0.5-0.6  0.6-0.7  0.7-0.8  0.8-0.9  0.9-1.0".into(),
    ];
    for stat in stats {
        let accuracy = stat
            .calibration
            .buckets
            .iter()
            .map(|(n, agree)| {
                let cell = if *n == 0 {
                    "-".into()
                } else {
                    format!("{:.0}%", f64::from(*agree) * 100.0 / f64::from(*n))
                };
                format!("{cell:>7}")
            })
            .collect::<Vec<_>>()
            .join("  ");
        let unknown = format!(
            "{:.0}%",
            f64::from(stat.unknown) * 100.0 / f64::from(stat.asked)
        );
        lines.push(format!(
            "  {:>3}  {:>9}  {unknown:>7}  {accuracy}",
            stat.use_no, stat.asked
        ));
    }
    lines
}

fn routing_lines(found: Option<data::Roles>) -> Vec<String> {
    let roles = found.unwrap_or_default();
    if roles.is_empty() {
        return vec!["routing   no data yet".into()];
    }
    let width = roles.keys().map(|r| r.chars().count()).max().unwrap_or(0);
    roles
        .iter()
        .enumerate()
        .map(|(i, (role, buckets))| {
            let cells: Vec<String> = buckets
                .iter()
                .zip(data::DIFFICULTY)
                .filter(|((tasks, _), _)| *tasks > 0)
                .map(|((tasks, ok), label)| {
                    format!(
                        "{label}: {tasks} tasks {:.0}% ok",
                        f64::from(*ok) * 100.0 / f64::from(*tasks)
                    )
                })
                .collect();
            format!(
                "{}{role:<width$}  difficulty {}",
                if i == 0 { "routing   " } else { "          " },
                cells.join("   ")
            )
        })
        .collect()
}

/// Every stored field of one decision.
fn detail_lines(d: &DecisionRow) -> Vec<String> {
    let mut lines = vec![
        format!("decision  {}", d.id),
        format!(
            "task      {}   {}   attempt {}   turn {}   session {}",
            d.task_id.as_deref().unwrap_or("-"),
            d.phase,
            d.attempt,
            d.turn,
            d.session_id
        ),
        format!("verdict   {} {:.2}  {}", d.verdict, d.weight, d.behaviour),
        format!(
            "when      {}   latency {}",
            format_time(d.created_at),
            d.latency_ms.map_or("-".into(), |ms| format!("{ms} ms"))
        ),
    ];
    for (title, json) in [("hard", &d.hard), ("soft", &d.soft)] {
        match serde_json::from_str::<Vec<CheckOutcome>>(json) {
            Ok(checks) => lines.extend(checks.iter().map(|c| {
                format!(
                    "{title:<10}{}{}  {}{}  {}",
                    c.name,
                    c.task.as_ref().map_or(String::new(), |t| format!(" [{t}]")),
                    if c.passed { "pass" } else { "fail" },
                    c.score.map_or(String::new(), |s| format!(" {s:.2}")),
                    c.detail
                )
            })),
            Err(_) => lines.push(format!("{title:<10}{json}")),
        }
    }
    match serde_json::from_str::<Vec<Missing>>(&d.missing) {
        Ok(items) => lines.extend(
            items
                .iter()
                .map(|m| format!("missing   {}: {}", m.check, m.detail)),
        ),
        Err(_) => lines.push(format!("missing   {}", d.missing)),
    }
    match serde_json::from_str::<Vec<Conflict>>(&d.conflicts) {
        Ok(items) => lines.extend(
            items
                .iter()
                .map(|c| format!("conflict  {} {:?}: {}", c.memory_id, c.severity, c.summary)),
        ),
        Err(_) => lines.push(format!("conflict  {}", d.conflicts)),
    }
    lines.push(format!("refs      {}", d.evidence_refs));
    if let Some(evidence) = &d.evidence {
        lines.push(format!("evidence  {evidence}"));
    }
    lines.push(match &d.outcome {
        Some(outcome) => format!(
            "outcome   {outcome}{}   {}",
            d.outcome_notes
                .as_ref()
                .map_or(String::new(), |n| format!(" ({n})")),
            d.outcome_at.map_or(String::new(), format_time)
        ),
        None => "outcome   none yet".into(),
    });
    lines
}
