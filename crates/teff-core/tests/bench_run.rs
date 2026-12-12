use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
use std::time::Duration;

use teff_core::bench_live::{Arm, BenchError, LiveOptions, LiveRow, live_options, render_plan};
use teff_core::bench_record::{Outcome, Reason, task_set_revision};
use teff_core::bench_resume::{self, Manifest, RowRecord};
use teff_core::engine::DirectPipeline;
use teff_core::session::{BuilderFn, Prepared, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply};
use teff_gate::ask::{ScriptedUseCount, Use};
use teff_provider::StreamEvent;
use teff_store::TeffHome;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());


fn priced(mut events: Vec<StreamEvent>) -> Vec<StreamEvent> {
    for event in &mut events {
        if let StreamEvent::Usage(usage) = event { usage.cost_usd = Some(0.01); }
    }
    events
}

fn tiny_fixture(temp: &Path, check: &str) -> (PathBuf, PathBuf) {
    let tasks = temp.join("tasks");
    let project = temp.join("projects/tiny");
    fs::create_dir_all(&tasks).unwrap();
    fs::create_dir_all(&project).unwrap();
    fs::write(project.join("value.txt"), "keep this fixture\n").unwrap();
    fs::write(tasks.join("tiny.toml"), format!("name = 'tiny'\nproject = 'tiny'\nprompt = 'Read value.txt and answer without edits.'\ncheck = '{check}'\n")).unwrap();
    (tasks, temp.join("results/measured.md"))
}

fn no_projects_left(home: &TeffHome) {
    let library = teff_store::Library::open(home).unwrap();
    assert!(library.list().unwrap().is_empty());
    let left: Vec<_> = fs::read_dir(home.library()).unwrap().filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("teff-live")).collect();
    assert!(left.is_empty(), "{left:?}");
}

fn offline(home: &TeffHome, root: &Path) -> Prepared {
    let mut p = prepare_in(home.clone(), root).unwrap();
    p.settings.workflow.roles.default = vec!["scripted/scripted-1".parse().unwrap()];
    p
}

fn scripted(home: &TeffHome, root: &Path) -> Result<(Prepared, Option<BuilderFn>), BenchError> {
    let script = Arc::new(ScriptedProvider::new(vec![priced(text_reply("The fixture is unchanged."))]));
    let builder: BuilderFn = Box::new(move |b| {
        b.models(Arc::new(StaticModels::new(script)));
        b.pipeline(Arc::new(DirectPipeline));
    });
    Ok((offline(home, root), Some(builder)))
}

fn options(out: &Path) -> LiveOptions {
    LiveOptions { runs: Some(1), allow_unpriced: true, yes: true, out: out.to_path_buf(), arms: vec![Arm::Baseline], max_tasks: None, dry_run: false, resume: None }
}

async fn run<F>(tasks: &Path, opts: &LiveOptions, prepare: F) -> Result<Vec<LiveRow>, BenchError>
where F: FnMut(&Path) -> Result<(Prepared, Option<BuilderFn>), BenchError> {
    tokio::time::timeout(Duration::from_secs(120), live_options(tasks, opts, prepare)).await.expect("bounded benchmark")
}

fn snapshot(row: &LiveRow) -> serde_json::Value {
    serde_json::to_value(row).unwrap()
}

fn pending_manifest(out: &Path) -> Manifest {
    let mut m = bench_resume::load(out).unwrap();
    m.rows[0].success = false;
    m.rows[0].outcome = Outcome::Unscored(Reason::TurnTimeout);
    bench_resume::save(&bench_resume::record_path(out), &m).unwrap();
    m
}

#[tokio::test]
async fn dry_run_prepares_once_cleans_up_and_renders_every_triple() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let home = TeffHome::at(temp.path().join("home"));
    let mut opts = options(&out);
    opts.yes = false;
    opts.dry_run = true;
    opts.runs = Some(2);
    opts.arms = Arm::ALL.to_vec();
    let opened = Arc::new(AtomicUsize::new(0));
    let mut copies = Vec::new();
    let rows = run(&tasks, &opts, |root| {
        copies.push(root.to_path_buf());
        let opened = opened.clone();
        let builder: BuilderFn = Box::new(move |_| { opened.fetch_add(1, Ordering::SeqCst); });
        Ok((offline(&home, root), Some(builder)))
    }).await.unwrap();
    assert!(rows.is_empty());
    assert_eq!(copies.len(), 1);
    assert!(!copies[0].exists());
    assert_eq!(opened.load(Ordering::SeqCst), 0);
    assert!(!out.exists() && !bench_resume::record_path(&out).exists());
    assert!(!out.parent().unwrap().exists());
    no_projects_left(&home);
    let revision = task_set_revision(&tasks).unwrap();
    let plan = render_plan(&revision, &["tiny".into()], &Arm::ALL, 2, None);
    assert!(plan.contains(&revision) && plan.contains("1 x 2 x 2 = 4 runs"));
    for (i, arm) in Arm::ALL.into_iter().enumerate() {
        for n in 1..=2 {
            assert!(plan.contains(&format!("{}  tiny  {}  run {n}", i * 2 + n as usize, arm.name())));
        }
    }
    assert!(plan.ends_with("Dry run: nothing was run and nothing was written."));
    let capped = render_plan(&revision, &["tiny".into()], &[Arm::Baseline], 205, None);
    assert!(capped.contains("200  tiny  Baseline  run 200\n... and 5 more"));
    assert!(!capped.contains("run 201"));
}

