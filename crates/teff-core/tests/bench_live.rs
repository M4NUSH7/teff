use std::path::Path;
use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::json;
use teff_core::bench_live::{Arm, BenchError, live_with, load_tasks, result_filename, result_path, write_results};
use teff_core::bench_record::{Outcome, Reason, task_set_revision};
use teff_core::engine::{DirectPipeline, EngineError, Pipeline, Turn};
use teff_core::protocol::{AgentId, Event, Op};
use teff_core::session::{Approvals, BuilderFn, SessionOptions, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_gate::ask::{Asker, ScriptedUseCount, Use, unknown};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_provider::StreamEvent;
use teff_store::TeffHome;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());


struct Probe {
    arm: Arm,
    model_calls: Arc<AtomicUsize>,
}
impl Pipeline for Probe {
    fn turn<'a>(&'a self, turn: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let harness = turn.shared().harness.get();
            let enabled = self.arm != Arm::NoCompression;
            assert_eq!((harness.rtk, harness.cut, harness.read_trim, harness.search_shape), (enabled, enabled, enabled, enabled));
            assert!(harness.stubs && harness.compaction && harness.memory_inject);
            let calls = self.model_calls.clone();
            let ask = Asker::scripted(Arc::new(move |_, _, qs| {
                calls.fetch_add(1, Ordering::SeqCst);
                qs.iter().enumerate().map(|(i, _)| if i == 0 {
                    Answer { decoded: Decoded::Noul(true), probabilities: vec![0.9], checkpoint: "fixture".into(), cached: false }
                } else { unknown(0) }).collect()
            }));
            assert!(ask.available());
            let q = Question { kind: Kind::Noul, text: "requires plan?".into(), options: vec![] };
            let answers = ask.ask(Use::NeedsPlan, &Card { text: "a small task".into() }, &[q.clone(), q]);
            assert_eq!(answers[0].decoded, Decoded::Noul(true));
            DirectPipeline.turn(turn, prompt).await
        })
    }
}

fn priced(mut events: Vec<StreamEvent>) -> Vec<StreamEvent> {
    for event in &mut events {
        if let StreamEvent::Usage(usage) = event { usage.cost_usd = Some(0.01); }
    }
    events
}

