//! The tool schema size and the first-turn payload of a live bench run.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use teff_core::bench_live::{Arm, LiveOptions, LiveRow, live_options};
use teff_core::bench_payload::{first_turn, from_report, render};
use teff_core::bench_record::Outcome;
use teff_core::bench_resume::RowRecord;
use teff_core::engine::DirectPipeline;
use teff_core::protocol::{ContextCategory, ContextReport, ContextRow};
use teff_core::session::{BuilderFn, Prepared, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_provider::{ModelSettings, Price, ProviderSettings, StreamEvent, WireFormat};
use teff_store::TeffHome;

/// A scored passing row with the payload figures; built through a stored record so this file
/// compiles before `LiveRow` has the fields.
fn row(task: &str, arm: Arm, run: u32, figures: [u64; 3]) -> LiveRow {
    let mut value = serde_json::to_value(RowRecord::from(&LiveRow::empty(task, arm, run, 1.0))).unwrap();
    value["success"] = json!(true);
    value["outcome"] = serde_json::to_value(Outcome::Passed).unwrap();
    for (name, figure) in ["tool_schema_tokens", "prefix_tokens", "first_turn_tokens"].into_iter().zip(figures) {
        value[name] = json!(figure);
    }
    LiveRow::from(serde_json::from_value::<RowRecord>(value).unwrap())
}

fn cells(line: &str) -> Vec<&str> {
    line.split('|').map(str::trim).collect()
}

#[test]
fn from_report_takes_the_tools_row_and_the_prefix() {
    let rows = [(ContextCategory::System, 700), (ContextCategory::Tools, 1800), (ContextCategory::Messages, 30)]
        .into_iter()
        .map(|(category, tokens)| ContextRow { category, tokens, note: None })
        .collect();
    let report = ContextReport { model: "m".into(), window: 100_000, used: 2530, rows, cached_prefix: 0, prefix: 4200, compact_at: 0.8 };
    assert_eq!(from_report(&report), (1800, 4200));
}

#[test]
fn first_turn_is_the_oldest_call() {
    assert_eq!(first_turn(&[(30, 900), (10, 500), (20, 700)]), 500);
    assert_eq!(first_turn(&[]), 0);
}

#[test]
fn render_is_empty_without_payload_data() {
    let rows = [row("tiny", Arm::Baseline, 1, [0, 0, 0]), row("tiny", Arm::Baseline, 2, [900, 0, 0])];
    assert_eq!(render(&rows), "");
    assert_eq!(render(&[]), "");
}

#[test]
fn render_lists_each_run_and_the_arm_median() {
    let rows: Vec<LiveRow> = [1000, 2000, 3000]
        .into_iter()
        .enumerate()
        .map(|(i, tools)| row("tiny", Arm::Baseline, i as u32 + 1, [tools, 4000 + tools, 7000 + tools]))
        .collect();
    let text = render(&rows);
    assert!(text.contains("Tool schema and first-turn payload"), "{text}");
    assert!(text.contains("| Task | Arm | Run | Tool schema tokens | Prefix tokens | First-turn tokens |"), "{text}");
    assert!(text.contains("| Arm | Tool schema tokens (median) | Prefix tokens (median) | First-turn tokens (median) | Budget |"), "{text}");
    let runs: Vec<Vec<&str>> = text.lines().filter(|l| l.starts_with("| tiny |")).map(cells).collect();
    assert_eq!(runs.len(), 3, "{text}");
    for (at, (run, tools)) in runs.iter().zip([1000_u64, 2000, 3000]).enumerate() {
        let want = [(at + 1).to_string(), tools.to_string(), (4000 + tools).to_string(), (7000 + tools).to_string()];
        assert_eq!(run[3..7], want, "{run:?}");
    }
    let median: Vec<&str> = text.lines().filter(|l| l.starts_with("| Baseline |")).collect();
    assert_eq!(median.len(), 1, "{text}");
    let row = cells(median[0]);
    let figure = |at: usize| row[at].parse::<f64>().unwrap_or_else(|_| panic!("{:?} is no number", row[at]));
    assert_eq!((figure(2), figure(3), figure(4)), (2000.0, 6000.0, 9000.0), "{median:?}");
    assert_eq!(row[5], "ok");
}

#[test]
fn an_arm_over_the_budget_is_marked() {
    let budget_cell = |median: u64| {
        let rows: Vec<LiveRow> = (1..=3).map(|run| row("tiny", Arm::Baseline, run, [median, median + 1000, 9000])).collect();
        let text = render(&rows);
        let line = text.lines().find(|l| l.starts_with("| Baseline |")).unwrap_or_else(|| panic!("no arm row in:\n{text}")).to_string();
        cells(&line)[5].to_string()
    };
    assert_eq!(budget_cell(7000), "over budget (6000)");
    assert_eq!(budget_cell(6000), "ok");
}

#[test]
fn an_old_record_loads_with_zero_payload() {
    let mut value = serde_json::to_value(RowRecord::from(&LiveRow::empty("tiny", Arm::Baseline, 1, 1.0))).unwrap();
    for name in ["tool_schema_tokens", "prefix_tokens", "first_turn_tokens"] {
        value.as_object_mut().unwrap().remove(name);
    }
    let record: RowRecord = serde_json::from_value(value).unwrap();
    let stored = serde_json::to_value(&record).unwrap();
    let live = serde_json::to_value(LiveRow::from(record)).unwrap();
    for name in ["tool_schema_tokens", "prefix_tokens", "first_turn_tokens"] {
        assert_eq!(stored[name], json!(0), "record field {name}");
        assert_eq!(live[name], json!(0), "row field {name}");
    }
}

fn fixture(temp: &Path) -> (PathBuf, PathBuf, TeffHome) {
    let tasks = temp.join("tasks");
    fs::create_dir_all(&tasks).unwrap();
    fs::create_dir_all(temp.join("projects/tiny")).unwrap();
    fs::write(temp.join("projects/tiny/value.txt"), "fixture").unwrap();
    fs::write(tasks.join("tiny.toml"), "name = 'tiny'\nproject = 'tiny'\nprompt = 'Answer PASS.'\ncheck = 'echo checked'\n").unwrap();
    let home = TeffHome::at(temp.join("home"));
    home.ensure().unwrap();
    fs::write(home.config_toml(), "[judge]\nmode = 'auto'\nconsent.google = false\nconsent.jev = false\n").unwrap();
    (tasks, temp.join("results/report.md"), home)
}

fn prepared(home: &TeffHome, root: &Path) -> Prepared {
    let mut p = prepare_in(home.clone(), root).unwrap();
    p.settings.workflow.roles.default = vec!["scripted/scripted-1".parse().unwrap()];
    p.settings.config.providers.insert(
        "scripted".into(),
        ProviderSettings {
            base_url: Some("http://127.0.0.1:1".into()),
            format: Some(WireFormat::ChatCompletions),
            models: BTreeMap::from([(
                "scripted-1".into(),
                ModelSettings { price: Some(Price { input: 0.0, output: 0.0, cache_read: None, cache_write: None }), ..Default::default() },
            )]),
            ..Default::default()
        },
    );
    p
}

fn builder(input: u64) -> BuilderFn {
    let mut events = text_reply("PASS");
    for event in &mut events {
        if let StreamEvent::Usage(usage) = event {
            usage.input = input;
            usage.output = 0;
            usage.cache_read = 0;
            usage.cache_write = 0;
            usage.cost_usd = Some(0.01);
        }
    }
    let script = Arc::new(ScriptedProvider::new(vec![events]));
    Box::new(move |b| {
        b.models(Arc::new(StaticModels::new(script)));
        b.pipeline(Arc::new(DirectPipeline));
    })
}

#[tokio::test]
async fn a_scripted_run_records_the_payload() {
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out, home) = fixture(temp.path());
    let opts = LiveOptions {
        runs: Some(1),
        allow_unpriced: false,
        yes: true,
        out: out.clone(),
        arms: vec![Arm::Baseline],
        max_tasks: None,
        dry_run: false,
        resume: None,
    };
    let rows = tokio::time::timeout(
        Duration::from_secs(120),
        live_options(&tasks, &opts, |root| Ok((prepared(&home, root), Some(builder(400))))),
    )
    .await
    .expect("bounded benchmark")
    .unwrap();
    assert_eq!(rows.len(), 1);
    let value = serde_json::to_value(&rows[0]).unwrap();
    let figure = |name: &str| value[name].as_u64().unwrap_or_else(|| panic!("the row has no {name}: {value}"));
    assert!(figure("tool_schema_tokens") > 0);
    assert!(figure("prefix_tokens") >= figure("tool_schema_tokens"));
    assert_eq!(figure("first_turn_tokens"), 400);
    let report = fs::read_to_string(&out).unwrap();
    assert!(report.contains("Tool schema and first-turn payload"), "{report}");
}
