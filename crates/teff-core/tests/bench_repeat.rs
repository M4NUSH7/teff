use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use teff_core::bench_live::{
    Arm, BenchError, JudgeCounts, LiveOptions, LiveRow, RoleUsage, live_options, write_results,
};
use teff_core::bench_record::{Outcome, Reason};
use teff_core::bench_resume::{self, RowRecord};
use teff_core::engine::{DirectPipeline, EngineError, Pipeline, Turn};
use teff_core::session::{BuilderFn, Prepared, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, Step, text_reply};
use teff_gate::ask::{Asker, Use};
use teff_gate::judge::{
    Judge, JudgeError, JudgeMode, JudgeReply, JudgeRequest, JudgeUsage, Limits, Tier,
};
use teff_gate::protocol::{Answer, Card, Decoded, Kind, Question};
use teff_provider::{
    ModelSettings, Price, ProviderError, ProviderSettings, StreamEvent, WireFormat,
};
use teff_store::TeffHome;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());


fn fixture(temp: &Path) -> (PathBuf, PathBuf, TeffHome) {
    let tasks = temp.join("tasks");
    fs::create_dir_all(&tasks).unwrap();
    fs::create_dir_all(temp.join("projects/tiny")).unwrap();
    fs::write(temp.join("projects/tiny/value.txt"), "fixture").unwrap();
    fs::write(
        tasks.join("tiny.toml"),
        "name = 'tiny'\nproject = 'tiny'\nprompt = 'Answer PASS.'\ncheck = 'echo checked'\n",
    )
    .unwrap();
    let home = TeffHome::at(temp.join("home"));
    home.ensure().unwrap();
    fs::write(
        home.config_toml(),
        "[judge]\nmode = 'auto'\nconsent.google = false\nconsent.jev = false\n",
    )
    .unwrap();
    (tasks, temp.join("results/report.md"), home)
}

// The prompt-time decision-source probe runs only when the disk settings give consent and name no judge
// model. It would call real providers with keys from the environment and replace the fixture judge, so
// fixture() withholds consent and a test that needs it also names a judge model on disk through here.
fn grant_judge_consent(home: &TeffHome) {
    fs::write(
        home.config_toml(),
        "[judge]\nmode = 'auto'\nconsent.google = true\nconsent.jev = true\n",
    )
    .unwrap();
    fs::write(
        home.workflow_json(),
        r#"{"roles":{"judge":["scripted/scripted-1"]}}"#,
    )
    .unwrap();
}

fn options(out: &Path) -> LiveOptions {
    LiveOptions {
        runs: None,
        allow_unpriced: false,
        yes: true,
        out: out.into(),
        arms: vec![Arm::Baseline],
        max_tasks: None,
        dry_run: false,
        resume: None,
    }
}

fn prepared(home: &TeffHome, root: &Path, priced: bool) -> Prepared {
    let mut p = prepare_in(home.clone(), root).unwrap();
    p.settings.workflow.roles.default = vec!["scripted/scripted-1".parse().unwrap()];
    p.settings.config.providers.insert(
        "scripted".into(),
        ProviderSettings {
            base_url: Some("http://127.0.0.1:1".into()),
            format: Some(WireFormat::ChatCompletions),
            models: BTreeMap::from([(
                "scripted-1".into(),
                ModelSettings {
                    price: priced.then_some(Price {
                        input: 0.0,
                        output: 0.0,
                        cache_read: None,
                        cache_write: None,
                    }),
                    ..Default::default()
                },
            )]),
            ..Default::default()
        },
    );
    p
}

fn builder(input: u64, cost: Option<f64>) -> BuilderFn {
    let mut events = text_reply("PASS");
    for event in &mut events {
        if let StreamEvent::Usage(usage) = event {
            usage.input = input;
            usage.output = 0;
            usage.cache_read = 0;
            usage.cache_write = 0;
            usage.cost_usd = cost;
        }
    }
    let script = Arc::new(ScriptedProvider::new(vec![events]));
    Box::new(move |b| {
        b.models(Arc::new(StaticModels::new(script)));
        b.pipeline(Arc::new(DirectPipeline));
    })
}