#[tokio::test]
async fn scripted_task_completes_all_arms_and_writes_measured_results() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let tasks = temp.path().join("tasks");
    let project = temp.path().join("projects/tiny");
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("value.txt"), "keep this fixture\n").unwrap();
    std::fs::write(tasks.join("tiny.toml"), "name = 'tiny'\nproject = 'tiny'\nprompt = 'Read value.txt and answer without edits.'\ncheck = 'echo checked'\n").unwrap();
    let out = temp.path().join("results/measured.md");
    let home = TeffHome::at(temp.path().join("home"));
    let calls = Arc::new(AtomicUsize::new(0));
    let mut next_arm = 0;
    let rows = tokio::time::timeout(Duration::from_secs(90), live_with(
        &tasks, 1, true, &out, &Arm::ALL, |root| {
            assert_ne!(root, project);
            assert!(root.join(".git").is_dir());
            assert_eq!(std::fs::read_to_string(root.join("value.txt")).unwrap(), "keep this fixture\n");
            let arm = Arm::ALL[next_arm];
            next_arm += 1;
            let mut p = prepare_in(home.clone(), root)?;
            p.settings.workflow.roles.default = vec!["scripted/scripted-1".parse().unwrap()];
            price_scripted(&mut p);
            let script = Arc::new(ScriptedProvider::new(vec![
                priced(tool_reply("", &[("read-1", "read", json!({"path":"value.txt"}))])),
                priced(text_reply("The fixture is unchanged.")),
            ]));
            let count = calls.clone();
            let builder: BuilderFn = Box::new(move |b| {
                b.models(Arc::new(StaticModels::new(script)));
                b.pipeline(Arc::new(Probe { arm, model_calls: count }));
            });
            Ok((p, Some(builder)))
        },
    )).await.unwrap().unwrap();
    assert_eq!(rows.len(), 2);
    for (row, arm) in rows.iter().zip(Arm::ALL) {
        assert_eq!(row.arm, arm);
        assert!(row.success);
        assert_eq!(row.outcome, Outcome::Passed);
        assert_eq!((row.input, row.output, row.cache_read, row.cache_write), (200, 20, 100, 10));
        assert!((row.cost_usd - 0.02).abs() < 0.000001);
        assert_eq!(row.unpriced_calls, 0);
        assert!(row.tool_bytes > 0);
        assert!(row.scripted_questions >= 2);
    }
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read_to_string(project.join("value.txt")).unwrap(), "keep this fixture\n");
    assert!(!project.join(".git").exists());
    no_projects_left(&home);
    let report = std::fs::read_to_string(&out).unwrap();
    for expected in ["Measured on this task set", "Machine:", "Baseline", "NoCompression", "Scripted questions", "Scripted unknown", "Arm totals", "Tokens per session delta", "Cost delta USD", "Success delta", "Scored", "Task set: ts1-"] {
        assert!(report.contains(expected), "missing {expected}");
    }
    assert!(report.contains(&format!("Task set: {} (1 tasks: tiny)", task_set_revision(&tasks).unwrap())));
    let invalid = live_with(&tasks, 0, true, &out, &Arm::ALL, |_| -> Result<_, BenchError> { panic!("invalid run must not prepare a session") }).await;
    assert!(invalid.is_err());
    assert!("unexpected".parse::<Arm>().is_err());
    let supplied = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/live/tasks");
    let supplied = load_tasks(&supplied).unwrap();
    assert!(supplied.len() >= 8);
    for task in supplied {
        assert!(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/live/projects").join(task.project).is_dir());
        assert!(!task.check.is_empty());
    }
}

fn tiny_fixture(temp: &Path, check: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let tasks = temp.join("tasks");
    let project = temp.join("projects/tiny");
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(project.join("value.txt"), "keep this fixture\n").unwrap();
    std::fs::write(tasks.join("tiny.toml"), format!("name = 'tiny'\nproject = 'tiny'\nprompt = 'Read value.txt and answer without edits.'\ncheck = '{check}'\n")).unwrap();
    (tasks, temp.join("results/measured.md"))
}

fn no_projects_left(home: &TeffHome) {
    let library = teff_store::Library::open(home).unwrap();
    assert!(library.list().unwrap().is_empty());
    let left: Vec<_> = std::fs::read_dir(home.library()).unwrap().filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with("teff-live")).collect();
    assert!(left.is_empty(), "{left:?}");
}

// The bench start check needs a catalogue price for every role model.
fn price_scripted(p: &mut teff_core::session::Prepared) {
    p.settings.config.providers.insert("scripted".into(), teff_provider::ProviderSettings {
        base_url: Some("http://127.0.0.1:1".into()), format: Some(teff_provider::WireFormat::ChatCompletions),
        models: std::collections::BTreeMap::from([("scripted-1".into(), teff_provider::ModelSettings {
            price: Some(teff_provider::Price { input: 1.0, output: 2.0, cache_read: None, cache_write: None }), ..Default::default()
        })]), ..Default::default()
    });
}

fn offline(home: &TeffHome, root: &Path) -> teff_core::session::Prepared {
    let mut p = prepare_in(home.clone(), root).unwrap();
    p.settings.workflow.roles.default = vec!["scripted/scripted-1".parse().unwrap()];
    price_scripted(&mut p);
    p
}

struct RetainedIo(Arc<Mutex<Option<teff_core::engine::TurnIo>>>);

impl Pipeline for RetainedIo {
    fn turn<'a>(&'a self, turn: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let (_keep, cancel) = tokio::sync::watch::channel(false);
            *self.0.lock().unwrap() = Some(turn.io().child(AgentId("held".into()), cancel));
            DirectPipeline.turn(turn, prompt).await
        })
    }
}

