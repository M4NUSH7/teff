use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use teff_core::bench_arms::{
    Arm, Component, checklist, parse_arms, render_arm_table, render_checklist,
};
use teff_core::bench_live::{LiveRow, live_with, render_plan, write_results};
use teff_core::bench_record::{Outcome, Reason};
use teff_core::bench_resume::{self, Manifest, RowRecord};
use teff_core::config::Workflow;
use teff_core::engine::DirectPipeline;
use teff_core::session::{BuilderFn, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_provider::StreamEvent;
use teff_store::TeffHome;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
const NEW_FIELDS: [&str; 11] = [
    "reasoning",
    "model_calls",
    "tool_calls",
    "narration_chars",
    "stripped_chars",
    "continued",
    "duplicate_reads",
    "failed_edits",
    "cut_replies",
    "cache_misses",
    "prefix_changes",
];

// The two new arms are looked up by id so this file builds before the arms exist.
fn new_arm(id: &str) -> Arm {
    id.parse::<Arm>().unwrap_or_else(|e| panic!("{e}"))
}

#[test]
fn arm_tables_preserve_defaults_and_round_trip_all_ids() {
    let expected = [
        Arm::Baseline,
        Arm::NoCompression,
        Arm::KeepNarration,
        Arm::NoNarrationBudget,
        Arm::NoOutputCaps,
        Arm::TightCaps,
        Arm::OutputOff,
        Arm::EffortLow,
        Arm::JudgeOff,
        Arm::JudgeRemote,
        new_arm("savers-off"),
        new_arm("code-off"),
    ];
    assert_eq!(Arm::EVERY[..], expected[..]);
    assert_eq!(Arm::ALL, expected[..2]);
    assert_eq!(
        Arm::OUTPUT,
        [
            Arm::Baseline,
            Arm::KeepNarration,
            Arm::NoNarrationBudget,
            Arm::NoOutputCaps,
            Arm::TightCaps,
            Arm::OutputOff,
            Arm::EffortLow
        ]
    );
    assert_eq!(
        Arm::EVERY
            .map(Arm::id)
            .into_iter()
            .collect::<BTreeSet<_>>()
            .len(),
        12
    );
    for arm in Arm::EVERY {
        assert_eq!(arm.id().parse::<Arm>().unwrap(), arm);
        assert!(!arm.describe().is_empty());
    }
    let error = "unknown".parse::<Arm>().unwrap_err();
    for arm in Arm::EVERY {
        assert!(error.contains(arm.id()));
    }
    let legacy: teff_core::bench_live::Arm = Arm::Baseline;
    assert_eq!(legacy, Arm::ALL[0]);
}

fn changes(before: &Value, after: &Value, path: &str) -> BTreeMap<String, Value> {
    if let (Some(a), Some(b)) = (before.as_object(), after.as_object()) {
        a.keys()
            .chain(b.keys())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .flat_map(|key| changes(&before[key], &after[key], &format!("{path}/{key}")))
            .collect()
    } else if before != after {
        BTreeMap::from([(path.into(), after.clone())])
    } else {
        BTreeMap::new()
    }
}

fn expected_patch(arm: Arm) -> Vec<(&'static str, Value)> {
    match arm {
        Arm::KeepNarration => vec![("/output/narration", json!("keep"))],
        Arm::NoNarrationBudget => vec![("/output/narration_chars", json!(0))],
        Arm::NoOutputCaps => vec![
            ("/output/max_output/orchestrator", json!(0)),
            ("/output/max_output/implementor", json!(0)),
            ("/output/max_output/worker", json!(0)),
            ("/output/max_output/reviewer", json!(0)),
            ("/output/max_output/utility", json!(0)),
            ("/output/continue_max", json!(0)),
        ],
        Arm::TightCaps => vec![
            ("/output/max_output/orchestrator", json!(2048)),
            ("/output/max_output/implementor", json!(2048)),
            ("/output/max_output/worker", json!(2048)),
            ("/output/max_output/reviewer", json!(1024)),
            ("/output/max_output/utility", json!(512)),
        ],
        Arm::OutputOff => [
            expected_patch(Arm::KeepNarration),
            expected_patch(Arm::NoNarrationBudget),
            expected_patch(Arm::NoOutputCaps),
        ]
        .concat(),
        Arm::EffortLow => vec![
            ("/effort/orchestrator", json!("low")),
            ("/effort/implementor", json!("low")),
            ("/effort/worker", json!("low")),
            ("/effort/reviewer", json!("low")),
            ("/effort/utility", json!("low")),
        ],
        _ => vec![],
    }
}

#[test]
fn patches_change_exactly_the_contract_fields_and_values() {
    let mut custom = serde_json::to_value(Workflow::default()).unwrap();
    for role in [
        "orchestrator",
        "implementor",
        "worker",
        "reviewer",
        "utility",
    ] {
        custom["effort"][role] = json!("high");
        custom["output"]["max_output"][role] = json!(12345);
    }
    custom["output"]["continue_max"] = json!(9);
    for initial in [Workflow::default(), serde_json::from_value(custom).unwrap()] {
        for arm in Arm::EVERY {
            let before = serde_json::to_value(&initial).unwrap();
            let mut wf = initial.clone();
            arm.patch(&mut wf);
            let after = serde_json::to_value(&wf).unwrap();
            let expected: BTreeMap<_, _> = expected_patch(arm)
                .into_iter()
                .filter(|(path, value)| before.pointer(path) != Some(value))
                .map(|(path, value)| (path.to_string(), value))
                .collect();
            assert_eq!(changes(&before, &after, ""), expected, "{arm:?}");
        }
        let mut combined = initial.clone();
        Arm::KeepNarration.patch(&mut combined);
        Arm::NoNarrationBudget.patch(&mut combined);
        Arm::NoOutputCaps.patch(&mut combined);
        let mut off = initial;
        Arm::OutputOff.patch(&mut off);
        assert_eq!(
            serde_json::to_value(combined).unwrap(),
            serde_json::to_value(off).unwrap()
        );
    }
}

#[test]
fn switches_only_disable_the_original_target() {
    for arm in Arm::EVERY {
        assert_eq!(arm.compression(), arm != Arm::NoCompression && arm.id() != "savers-off");
    }
}

#[test]
fn checklist_covers_eight_components_and_each_nonbaseline_arm_once() {
    let expected = [
        (Component::Prompt, vec![Arm::EffortLow]),
        (
            Component::Guardrails,
            vec![
                Arm::KeepNarration,
                Arm::NoNarrationBudget,
                Arm::NoOutputCaps,
                Arm::TightCaps,
                Arm::OutputOff,
                Arm::JudgeOff,
                Arm::JudgeRemote,
            ],
        ),
        (Component::Memory, vec![]),
        (
            Component::ToolGuidance,
            vec![Arm::NoCompression, new_arm("savers-off"), new_arm("code-off")],
        ),
        (Component::Subagents, vec![]),
        (Component::Skills, vec![]),
        (Component::Scripts, vec![]),
        (Component::Plugins, vec![]),
    ];
    let rows = checklist();
    assert_eq!(rows.len(), 8);
    let mut assigned = Vec::new();
    for (row, (component, arms)) in rows.iter().zip(expected) {
        assert_eq!(row.component, component);
        assert_eq!(row.arms, arms);
        assert!(!row.note.trim().is_empty());
        for arm in &row.arms {
            assert_eq!(arm.component(), Some(component));
            assert!(!assigned.contains(arm));
            assigned.push(*arm);
        }
    }
    assert_eq!(assigned.len(), 11);
    assert_eq!(Arm::Baseline.component(), None);
    for arm in Arm::EVERY.into_iter().skip(1) {
        assert!(assigned.contains(&arm));
    }
    for text in [render_checklist(), render_arm_table()] {
        for row in &rows {
            assert!(text.contains(row.component.name()));
        }
        for arm in Arm::EVERY {
            assert!(text.contains(arm.id()));
        }
    }
}

fn names(values: &[&str]) -> Vec<String> {
    values.iter().map(|s| s.to_string()).collect()
}

#[test]
fn parse_groups_in_order_without_duplicating_the_reference() {
    assert_eq!(parse_arms(&names(&["output"])).unwrap(), Arm::OUTPUT);
    assert_eq!(
        parse_arms(&names(&["baseline", "output"])).unwrap(),
        Arm::OUTPUT
    );
    assert_eq!(
        parse_arms(&names(&["no-compression", "output"])).unwrap(),
        [vec![Arm::NoCompression], Arm::OUTPUT.to_vec()].concat()
    );
    assert!(parse_arms(&names(&["baseline", "baseline"])).is_err());
    assert!(parse_arms(&names(&["keep-narration", "keep-narration"])).is_err());
    assert!(parse_arms(&names(&["output", "output"])).is_err());
    assert!(parse_arms(&names(&["unknown"])).is_err());
    assert!(parse_arms(&[]).unwrap().is_empty());
}


fn priced(mut events: Vec<StreamEvent>) -> Vec<StreamEvent> {
    for event in &mut events {
        if let StreamEvent::Usage(usage) = event {
            usage.cost_usd = Some(0.01);
        }
    }
    events
}

fn tiny_fixture(temp: &Path) -> (PathBuf, PathBuf) {
    let tasks = temp.join("tasks");
    let project = temp.join("projects/tiny");
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("value.txt"), "keep this fixture\n").unwrap();
    std::fs::write(tasks.join("tiny.toml"), "name = 'tiny'\nproject = 'tiny'\nprompt = 'Read value.txt and answer without edits.'\ncheck = 'echo checked'\n").unwrap();
    (tasks, temp.join("results/measured.md"))
}