async fn run<F>(tasks: &Path, opts: &LiveOptions, prepare: F) -> Result<Vec<LiveRow>, BenchError>
where
    F: FnMut(&Path) -> Result<(Prepared, Option<BuilderFn>), BenchError>,
{
    tokio::time::timeout(Duration::from_secs(120), live_options(tasks, opts, prepare))
        .await
        .expect("bounded benchmark")
}

#[tokio::test]
async fn default_three_scripted_runs_report_pass_all_spread_and_role_usage() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out, home) = fixture(temp.path());
    let mut n = 0;
    let rows = run(&tasks, &options(&out), |root| {
        n += 1;
        if n == 2 {
            let partial = fs::read_to_string(&out).unwrap();
            assert!(partial.contains("| tiny | Baseline | 1 of 3 | false |"));
            assert!(!partial.contains("single run, not quotable"));
        }
        Ok((
            prepared(&home, root, true),
            Some(builder(n * 100, Some(0.01))),
        ))
    })
    .await
    .unwrap();
    assert_eq!(rows.iter().map(|r| r.run).collect::<Vec<_>>(), [1, 2, 3]);
    assert!(
        rows.iter()
            .all(|r| r.outcome == Outcome::Passed && r.model_calls == 1)
    );
    assert!(rows.iter().all(
        |r| r.ttft_ms.len() == 1 && r.roles.iter().map(|r| r.tokens).sum::<u64>() == r.tokens()
    ));
    let report = fs::read_to_string(&out).unwrap();
    assert!(
        report.contains("| tiny | Baseline | 3 of 3 | true | 200.00 | 100-300 |"),
        "{report}"
    );
    let summary = report
        .lines()
        .find(|line| line.starts_with("| tiny | Baseline | 3 of 3 |"))
        .unwrap();
    assert!(summary.ends_with("| 3 | 0 | 0 | 0.010000 |"), "{summary}");
    let role = &rows[0].roles[0];
    assert!(report.contains(&format!(
        "| Baseline | {} | scripted/scripted-1 | 600 | 0.030000 | 0 |",
        role.agent_type
    )));
    assert!(!report.contains("single run, not quotable"));
    let m = bench_resume::load(&out).unwrap();
    assert_eq!(m.runs, 3);
    for (stored, row) in m.rows.into_iter().zip(&rows) {
        assert_eq!(
            serde_json::to_value(LiveRow::from(stored)).unwrap(),
            serde_json::to_value(row).unwrap()
        );
    }
}

#[test]
fn mixed_verdicts_pool_ttft_keep_unscored_spend_and_separate_roles() {
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("report.md");
    let rows: Vec<_> = [
        Outcome::Passed,
        Outcome::Failed,
        Outcome::Unscored(Reason::TurnTimeout),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, outcome)| {
        let mut row = LiveRow::empty("tiny", Arm::Baseline, i as u32 + 1, i as f64 + 1.0);
        row.outcome = outcome;
        row.success = outcome == Outcome::Passed;
        row.input = (i as u64 + 1) * 100;
        row.cost_usd = 0.1;
        row.model_calls = 2;
        row.tool_calls = 1;
        row.ttft_ms = match i {
            0 => vec![10, 100],
            1 => vec![20],
            _ => vec![40],
        };
        row.roles = vec![RoleUsage {
            agent_type: "worker".into(),
            model: "fixture/a".into(),
            tokens: row.input,
            cost_usd: 0.1,
            unpriced_calls: 0,
        }];
        if i == 1 {
            row.roles[0].agent_type = "reviewer".into();
        }
        row
    })
    .collect();
    write_results(&out, "fixture", &rows).unwrap();
    let report = fs::read_to_string(&out).unwrap();
    assert!(report.contains("| tiny | Baseline | 1 of 3 | false | 200.00 | 100-300 | 6.000 | 30.0 | 6 | 3 | 0 | 0.300000 |"), "{report}");
    assert!(report.contains("| Baseline | worker | fixture/a | 400 | 0.200000 | 0 |"));
    assert!(report.contains("| Baseline | reviewer | fixture/a | 200 | 0.100000 | 0 |"));
    let mut incomplete = rows[..2].to_vec();
    incomplete[1].run = 3;
    incomplete[1].outcome = Outcome::Passed;
    incomplete[1].success = true;
    incomplete[1].unpriced_calls = 1;
    write_results(&out, "fixture", &incomplete).unwrap();
    let report = fs::read_to_string(&out).unwrap();
    assert!(report.contains("| tiny | Baseline | 2 of 3 | false |"));
    assert!(report.contains("n/a (unpriced calls)"));
}