#[tokio::test]
async fn a_run_whose_session_ends_is_not_a_shutdown_timeout() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let home = TeffHome::at(temp.path().join("home"));
    let held = Arc::new(Mutex::new(None));
    let rows = tokio::time::timeout(Duration::from_secs(90), live_with(&tasks, 1, true, &out, &[Arm::Baseline], |root| {
        let script = Arc::new(ScriptedProvider::new(vec![priced(text_reply("The fixture is unchanged."))]));
        let held = held.clone();
        let builder: BuilderFn = Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(script)));
            b.pipeline(Arc::new(RetainedIo(held)));
        });
        Ok((offline(&home, root), Some(builder)))
    })).await.unwrap().unwrap();
    assert!(held.lock().unwrap().is_some(), "the extra events sender stays alive through scoring");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, Outcome::Passed, "{:?}", rows[0].failure);
    assert!(rows[0].success);
    no_projects_left(&home);
}

#[tokio::test]
async fn the_events_channel_closes_after_shutdown_when_a_subagent_ran() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let home = TeffHome::at(temp.path().join("home"));
    std::fs::create_dir_all(temp.path().join("home")).unwrap();
    std::fs::write(
        temp.path().join("home/config.toml"),
        "[plan]\nenforce=false\n[permissions]\nmode='manual'\nask=[]\nallow=['spawn(*)','read(*)','search(*)']\n",
    ).unwrap();
    let script = Arc::new(ScriptedProvider::new(vec![
        tool_reply("", &[("spawn-1", "spawn", json!({"agents": [{"role": "reviewer", "goal": "Review the fixture", "context": []}]}))]),
        text_reply(&json!({"approved": true, "issues": []}).to_string()),
        text_reply("The review is complete."),
    ]));
    let builder: BuilderFn = Box::new(move |b| {
        b.models(Arc::new(StaticModels::new(script)));
        b.pipeline(Arc::new(DirectPipeline));
    });
    let (mut front, handle) = teff_core::session::open(offline(&home, temp.path()), SessionOptions {
        approvals: Approvals::DenyAll, builder: Some(builder), ..Default::default()
    }).unwrap();
    let mut seen: Vec<String> = Vec::new();
    let turn = tokio::time::timeout(Duration::from_secs(30), async {
        let mut sent = false;
        let mut ran = false;
        let mut turn_ended = false;
        while let Some(event) = front.events.recv().await {
            if !matches!(event, Event::CommandList { .. }) { seen.push(format!("{event:?}")); }
            match event {
                Event::SessionStarted { .. } if !sent => {
                    front.ops.send(Op::UserPrompt { text: "Run a reviewer subagent.".into(), images: Vec::new() }).await.unwrap();
                    sent = true;
                }
                Event::SubagentStopped { ok, .. } => { assert!(ok); ran = true; }
                Event::Error { message } => panic!("{message}"),
                Event::TurnEnded { .. } => turn_ended = true,
                _ => {}
            }
            if turn_ended && ran { return; }
        }
        panic!("the events channel closed before the turn and a subagent ended");
    }).await;
    assert!(turn.is_ok(), "the scripted subagent turn must finish; events: {seen:#?}");
    // Session end waits up to 30 s for the turn compiler, whose refused connect takes about 8 s on Windows.
    tokio::time::timeout(Duration::from_secs(45), async {
        front.ops.send(Op::Shutdown).await.unwrap();
        let mut ended = false;
        while let Some(event) = front.events.recv().await {
            if matches!(event, Event::SessionEnded) { ended = true; }
        }
        assert!(ended, "SessionEnded must precede channel closure");
    }).await.expect("the events channel must close within 45 seconds of shutdown");
    tokio::time::timeout(Duration::from_secs(5), handle.wait()).await.unwrap().unwrap();
}