fn no_projects_left(home: &TeffHome) {
    let library = teff_store::Library::open(home).unwrap();
    assert!(library.list().unwrap().is_empty());
    let left: Vec<_> = std::fs::read_dir(home.library())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("teff-live"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[tokio::test]
async fn scripted_output_arms_measure_turn_facts_without_changing_the_verdict() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path());
    let home = TeffHome::at(temp.path().join("home"));
    let arms = [
        Arm::Baseline,
        Arm::KeepNarration,
        Arm::OutputOff,
        Arm::EffortLow,
    ];
    let rows = tokio::time::timeout(
        Duration::from_secs(120),
        live_with(&tasks, 1, true, &out, &arms, |root| {
            let mut p = prepare_in(home.clone(), root)?;
            p.settings.workflow.roles.default = vec!["scripted/scripted-1".parse().unwrap()];
            p.settings.config.providers.insert("scripted".into(), teff_provider::ProviderSettings {
                base_url: Some("http://127.0.0.1:1".into()), format: Some(teff_provider::WireFormat::ChatCompletions),
                models: BTreeMap::from([("scripted-1".into(), teff_provider::ModelSettings {
                    price: Some(teff_provider::Price { input: 1.0, output: 2.0, cache_read: None, cache_write: None }), ..Default::default()
                })]), ..Default::default()
            });
            let script = Arc::new(ScriptedProvider::new(vec![
                priced(tool_reply(
                    "I will read the file.",
                    &[("read-1", "read", json!({"path":"value.txt"}))],
                )),
                priced(text_reply("The fixture is unchanged.")),
            ]));
            let builder: BuilderFn = Box::new(move |b| {
                b.models(Arc::new(StaticModels::new(script)));
                b.pipeline(Arc::new(DirectPipeline));
            });
            Ok((p, Some(builder)))
        }),
    )
    .await
    .expect("bounded benchmark")
    .unwrap();
    assert_eq!(rows.len(), arms.len());
    for (row, arm) in rows.iter().zip(arms) {
        assert_eq!(row.arm, arm);
        assert_eq!(row.outcome, Outcome::Passed, "{:?}", row.failure);
        assert!(row.success);
        assert_eq!(row.narration_chars, 21);
        assert_eq!(
            row.stripped_chars,
            if matches!(arm, Arm::KeepNarration | Arm::OutputOff) {
                0
            } else {
                21
            }
        );
        assert_eq!(
            (row.model_calls, row.tool_calls, row.prefix_changes),
            (2, 1, 0)
        );
        assert_eq!(row.reasoning, 4);
        assert_eq!(
            (
                row.continued,
                row.cut_replies,
                row.duplicate_reads,
                row.failed_edits
            ),
            (0, 0, 0, 0)
        );
    }
    no_projects_left(&home);
    let plan = render_plan("ts1-fixture", &["tiny".into()], &arms, 1, None);
    for arm in arms {
        assert!(plan.contains(&format!("{}: {}", arm.name(), arm.describe())));
    }
}

