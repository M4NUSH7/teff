use futures_util::future::BoxFuture;
use teff_store::{Db, StoreError};

use super::{Command, CommandSpec, complain, menu_key, menu_row, open_menu};
use crate::config::Settings;
use crate::engine::CommandCx;
use crate::lifecycle::{
    LifecycleError,
    budget::{self, SpendScope},
};
use crate::models::Models;
use crate::output::role_max_output;
use crate::protocol::{Menu, MenuRow, Role, SessionId};
use crate::stats::role_name;
use crate::trace::state::{ChangeKind, prefix_changes, turn_states};

#[derive(Debug, PartialEq, Eq)]
pub struct BudgetReport {
    pub sections: Vec<Section>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Section {
    pub title: &'static str,
    pub rows: Vec<Row>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Row {
    pub item: String,
    pub value: String,
    pub note: String,
}

fn row(item: &str, value: impl Into<String>) -> Row {
    Row {
        item: item.into(),
        value: value.into(),
        note: String::new(),
    }
}

pub(super) fn money(amount: f64) -> String {
    if amount != 0.0 && amount.abs() < 0.01 {
        format!("${amount:.4}")
    } else {
        format!("${amount:.2}")
    }
}

fn percent(part: i64, total: i64) -> String {
    let value = if total == 0 {
        0.0
    } else {
        100.0 * part as f64 / total as f64
    };
    format!("{}%", value.round() as i64)
}

fn store_error(error: LifecycleError) -> StoreError {
    match error {
        LifecycleError::Store(error) => error,
        other => StoreError::Invalid(other.to_string()),
    }
}

// [SOT:budget:panel] Read session spend, output, narration, cache and prefix health without changing limits.
pub fn report(
    db: &Db,
    session: &SessionId,
    settings: &Settings,
    models: &dyn Models,
) -> Result<BudgetReport, StoreError> {
    let state = budget::state(db, session, settings).map_err(store_error)?;
    let all = budget::spent_usd(db, SpendScope::All).map_err(store_error)?;
    let spent = money(state.spent_usd);
    let mut sections = vec![Section {
        title: "Spend",
        rows: vec![
            row(
                "session",
                match state.limit_usd {
                    Some(limit) => format!("{spent} of {}", money(limit)),
                    None => format!("{spent}, no limit"),
                },
            ),
            row("state", if state.paused { "paused" } else { "running" }),
            row("all projects", money(all)),
        ],
    }];
    let off = crate::engine::harness_off(&settings.config.harness);
    if !off.is_empty() {
        sections[0].rows.push(row("controls off", off.join(", ")));
    }
    if state.unpriced_calls > 0 {
        sections[0].rows.push(row(
            "unpriced",
            format!("{} calls unpriced, not counted", state.unpriced_calls),
        ));
    }
    let roles = [
        Role::Orchestrator,
        Role::Implementor,
        Role::Worker,
        Role::Reviewer,
        Role::Utility,
    ];
    let (output, narration, cache, misses) = db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT COALESCE(role, (SELECT role FROM sessions WHERE id=?1), 'orchestrator'),
                    COUNT(*), COALESCE(SUM(output),0), COALESCE(SUM(reasoning),0)
             FROM usage_log WHERE session_id=?1 GROUP BY 1 ORDER BY 1",
        )?;
        let output = stmt.query_map([&session.0], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?))
        })?.collect::<Result<Vec<_>, _>>()?;
        let narration: [i64; 4] = c.query_row(
            "SELECT COALESCE(SUM(json_extract(detail,'$.narration_chars')),0),
                    COALESCE(SUM(json_extract(detail,'$.finding_chars')),0),
                    COALESCE(SUM(json_extract(detail,'$.stripped_chars')),0),
                    COALESCE(SUM(json_extract(detail,'$.continued')),0)
             FROM turn_facts WHERE session_id=?1 AND kind='turn'",
            [&session.0], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]),
        )?;
        let cache: [i64; 4] = c.query_row(
            "SELECT COUNT(*), COALESCE(SUM(input),0), COALESCE(SUM(cache_read),0),
                    COALESCE(SUM(cache_write),0) FROM usage_log WHERE session_id=?1",
            [&session.0], |r| Ok([r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?]),
        )?;
        let mut stmt = c.prepare(
            "SELECT cache_miss, COUNT(*) FROM usage_log
             WHERE session_id=?1 AND cache_miss IS NOT NULL GROUP BY cache_miss ORDER BY cache_miss",
        )?;
        let misses = stmt.query_map([&session.0], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok((output, narration, cache, misses))
    })?;
    let output_rows = output
        .into_iter()
        .map(|(name, calls, output, reasoning)| {
            let role = roles.iter().copied().find(|role| role_name(*role) == name);
            let (cap, effort) = match role {
                Some(role) => (
                    role_max_output(&settings.workflow.output, role, None)
                        .map(|cap| format!("cap {cap}"))
                        .unwrap_or_else(|| "catalogue max".into()),
                    models
                        .effort(role)
                        .map(|effort| effort.as_str().to_string())
                        .unwrap_or_else(|| "--".into()),
                ),
                None => ("cap --".into(), "--".into()),
            };
            Row {
                item: name,
                value: format!("{calls} calls, {output} out, {reasoning} reasoning tokens"),
                note: format!("{cap}; effort {effort}"),
            }
        })
        .collect::<Vec<_>>();
    if !output_rows.is_empty() {
        sections.push(Section {
            title: "Output by role",
            rows: output_rows,
        });
    }
    let [narration, finding, stripped, continued] = narration;
    let total = narration + finding;
    sections.push(Section {
        title: "Narration",
        rows: vec![
            row(
                "text between tool calls",
                format!(
                    "{narration} of {total} characters ({})",
                    percent(narration, total)
                ),
            ),
            row("dropped from history", stripped.to_string()),
            row("continues", continued.to_string()),
            row(
                "strip",
                if settings.workflow.output.narration == "strip" {
                    "on"
                } else {
                    "off"
                },
            ),
        ],
    });
    if cache[0] > 0 {
        let mut rows = vec![row(
            "hit",
            percent(cache[2], cache[1] + cache[2] + cache[3]),
        )];
        rows.extend(
            misses
                .into_iter()
                .map(|(reason, count)| row(&reason, count.to_string())),
        );
        sections.push(Section {
            title: "Cache",
            rows,
        });
    }
    let changes = prefix_changes(&turn_states(db, session)?);
    let mut rows = vec![row("changes", changes.len().to_string())];
    rows.extend(
        changes
            .iter()
            .skip(changes.len().saturating_sub(5))
            .map(|change| {
                row(
                    &format!("turn {}", change.turn),
                    match change.kind {
                        ChangeKind::Prefix => "prefix",
                        ChangeKind::Tools => "tools",
                        ChangeKind::Both => "both",
                    },
                )
            }),
    );
    sections.push(Section {
        title: "Prefix",
        rows,
    });
    Ok(BudgetReport { sections })
}