#[test]
fn result_path_never_reuses_a_name() {
    let temp = tempfile::tempdir().unwrap();
    let first = result_path(temp.path());
    assert_eq!(first.file_name().unwrap().to_string_lossy(), result_filename());
    std::fs::write(&first, "morning").unwrap();
    let stem = result_filename().trim_end_matches(".md").to_string();
    let second = result_path(temp.path());
    assert_eq!(second.file_name().unwrap().to_string_lossy(), format!("{stem}-2.md"));
    std::fs::write(&second, "noon").unwrap();
    assert_eq!(result_path(temp.path()).file_name().unwrap().to_string_lossy(), format!("{stem}-3.md"));
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "morning");
}

#[test]
fn results_without_scripted_questions_explain_that_no_uses_were_counted() {
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("results.md");
    write_results(&out, "fixture", &[]).unwrap();
    let report = std::fs::read_to_string(&out).unwrap();
    assert!(report.contains("Scripted per use: none counted."));
    assert!(!report.contains("| Arm | Use | Questions | Unknown | Skipped |"));
}

#[tokio::test]
async fn a_failed_run_is_a_row_and_the_bench_goes_on() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let home = TeffHome::at(temp.path().join("home"));
    let mut call = 0;
    let started = std::time::Instant::now();
    let rows = tokio::time::timeout(Duration::from_secs(90), live_with(&tasks, 3, true, &out, &[Arm::Baseline], |root| {
        call += 1;
        if call == 2 { return Err(BenchError::Invalid("prepare boom".into())); }
        let refuse = call == 3;
        let script = Arc::new(ScriptedProvider::new(vec![priced(text_reply("The fixture is unchanged."))]));
        let builder: BuilderFn = Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(script)));
            b.pipeline(Arc::new(DirectPipeline));
            if refuse { b.permissions(Arc::new(teff_core::permission::AskWrites)); }
        });
        Ok((offline(&home, root), Some(builder)))
    })).await.unwrap().unwrap();
    assert!(started.elapsed() < Duration::from_secs(60));
    assert_eq!(rows.len(), 3);
    assert!(rows[0].success && rows[0].failure.is_none());
    assert!(!rows[1].success);
    assert_eq!(rows[1].outcome, Outcome::Unscored(Reason::SetupFailed));
    assert_eq!(rows[1].failure.as_deref(), Some("prepare boom"));
    assert!(!rows[2].success);
    assert_eq!(rows[2].outcome, Outcome::Unscored(Reason::SetupFailed));
    assert!(rows[2].failure.as_deref().is_some_and(|f| f.contains("only manual mode exists")), "{:?}", rows[2].failure);
    let report = std::fs::read_to_string(&out).unwrap();
    assert!(report.contains("Failure") && report.contains("prepare boom"));
    no_projects_left(&home);
}

#[tokio::test]
#[allow(unsafe_code)]
async fn a_prepare_that_fails_after_the_library_entry_leaves_none() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let home = TeffHome::at(temp.path().join("home"));
    // SAFETY: SERIAL keeps the other live tests, the only readers of the environment here, out.
    unsafe { std::env::set_var("TEFF_HOME", home.root()) };
    let result = live_with(&tasks, 1, true, &out, &[Arm::Baseline], |root| {
        prepare_in(home.clone(), root)?;
        Err(BenchError::Invalid("config boom".into()))
    }).await;
    unsafe { std::env::remove_var("TEFF_HOME") };
    assert!(matches!(result, Err(BenchError::Invalid(m)) if m == "config boom"));
    no_projects_left(&home);
}

#[tokio::test]
async fn an_error_after_the_prompt_is_kept_in_the_failure_column() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let home = TeffHome::at(temp.path().join("home"));
    let rows = tokio::time::timeout(Duration::from_secs(90), live_with(&tasks, 1, true, &out, &[Arm::Baseline], |root| {
        let script = Arc::new(ScriptedProvider::new(vec![]));
        let builder: BuilderFn = Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(script)));
        });
        Ok((offline(&home, root), Some(builder)))
    })).await.unwrap().unwrap();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].success);
    assert_eq!(rows[0].outcome, Outcome::Unscored(Reason::TurnError));
    let failure = rows[0].failure.as_deref().expect("the row must keep the turn error");
    assert!(failure.contains("the script is exhausted"), "{failure:?}");
    let displayed: String = failure.chars().take(200).collect();
    assert!(std::fs::read_to_string(&out).unwrap().contains(&displayed.replace(['|', '\n', '\r'], " ")));
    no_projects_left(&home);
}