#[tokio::test]
async fn task_limit_keeps_file_order_and_the_whole_folder_revision() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let original = fs::read_to_string(tasks.join("tiny.toml")).unwrap();
    fs::remove_file(tasks.join("tiny.toml")).unwrap();
    for (file, name) in [("01.toml", "zeta"), ("02.toml", "alpha"), ("03.toml", "omega")] {
        fs::write(tasks.join(file), original.replacen("name = 'tiny'", &format!("name = '{name}'"), 1)).unwrap();
    }
    let revision = task_set_revision(&tasks).unwrap();
    let home = TeffHome::at(temp.path().join("home"));
    let mut opts = options(&out);
    opts.max_tasks = Some(2);
    let rows = run(&tasks, &opts, |root| scripted(&home, root)).await.unwrap();
    assert_eq!(rows.iter().map(|r| r.task.as_str()).collect::<Vec<_>>(), ["zeta", "alpha"]);
    assert!(rows.iter().all(|r| r.outcome == Outcome::Passed));
    let report = fs::read_to_string(&out).unwrap();
    assert!(report.contains("Task limit: 2 of 3") && report.contains("2 tasks: zeta, alpha"));
    let m = bench_resume::load(&out).unwrap();
    assert_eq!(m.tasks, ["zeta", "alpha"]);
    assert_eq!(m.task_set, revision);
    opts.max_tasks = Some(5);
    opts.out = temp.path().join("results/all.md");
    let rows = run(&tasks, &opts, |root| scripted(&home, root)).await.unwrap();
    assert_eq!(rows.len(), 3);
    assert!(!fs::read_to_string(&opts.out).unwrap().contains("Task limit:"));
    assert_eq!(bench_resume::load(&opts.out).unwrap().task_set, revision);
    opts.max_tasks = Some(0);
    assert!(run(&tasks, &opts, |_| panic!("invalid limit must not prepare")).await.is_err());
    no_projects_left(&home);
}

#[tokio::test]
async fn record_is_saved_before_and_after_each_run() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let home = TeffHome::at(temp.path().join("home"));
    let mut opts = options(&out);
    opts.runs = Some(2);
    let mut calls = 0;
    let rows = run(&tasks, &opts, |root| {
        calls += 1;
        if calls == 1 { assert!(!out.exists()); }
        if calls == 2 {
            assert!(out.exists());
            assert_eq!(bench_resume::load(&out)?.rows.len(), 1);
        }
        scripted(&home, root)
    }).await.unwrap();
    let record = bench_resume::record_path(&out);
    let m = bench_resume::load(&record).unwrap();
    assert_eq!((m.format, m.runs, m.rows.len()), (1, 2, 2));
    assert_eq!(m.task_set, task_set_revision(&tasks).unwrap());
    assert_eq!(m.arms, [Arm::Baseline]);
    assert_eq!(m.models.len(), 12);
    assert!(m.models.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_eq!(m.rows.iter().cloned().map(LiveRow::from).map(|r| snapshot(&r)).collect::<Vec<_>>(), rows.iter().map(snapshot).collect::<Vec<_>>());
    let value: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert_eq!(value["arms"], serde_json::json!(["baseline"]));
    assert!(!record.with_extension("json.tmp").exists());
    no_projects_left(&home);
}

#[test]
fn a_stored_float_reads_back_exactly() {
    assert_eq!(serde_json::from_str::<f64>("1.3811569000000001").unwrap(), 1.3811569000000001_f64);
}