#[tokio::test]
async fn model_requests_include_retries_recorded_with_usage() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out, home) = fixture(temp.path());
    let mut opts = options(&out);
    opts.runs = Some(1);
    let script = Arc::new(ScriptedProvider::steps(vec![
        Step::Fail(ProviderError::RateLimited { reset: None }),
        Step::Respond(text_reply("PASS")),
    ]));
    let rows = run(&tasks, &opts, |root| {
        let script = script.clone();
        Ok((
            prepared(&home, root, true),
            Some(Box::new(move |b| {
                b.models(Arc::new(StaticModels::new(script)));
                b.pipeline(Arc::new(DirectPipeline));
            })),
        ))
    })
    .await
    .unwrap();
    assert_eq!(rows[0].outcome, Outcome::Passed);
    assert_eq!(script.requests().len(), 2);
    assert_eq!(rows[0].model_calls, 2);
}

#[tokio::test]
async fn single_run_is_labelled_and_resume_keeps_the_recorded_count() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out, home) = fixture(temp.path());
    let mut opts = options(&out);
    opts.runs = Some(1);
    run(&tasks, &opts, |root| {
        Ok((prepared(&home, root, true), Some(builder(100, Some(0.0)))))
    })
    .await
    .unwrap();
    assert!(
        fs::read_to_string(&out)
            .unwrap()
            .contains("single run, not quotable")
    );
    let mut m = bench_resume::load(&out).unwrap();
    m.rows[0].outcome = Outcome::Unscored(Reason::TurnTimeout);
    m.rows[0].success = false;
    bench_resume::save(&bench_resume::record_path(&out), &m).unwrap();
    opts.resume = Some(out.clone());
    opts.runs = None;
    opts.arms.clear();
    let rows = run(&tasks, &opts, |root| {
        Ok((prepared(&home, root, true), Some(builder(200, Some(0.0)))))
    })
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(bench_resume::load(&out).unwrap().runs, 1);
    assert!(
        fs::read_to_string(&out)
            .unwrap()
            .contains("| tiny | Baseline | 1 of 1 | true |")
    );
}

#[tokio::test]
async fn unpriced_roles_are_named_before_sessions_and_override_marks_usage() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out, home) = fixture(temp.path());
    let mut opts = options(&out);
    opts.runs = Some(1);
    let error = run(&tasks, &opts, |root| {
        let mut p = prepared(&home, root, false);
        p.settings
            .workflow
            .roles
            .default
            .push("scripted/fallback".parse().unwrap());
        p.settings.workflow.roles.reviewer = vec!["fixture/review".parse().unwrap()];
        p.settings.workflow.roles.utility = vec!["fixture/utility".parse().unwrap()];
        Ok((
            p,
            Some(Box::new(|_| {
                panic!("unpriced models must not open a session")
            })),
        ))
    })
    .await
    .unwrap_err()
    .to_string();
    for model in [
        "scripted/scripted-1",
        "scripted/fallback",
        "fixture/review",
        "fixture/utility",
        "--allow-unpriced",
    ] {
        assert!(error.contains(model), "{error}");
    }
    assert!(!out.exists() && !bench_resume::record_path(&out).exists());
    opts.allow_unpriced = true;
    let rows = run(&tasks, &opts, |root| {
        Ok((prepared(&home, root, false), Some(builder(100, None))))
    })
    .await
    .unwrap();
    assert_eq!(rows[0].unpriced_calls, 1);
    assert_eq!(rows[0].roles[0].unpriced_calls, 1);
    let report = fs::read_to_string(&out).unwrap();
    assert!(report.contains("Unpriced models allowed: scripted/scripted-1"));
    assert!(report.contains("n/a (unpriced calls)"));
}