#[tokio::test]
async fn the_check_reads_the_answer_from_a_file() {
    let _serial = SERIAL.lock().await;
    #[cfg(windows)]
    let check = r#"if ($env:TEFF_BENCH_ANSWER) { exit 1 }; if ((Get-Content -Raw -LiteralPath $env:TEFF_BENCH_ANSWER_FILE) -notmatch "fixture is unchanged") { exit 1 }"#;
    #[cfg(not(windows))]
    let check = r#"test -z "$TEFF_BENCH_ANSWER" && grep -q "fixture is unchanged" "$TEFF_BENCH_ANSWER_FILE""#;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), check);
    let home = TeffHome::at(temp.path().join("home"));
    let long = format!("{} The fixture is unchanged.", "x".repeat(100_000));
    let rows = tokio::time::timeout(Duration::from_secs(90), live_with(&tasks, 1, true, &out, &[Arm::Baseline], |root| {
        let script = Arc::new(ScriptedProvider::new(vec![priced(text_reply(&long))]));
        let builder: BuilderFn = Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(script)));
            b.pipeline(Arc::new(DirectPipeline));
        });
        Ok((offline(&home, root), Some(builder)))
    })).await.unwrap().unwrap();
    assert!(rows[0].success, "{:?}", rows[0].failure);
}

#[tokio::test]
async fn a_check_that_exits_nonzero_is_a_scored_failure() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "exit 1");
    let home = TeffHome::at(temp.path().join("home"));
    let rows = tokio::time::timeout(Duration::from_secs(90), live_with(&tasks, 1, true, &out, &[Arm::Baseline], |root| {
        let script = Arc::new(ScriptedProvider::new(vec![priced(text_reply("The fixture is unchanged."))]));
        let builder: BuilderFn = Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(script)));
            b.pipeline(Arc::new(DirectPipeline));
        });
        Ok((offline(&home, root), Some(builder)))
    })).await.unwrap().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, Outcome::Failed);
    assert!(rows[0].outcome.is_scored());
    assert!(!rows[0].success);
    assert_eq!(rows[0].failure.as_deref(), Some("check exited with a failure status"));
    no_projects_left(&home);
}

struct Late;
impl Pipeline for Late {
    fn turn<'a>(&'a self, turn: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(800)).await;
            let ask = Asker::scripted(Arc::new(|_, _, qs| qs.iter().enumerate().map(|(i, _)| if i == 0 {
                Answer { decoded: Decoded::Noul(true), probabilities: vec![0.9], checkpoint: "fixture".into(), cached: false }
            } else { unknown(0) }).collect()));
            let q = Question { kind: Kind::Noul, text: "requires plan?".into(), options: vec![] };
            ask.ask(Use::NeedsPlan, &Card { text: "a small task".into() }, &[q.clone(), q]);
            DirectPipeline.turn(turn, prompt).await
        })
    }
}