/// The cells a report row shows: the session splits into what was spent and the limit of a run
/// (`no limit` when there is none), and the controls that are off are named in words.
fn shown(row: &Row) -> Vec<[String; 3]> {
    match row.item.as_str() {
        "session" => {
            let (spent, limit) = match row.value.split_once(" of ") {
                Some((spent, limit)) => (spent, limit),
                None => (row.value.strip_suffix(", no limit").unwrap_or(&row.value), "no limit"),
            };
            let limit = if limit == "$0.00" { "no limit" } else { limit };
            vec![
                ["spent this session".into(), spent.into(), String::new()],
                ["budget of a run".into(), limit.into(), String::new()],
            ]
        }
        "controls off" => {
            let names: Vec<String> =
                row.value.split(", ").map(|n| super::harness_cmd::row_label(&format!("harness.{n}"))).collect();
            vec![[row.item.clone(), names.join(", "), row.note.clone()]]
        }
        _ => vec![[row.item.clone(), row.value.clone(), row.note.clone()]],
    }
}

pub fn menu_rows(report: &BudgetReport) -> Vec<MenuRow> {
    let mut rows = Vec::new();
    for (section_index, section) in report.sections.iter().enumerate() {
        if section.rows.is_empty() {
            continue;
        }
        let mut title = menu_row(
            &format!("section-{section_index}"),
            vec![section.title.into(), String::new(), String::new()],
        );
        title.dim = true;
        rows.push(title);
        let shown_rows = section.rows.iter().flat_map(shown);
        rows.extend(
            shown_rows
                .enumerate()
                .map(|(index, cells)| menu_row(&format!("{section_index}-{index}"), cells.into())),
        );
    }
    rows
}

pub struct BudgetCommand {
    spec: CommandSpec,
}

impl Default for BudgetCommand {
    fn default() -> Self {
        Self {
            spec: CommandSpec::new(
                "budget",
                "Show spend, output caps and cache health",
                "/budget",
            ),
        }
    }
}

impl Command for BudgetCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // The panel shows the session's live controls, not the start-up ones.
            let mut settings = (**cx.settings()).clone();
            settings.config.harness = cx.shared().harness.get();
            match report(cx.db(), cx.session(), &settings, cx.models().as_ref()) {
                Ok(report) => open_menu(
                    cx,
                    "budget",
                    Menu {
                        menu: "budget".into(),
                        title: "budget".into(),
                        columns: ["ITEM", "VALUE", "NOTE"].map(String::from).to_vec(),
                        rows: menu_rows(&report),
                        keys: vec![menu_key("esc", "close")],
                        footer: Some("read-only; limits are set in workflow.json".into()),
                        selected: None,
                        ..Menu::default()
                    },
                ),
                Err(error) => complain(cx, &format!("cannot read the budget: {error}")),
            }
        })
    }
}