#[tokio::test]
async fn resume_rechecks_prices_before_writing() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out, home) = fixture(temp.path());
    let mut opts = options(&out);
    opts.runs = Some(1);
    run(&tasks, &opts, |root| {
        Ok((prepared(&home, root, true), Some(builder(100, Some(0.0)))))
    })
    .await
    .unwrap();
    let mut m = bench_resume::load(&out).unwrap();
    m.rows[0].outcome = Outcome::Unscored(Reason::TurnTimeout);
    m.rows[0].success = false;
    bench_resume::save(&bench_resume::record_path(&out), &m).unwrap();
    let report = fs::read(&out).unwrap();
    let record = fs::read(bench_resume::record_path(&out)).unwrap();
    opts.resume = Some(out.clone());
    opts.runs = None;
    let error = run(&tasks, &opts, |root| {
        Ok((prepared(&home, root, false), None))
    })
    .await
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("unpriced bench models: scripted/scripted-1"),
        "{error}"
    );
    assert_eq!(fs::read(&out).unwrap(), report);
    assert_eq!(fs::read(bench_resume::record_path(&out)).unwrap(), record);
}

#[tokio::test]
async fn a_resume_keeps_one_configuration_block_and_one_runs_line() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out, home) = fixture(temp.path());
    let mut opts = options(&out);
    opts.runs = Some(1);
    run(&tasks, &opts, |root| {
        Ok((prepared(&home, root, true), Some(builder(100, Some(0.0)))))
    })
    .await
    .unwrap();
    let mut m = bench_resume::load(&out).unwrap();
    m.rows[0].outcome = Outcome::Unscored(Reason::TurnTimeout);
    m.rows[0].success = false;
    bench_resume::save(&bench_resume::record_path(&out), &m).unwrap();
    opts.resume = Some(out.clone());
    opts.runs = None;
    opts.arms.clear();
    run(&tasks, &opts, |root| {
        Ok((prepared(&home, root, true), Some(builder(200, Some(0.0)))))
    })
    .await
    .unwrap();
    let report = fs::read_to_string(&out).unwrap();
    for once in ["Machine: ", "Runs per task and arm", "Catalogue-price estimate"] {
        assert_eq!(report.matches(once).count(), 1, "{once} in:\n{report}");
    }
    assert_eq!(report.matches("Resumed: ").count(), 1);
}

struct FixtureJudge;
impl Judge for FixtureJudge {
    fn tier(&self) -> Tier {
        Tier::Remote
    }
    fn leaves_machine(&self) -> bool {
        false
    }
    fn limits(&self) -> Limits {
        Limits {
            max_questions: 12,
            max_card_tokens: 10_000,
        }
    }
    fn ask_batch(&self, reqs: &[JudgeRequest<'_>]) -> Vec<Result<JudgeReply, JudgeError>> {
        reqs.iter()
            .map(|req| {
                Ok(JudgeReply {
                    answers: req
                        .questions
                        .iter()
                        .map(|_| Answer {
                            decoded: Decoded::Noul(true),
                            probabilities: vec![0.99],
                            checkpoint: "fixture".into(),
                            cached: false,
                        })
                        .collect(),
                    usage: Some(JudgeUsage {
                        input_tokens: 10,
                        output_tokens: 1,
                        cost_usd: Some(0.01),
                    }),
                    provider: "scripted".into(),
                    model: "scripted-1".into(),
                    latency_ms: 1,
                })
            })
            .collect()
    }
}

struct JudgeProbe(JudgeMode);
impl Pipeline for JudgeProbe {
    fn turn<'a>(
        &'a self,
        turn: &'a mut Turn<'_>,
        prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let ask = turn.get::<Asker>().unwrap();
            assert_eq!(ask.judge_status().mode, self.0);
            let answers = ask.ask(
                Use::Coverage,
                &Card {
                    text: "fixture".into(),
                },
                &[Question {
                    kind: Kind::Noul,
                    text: "Covered?".into(),
                    options: vec![],
                }],
            );
            assert_eq!(
                answers[0].decoded == Decoded::Noul(true),
                self.0 != JudgeMode::Off
            );
            DirectPipeline.turn(turn, prompt).await
        })
    }
}