#[tokio::test]
async fn questions_asked_while_the_session_opens_are_not_the_tasks() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let home = TeffHome::at(temp.path().join("home"));
    let rows = tokio::time::timeout(Duration::from_secs(90), live_with(&tasks, 1, true, &out, &[Arm::Baseline], |root| {
        let script = Arc::new(ScriptedProvider::new(vec![priced(text_reply("The fixture is unchanged."))]));
        let builder: BuilderFn = Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(script)));
            b.pipeline(Arc::new(Late));
            let card = Card { text: "prompt: hello".into() };
            let q = Question { kind: Kind::Noul, text: "requires plan?".into(), options: vec![] };
            Asker::scripted(Arc::new(|_, _, qs| qs.iter().map(|_| unknown(0)).collect())).ask(Use::NeedsPlan, &card, std::slice::from_ref(&q));
            let entered = Arc::new(AtomicUsize::new(0));
            let seen = entered.clone();
            std::thread::spawn(move || {
                let slow = Asker::scripted(Arc::new(move |_, _, qs| {
                    seen.store(1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(300));
                    qs.iter().map(|_| unknown(0)).collect()
                }));
                slow.ask(Use::NeedsPlan, &card, &[q]);
            });
            while entered.load(Ordering::SeqCst) == 0 { std::thread::yield_now(); }
        });
        Ok((offline(&home, root), Some(builder)))
    })).await.unwrap().unwrap();
    assert!(rows[0].success, "{:?}", rows[0].failure);
    assert_eq!((rows[0].scripted_questions, rows[0].scripted_unknown), (2, 1));
    assert_eq!(rows[0].scripted_use_counts, vec![(Use::NeedsPlan, ScriptedUseCount { questions: 2, unknown: 1, skipped: 0 })]);
    let report = std::fs::read_to_string(&out).unwrap();
    let table = report.split("Scripted per use\n").nth(1).unwrap().split("\nDeltas against Baseline").next().unwrap();
    assert_eq!(table.trim(), "| Arm | Use | Questions | Unknown | Skipped |\n|---|---|---:|---:|---:|\n| Baseline | NeedsPlan | 2 | 1 | 0 |");
    let mut other = rows[0].clone();
    other.arm = Arm::NoCompression;
    other.scripted_use_counts = vec![
        (Use::Scope, ScriptedUseCount { questions: 3, unknown: 3, skipped: 3 }),
        (Use::Coverage, ScriptedUseCount { questions: 1, unknown: 1, skipped: 1 }),
        (Use::Narration, ScriptedUseCount::default()),
    ];
    write_results(&out, "fixture", &[other.clone(), rows[0].clone(), other, rows[0].clone()]).unwrap();
    let report = std::fs::read_to_string(&out).unwrap();
    let table = report.split("Scripted per use\n").nth(1).unwrap().split("\nDeltas against Baseline").next().unwrap();
    assert_eq!(table.trim(), "| Arm | Use | Questions | Unknown | Skipped |\n|---|---|---:|---:|---:|\n| Baseline | NeedsPlan | 4 | 2 | 0 |\n| NoCompression | Coverage | 2 | 2 | 2 |\n| NoCompression | Scope | 6 | 6 | 6 |");
}

#[tokio::test]
async fn a_bench_session_never_sees_the_users_own_skills() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out) = tiny_fixture(temp.path(), "echo checked");
    let user = temp.path().join("user");
    let skill = user.join(".agents/skills/valuefile-guide");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "---\nname: valuefile-guide\ndescription: Read value.txt and answer without edits\n---\nGuide body.\n").unwrap();
    let home = TeffHome::at_with_user_home(temp.path().join("home"), &user);
    // another tool's skill folder is never read, even with the user home set (30-load-index/01)
    let control = teff_core::skills::Skills::load(&home, temp.path(), &[]).0;
    assert!(control.get("valuefile-guide").is_none());
    let script = Arc::new(ScriptedProvider::new(Arm::ALL.iter().map(|_| priced(text_reply("The fixture is unchanged."))).collect()));
    let used = script.clone();
    let rows = tokio::time::timeout(Duration::from_secs(90), live_with(&tasks, 1, true, &out, &Arm::ALL, |root| {
        let script = script.clone();
        let builder: BuilderFn = Box::new(move |b| {
            b.models(Arc::new(StaticModels::new(script)));
            b.pipeline(Arc::new(DirectPipeline));
        });
        Ok((offline(&home, root), Some(builder)))
    })).await.unwrap().unwrap();
    assert_eq!(rows.len(), Arm::ALL.len());
    assert!(rows.iter().all(|r| r.success), "{:?}", rows.iter().map(|r| &r.failure).collect::<Vec<_>>());
    let requests = used.requests();
    assert!(requests.len() >= Arm::ALL.len());
    assert!(!format!("{requests:?}").contains("valuefile-guide"));
    no_projects_left(&home);
}