#[test]
fn row_record_round_trip_preserves_every_field() {
    let mut row = LiveRow {
        task: "round trip".into(), arm: Arm::NoCompression, run: 7, success: true, outcome: Outcome::Passed,
        input: 11, output: 12, cache_read: 13, cache_write: 14, cost_usd: 0.125,
        tool_bytes: 15, seconds: 1.75, scripted_questions: 16, scripted_unknown: 17,
        scripted_use_counts: vec![(Use::NeedsPlan, ScriptedUseCount { questions: 18, unknown: 19, skipped: 20 }),
            (Use::ShellRisk, ScriptedUseCount { questions: 21, unknown: 22, skipped: 23 })],
        unpriced_calls: 24, failure: Some("failure text\nsecond line".into()),
        reasoning: 25,
        model_calls: 26,
        tool_calls: 27,
        narration_chars: 28,
        stripped_chars: 29,
        continued: 30,
        duplicate_reads: 31,
        failed_edits: 32,
        cut_replies: 33,
        cache_misses: 34,
        prefix_changes: 35,
        ttft_ms: vec![36, 37],
        roles: vec![teff_core::bench_live::RoleUsage { agent_type: "worker".into(), model: "fixture/model".into(), tokens: 50, cost_usd: 0.125, unpriced_calls: 24 }],
        judge_tiers: teff_core::bench_live::JudgeCounts { remote: 38, scripted: 39, fallback: 40 },
        tool_schema_tokens: 41, prefix_tokens: 42, first_turn_tokens: 43,
    };
    for outcome in [Outcome::Passed, Outcome::Failed, Outcome::Unscored(Reason::CheckNotRun)] {
        row.outcome = outcome;
        let bytes = serde_json::to_vec(&RowRecord::from(&row)).unwrap();
        let restored: RowRecord = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(snapshot(&LiveRow::from(restored)), snapshot(&row));
    }
}

#[tokio::test]
async fn resume_retries_only_unscored_then_missing_runs_in_plan_order() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let home = TeffHome::at(temp.path().join("home"));
    let mut opts = options(&out);
    opts.runs = Some(3);
    let mut calls = 0;
    let original = run(&tasks, &opts, |root| {
        calls += 1;
        if calls == 2 { return Err(BenchError::Invalid("prepare boom".into())); }
        scripted(&home, root)
    }).await.unwrap();
    assert_eq!(original.iter().map(|r| r.outcome).collect::<Vec<_>>(), [Outcome::Passed, Outcome::Unscored(Reason::SetupFailed), Outcome::Passed]);
    let before = bench_resume::load(&out).unwrap();
    opts.resume = Some(out.clone());
    opts.runs = None;
    opts.arms.clear();
    opts.out = temp.path().join("ignored.md");
    calls = 0;
    let rows = run(&tasks, &opts, |root| { calls += 1; scripted(&home, root) }).await.unwrap();
    assert_eq!(calls, 2);
    assert_eq!(snapshot(&rows[0]), snapshot(&LiveRow::from(before.rows[0].clone())));
    assert_eq!(snapshot(&rows[2]), snapshot(&LiveRow::from(before.rows[2].clone())));
    assert_eq!(rows[1].outcome, Outcome::Passed);
    assert!(rows[1].failure.is_none());
    assert!(fs::read_to_string(&out).unwrap().contains("Resumed: 1 runs rerun"));
    assert!(!out.with_file_name("measured-2.md").exists() && !opts.out.exists());
    let mut m = bench_resume::load(&out).unwrap();
    m.rows.remove(1);
    m.rows.reverse();
    bench_resume::save(&bench_resume::record_path(&out), &m).unwrap();
    opts.resume = Some(bench_resume::record_path(&out));
    calls = 0;
    let rows = run(&tasks, &opts, |root| { calls += 1; scripted(&home, root) }).await.unwrap();
    assert_eq!(calls, 2);
    assert_eq!(rows.iter().map(|r| r.run).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(snapshot(&rows[0]), snapshot(&original[0]));
    assert_eq!(snapshot(&rows[2]), snapshot(&original[2]));
    no_projects_left(&home);
}