#[tokio::test]
async fn judge_arms_survive_prompt_reload_and_record_remote_and_fallback_tiers() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out, home) = fixture(temp.path());
    grant_judge_consent(&home);
    let mut opts = options(&out);
    opts.runs = Some(1);
    opts.arms = vec![Arm::JudgeOff, Arm::JudgeRemote, Arm::Baseline];
    let mut n = 0;
    let rows = run(&tasks, &opts, |root| {
        let mut p = prepared(&home, root, true);
        p.settings.workflow.roles.judge = vec!["scripted/scripted-1".parse().unwrap()];
        let expected = [JudgeMode::Off, JudgeMode::Remote, JudgeMode::Auto][n];
        n += 1;
        let inner = builder(100, Some(0.01));
        Ok((
            p,
            Some(Box::new(move |b| {
                inner(b);
                assert_eq!(b.get::<Asker>().unwrap().judge_status().mode, expected);
                b.get::<Asker>().unwrap().set_remote(Arc::new(FixtureJudge));
                b.pipeline(Arc::new(JudgeProbe(expected)));
            })),
        ))
    })
    .await
    .unwrap();
    assert!(rows.iter().all(|r| r.outcome == Outcome::Passed));
    assert!(rows[0].judge_tiers.fallback > 0);
    assert_eq!(rows[0].judge_tiers.remote, 0);
    for row in &rows[1..] {
        assert!(row.judge_tiers.remote > 0);
        assert_eq!(row.judge_tiers.scripted, 0);
        assert!(row.roles.iter().any(|r| r.agent_type == "judge"));
    }
    let report = fs::read_to_string(&out).unwrap();
    assert!(report.contains("Judge remote | Judge scripted | Judge fallback"));
    let restored = bench_resume::load(&out).unwrap();
    assert_eq!(
        restored.rows[1].judge_tiers.remote,
        rows[1].judge_tiers.remote
    );
}

#[tokio::test]
async fn remote_arm_requires_both_model_and_consent_and_checks_judge_price() {
    let _serial = SERIAL.lock().await;
    let temp = tempfile::tempdir().unwrap();
    let (tasks, out, home) = fixture(temp.path());
    let mut opts = options(&out);
    opts.arms = vec![Arm::JudgeRemote];
    for (model, consent) in [(false, false), (false, true), (true, false), (true, true)] {
        let error = run(&tasks, &opts, |root| {
            let mut p = prepared(&home, root, true);
            p.settings.config.judge.consent.google = consent;
            p.settings.config.judge.consent.jev = consent;
            if model {
                p.settings.workflow.roles.judge = vec!["fixture/judge".parse().unwrap()];
            }
            Ok((
                p,
                Some(Box::new(|_| {
                    panic!("invalid remote arm must not open a session")
                })),
            ))
        })
        .await
        .unwrap_err()
        .to_string();
        assert!(
            error.contains(if model && consent {
                "unpriced bench models: fixture/judge"
            } else {
                "judge-remote requires"
            }),
            "{error}"
        );
        assert!(!out.exists() && !bench_resume::record_path(&out).exists());
    }
}

#[test]
fn repeat_metrics_round_trip_and_legacy_records_default_to_no_samples() {
    let mut row = LiveRow::empty("tiny", Arm::JudgeRemote, 1, 1.0);
    row.ttft_ms = vec![10, 20];
    row.roles = vec![RoleUsage {
        agent_type: "judge".into(),
        model: "fixture/judge".into(),
        tokens: 30,
        cost_usd: 0.1,
        unpriced_calls: 1,
    }];
    row.judge_tiers = JudgeCounts {
        remote: 2,
        scripted: 3,
        fallback: 4,
    };
    let value = serde_json::to_value(RowRecord::from(&row)).unwrap();
    let restored: RowRecord = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(
        serde_json::to_value(LiveRow::from(restored)).unwrap(),
        serde_json::to_value(&row).unwrap()
    );
    let mut legacy = value;
    for field in ["ttft_ms", "roles", "judge_tiers"] {
        legacy.as_object_mut().unwrap().remove(field);
    }
    let restored: LiveRow = serde_json::from_value::<RowRecord>(legacy).unwrap().into();
    assert!(restored.ttft_ms.is_empty() && restored.roles.is_empty());
    assert_eq!(
        (
            restored.judge_tiers.remote,
            restored.judge_tiers.scripted,
            restored.judge_tiers.fallback
        ),
        (0, 0, 0)
    );
}