fn populated_row(arm: Arm) -> LiveRow {
    let mut row = LiveRow::empty("tiny", arm, 1, 1.0);
    row.success = true;
    row.outcome = Outcome::Passed;
    row.output = 10;
    row.reasoning = 11;
    row.narration_chars = 12;
    row.stripped_chars = 13;
    row.continued = 14;
    row.cut_replies = 15;
    row.model_calls = 16;
    row.tool_calls = 17;
    row.cache_misses = 18;
    row.prefix_changes = 19;
    row.duplicate_reads = 20;
    row.failed_edits = 21;
    row
}

#[test]
fn report_orders_every_arm_and_excludes_unscored_efficiency() {
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("report.md");
    let mut rows: Vec<_> = Arm::EVERY.into_iter().rev().map(populated_row).collect();
    rows.iter_mut()
        .find(|r| r.arm == Arm::KeepNarration)
        .unwrap()
        .output = 30;
    let mut unscored = populated_row(Arm::NoCompression);
    unscored.run = 2;
    unscored.success = false;
    unscored.outcome = Outcome::Unscored(Reason::TurnTimeout);
    rows.push(unscored);
    write_results(&out, "fixture", &rows).unwrap();
    let report = std::fs::read_to_string(&out).unwrap();
    let (_, after_totals) = report.split_once("Arm totals\n").unwrap();
    let totals_end = ["Cost per solved task", "Output efficiency (scored runs)\n"]
        .iter()
        .filter_map(|heading| after_totals.find(heading))
        .min()
        .unwrap();
    let totals = &after_totals[..totals_end];
    let (_, after_efficiency) = after_totals
        .split_once("Output efficiency (scored runs)\n")
        .unwrap();
    let (efficiency, _) = after_efficiency.split_once("Scripted per use").unwrap();
    let totals_order: Vec<_> = totals
        .lines()
        .filter(|l| l.starts_with("| ") && !l.starts_with("| Arm |"))
        .map(|l| l.split('|').nth(1).unwrap().trim())
        .collect();
    assert_eq!(totals_order, Arm::EVERY.map(Arm::name));
    for arm in Arm::EVERY {
        let output = if arm == Arm::KeepNarration { 30 } else { 10 };
        assert!(efficiency.contains(&format!(
            "| {} | {output} | 11 | 12 | 13 | 14 | 15 | 16 | 17 | 18 | 19 | 20 | 21 |",
            arm.name()
        )));
    }
    assert!(efficiency.contains("| Arm | Output | Reasoning | Narration chars | Stripped chars | Continued | Cut replies | Model calls | Tool calls | Cache misses | Prefix changes | Duplicate reads | Failed edits |"));
    let (_, deltas) = report.split_once("Deltas against Baseline").unwrap();
    assert!(deltas.contains("| Arm | Pairs | Excluded pairs | Token delta | Output token delta | Tokens per session delta | Cost delta USD | Success delta (percentage points) |"));
    let delta_order: Vec<_> = deltas
        .lines()
        .filter(|l| l.starts_with("| ") && !l.starts_with("| Arm |"))
        .map(|l| l.split('|').nth(1).unwrap().trim())
        .collect();
    assert_eq!(
        delta_order,
        Arm::EVERY
            .into_iter()
            .skip(1)
            .map(Arm::name)
            .collect::<Vec<_>>()
    );
    assert!(deltas.contains("| KeepNarration | 1 | 0 | +20 | +20 | +20.00 | +0.000000 | +0.00 |"));
    assert!(deltas.contains("Arms that change configuration (keep-narration,"));
    write_results(&out, "fixture", &rows[..1]).unwrap();
    let sparse = std::fs::read_to_string(&out).unwrap();
    let (_, deltas) = sparse.split_once("Deltas against Baseline").unwrap();
    assert!(deltas.contains("| CodeOff | 0 | 0 | n/a | n/a | n/a | n/a | n/a |"));
    assert!(!deltas.contains("| NoCompression |"));
}