#[tokio::test]
async fn resume_refusals_preserve_report_and_record_bytes() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let home = TeffHome::at(temp.path().join("home"));
    run(&tasks, &options(&out), |root| scripted(&home, root)).await.unwrap();
    pending_manifest(&out);
    let record = bench_resume::record_path(&out);
    let base_record = fs::read(&record).unwrap();
    let base_task = fs::read(tasks.join("tiny.toml")).unwrap();
    let report = fs::read(&out).unwrap();
    for (case, expected, prepares) in [
        ("task", "the task set changed", 0), ("models", "the configured models changed", 1),
        ("arms", "tasks, arms and runs come from the record", 0), ("runs", "tasks, arms and runs come from the record", 0),
        ("missing", "no record file next to", 0), ("damaged", "record file is damaged:", 0),
        ("format", "record format 2 is not supported", 0),
    ] {
        fs::write(&record, &base_record).unwrap();
        fs::write(tasks.join("tiny.toml"), &base_task).unwrap();
        let mut opts = options(&out);
        opts.resume = Some(out.clone());
        match case {
            "task" => fs::write(tasks.join("tiny.toml"), String::from_utf8(base_task.clone()).unwrap().replace("Read value.txt", "Inspect value.txt")).unwrap(),
            "arms" => opts.arms = vec![Arm::NoCompression],
            "runs" => opts.runs = Some(2),
            "missing" => fs::remove_file(&record).unwrap(),
            "damaged" => fs::write(&record, b"{broken").unwrap(),
            "format" => {
                let mut value: serde_json::Value = serde_json::from_slice(&base_record).unwrap();
                value["format"] = 2.into();
                fs::write(&record, serde_json::to_vec(&value).unwrap()).unwrap();
            }
            _ => {}
        }
        let before = fs::read(&record).ok();
        let mut calls = 0;
        let error = run(&tasks, &opts, |root| {
            calls += 1;
            let mut p = offline(&home, root);
            if case == "models" { p.settings.workflow.roles.default = vec!["scripted/changed".parse().unwrap()]; }
            Ok((p, None))
        }).await.unwrap_err();
        assert!(matches!(error, BenchError::Invalid(_)), "{case}: {error}");
        assert!(error.to_string().contains(expected), "{case}: {error}");
        assert_eq!(calls, prepares, "{case}");
        assert_eq!(fs::read(&record).ok(), before, "{case}");
        assert_eq!(fs::read(&out).unwrap(), report, "{case}");
    }
    no_projects_left(&home);
}

#[tokio::test]
async fn scored_runs_need_no_prepare_or_writes_on_resume() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let home = TeffHome::at(temp.path().join("home"));
    let mut opts = options(&out);
    opts.runs = Some(2);
    let mut original = run(&tasks, &opts, |root| scripted(&home, root)).await.unwrap();
    assert!(original.iter().all(|r| r.outcome == Outcome::Passed));
    original[1].outcome = Outcome::Failed;
    original[1].success = false;
    let mut m = bench_resume::load(&out).unwrap();
    m.rows = original.iter().map(RowRecord::from).collect();
    bench_resume::save(&bench_resume::record_path(&out), &m).unwrap();
    let record = fs::read(bench_resume::record_path(&out)).unwrap();
    let report = fs::read(&out).unwrap();
    opts.resume = Some(out.clone());
    opts.runs = None;
    opts.arms.clear();
    let rows = run(&tasks, &opts, |_| panic!("scored runs must not prepare")).await.unwrap();
    assert_eq!(rows.iter().map(snapshot).collect::<Vec<_>>(), original.iter().map(snapshot).collect::<Vec<_>>());
    assert_eq!(fs::read(bench_resume::record_path(&out)).unwrap(), record);
    assert_eq!(fs::read(&out).unwrap(), report);
    no_projects_left(&home);
}

#[tokio::test]
async fn dry_resume_previews_pending_triples_without_writes_or_sessions() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let home = TeffHome::at(temp.path().join("home"));
    let mut opts = options(&out);
    opts.runs = Some(2);
    run(&tasks, &opts, |root| scripted(&home, root)).await.unwrap();
    let m = pending_manifest(&out);
    let record = fs::read(bench_resume::record_path(&out)).unwrap();
    let report = fs::read(&out).unwrap();
    opts.resume = Some(out.clone());
    opts.dry_run = true;
    opts.yes = false;
    let mut copies = Vec::new();
    let rows = run(&tasks, &opts, |root| {
        copies.push(root.to_path_buf());
        let builder: BuilderFn = Box::new(|_| panic!("dry resume must not start a session"));
        Ok((offline(&home, root), Some(builder)))
    }).await.unwrap();
    assert!(rows.is_empty());
    assert_eq!(copies.len(), 1);
    assert!(!copies[0].exists());
    assert_eq!(fs::read(bench_resume::record_path(&out)).unwrap(), record);
    assert_eq!(fs::read(&out).unwrap(), report);
    let plan = render_plan(&m.task_set, &m.tasks, &m.arms, m.runs, Some(&[(0, Arm::Baseline, 1)]));
    assert!(plan.contains("1  tiny  Baseline  run 1"));
    assert!(!plan.contains("run 2"));
    no_projects_left(&home);
}