#[test]
fn new_counters_round_trip_and_old_records_load_with_zeroes() {
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("report.md");
    for arm in Arm::EVERY {
        let row = populated_row(arm);
        let record = RowRecord::from(&row);
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(value["arm"], arm.id());
        for field in NEW_FIELDS {
            assert!(value[field].as_u64().unwrap() > 0);
        }
        let restored: RowRecord = serde_json::from_value(value).unwrap();
        assert_eq!(
            serde_json::to_value(LiveRow::from(restored)).unwrap(),
            serde_json::to_value(&row).unwrap()
        );
        let manifest = Manifest {
            format: 1,
            task_set: "ts1-fixture".into(),
            tasks: vec!["tiny".into()],
            arms: vec![arm],
            runs: 1,
            models: "fixture".into(),
            metadata: "fixture".into(),
            rows: vec![record],
        };
        let mut old = serde_json::to_value(&manifest).unwrap();
        for field in NEW_FIELDS {
            old["rows"][0].as_object_mut().unwrap().remove(field);
        }
        std::fs::write(
            bench_resume::record_path(&out),
            serde_json::to_vec(&old).unwrap(),
        )
        .unwrap();
        let loaded = bench_resume::load(&out).unwrap();
        assert_eq!(loaded.arms, [arm]);
        let restored: LiveRow = loaded.rows.into_iter().next().unwrap().into();
        let value = serde_json::to_value(&restored).unwrap();
        for field in NEW_FIELDS {
            assert_eq!(value[field], 0, "{field}");
        }
        assert_eq!(restored.outcome, Outcome::Passed);
        assert_eq!(restored.output, row.output);
    }
}
