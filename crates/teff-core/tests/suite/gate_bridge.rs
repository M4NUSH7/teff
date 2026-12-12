use crate::loop_common;
use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use teff_core::context::{DynamicSection, TurnInfo, TurnPart};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::gate::{DecisionSink, GateBridge, Outcome};
use teff_core::hooks::{Hook, HookEvent, HookKind, HookReply};
use teff_core::protocol::{Event, Role};
use teff_core::session::{Approvals, SessionOptions, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_gate::ask::{Asker, Use};
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::{Attempt, GateResult};
use teff_gate::protocol::{Answer, Decoded};

#[tokio::test]
async fn repeated_task_outcome_only_updates_the_latest_plan_and_its_reviews() {
    struct RepeatedPlans;
    impl Pipeline for RepeatedPlans {
        fn turn<'a>(&'a self, t: &'a mut Turn<'_>, prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
            Box::pin(async move {
                let gate = t.get::<GateBridge>().unwrap();
                let task = task();
                let plan = Plan { decisions: Vec::new(), understanding: prompt.clone(), tasks: vec![task.clone()] };
                for _ in 0..2 {
                    gate.plan(t, &prompt, &plan, Attempt::default()).await;
                    gate.review(t, &task, Attempt::default()).await;
                }
                gate.set_outcome("T1", Outcome::Success, None);
                t.db().flush()?;
                let outcomes = t.db().read(|c| {
                    let mut query = c.prepare("SELECT outcome FROM gate_decisions WHERE phase IN ('plan','review') ORDER BY rowid")?;
                    Ok(query.query_map([], |r| r.get::<_, Option<String>>(0))?.collect::<Result<Vec<_>, _>>()?)
                })?;
                assert_eq!(outcomes, vec![None, None, Some("success".into()), Some("success".into())]);
                Ok(())
            })
        }
    }
    let env = Env::new();
    configure(&env, false);
    let (mut front, handle) = teff_core::testing::engine_with(
        &env.root, ScriptedProvider::new(vec![]), Approvals::DenyAll,
        |b| { b.pipeline(Arc::new(RepeatedPlans)); },
    );
    started(&mut front).await;
    run_turn(&mut front, "component").await;
    finish(front, handle).await;
}

#[tokio::test]
async fn a_commands_task_counts_its_write_set_files_as_changed() {
    struct Review;
    impl Pipeline for Review {
        fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
            Box::pin(async move {
                let gate = t.get::<GateBridge>().unwrap();
                let mut with_commands = task();
                with_commands.write_set = vec!["a.txt".into(), "missing.txt".into(), "dir/".into()];
                with_commands.commands = vec!["python gen.py".into()];
                gate.review(t, &with_commands, Attempt::default()).await;
                let mut plain = task();
                plain.id = "T2".into();
                plain.write_set = vec!["a.txt".into()];
                gate.review(t, &plain, Attempt::default()).await;
                Ok(())
            })
        }
    }
    let env = Env::new();
    configure(&env, false);
    std::fs::write(env.root.join("a.txt"), "made by the command").unwrap();
    std::fs::create_dir_all(env.root.join("dir")).unwrap();
    let (mut front, handle) = teff_core::testing::engine_with(
        &env.root, ScriptedProvider::new(vec![]), Approvals::DenyAll,
        |b| { b.pipeline(Arc::new(Review)); },
    );
    started(&mut front).await;
    run_turn(&mut front, "component").await;
    finish(front, handle).await;
    let db = env.db();
    db.flush().unwrap();
    let changed = |task: &str| -> Value {
        db.read(|c| {
            let evidence: String = c.query_row("SELECT evidence FROM gate_decisions WHERE phase='review' AND task_id=?1", [task], |r| r.get(0))?;
            Ok(serde_json::from_str::<Value>(&evidence).unwrap()["changed"].clone())
        })
        .unwrap()
    };
    assert_eq!(changed("T1"), json!(["a.txt"]), "only the existing file of a commands task counts");
    assert_eq!(changed("T2"), json!([]), "a task without commands records only what was touched");
}

fn configure(env: &Env, checks: bool) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        "[judge]\nmode='off'\n[plan]\nenforce=false\n[permissions]\nmode='auto'\nask=[]\n",
    )
    .unwrap();
    if checks {
        std::fs::write(
            env.home().join("workflow.json"),
            json!({"checks":{"typecheck":"echo typecheck","lint":"echo lint"},"output":{"narration":"keep"}}).to_string(),
        )
        .unwrap();
    }
}
fn task() -> TaskPlan {
    TaskPlan {
        id: "T1".into(),
        title: "component".into(),
        steps: vec!["update a component".into()],
        write_set: vec!["a.txt".into()],
        verification: vec!["echo verify".into()],
        requirements: vec!["a component".into()],
        files: vec!["a.txt".into()],
        est_lines: 20,
        ..Default::default()
    }
}
fn scripted() -> Asker {
    Asker::scripted(Arc::new(|use_, _, qs| {
        qs.iter()
            .map(|_| Answer {
                probabilities: vec![if use_ == Use::Narration { 0.98 } else { 0.9 }],
                decoded: if use_ == Use::Narration {
                    Decoded::Choice(0)
                } else {
                    Decoded::Noul(true)
                },
                checkpoint: "fixture".into(),
                cached: false,
            })
            .collect()
    }))
}
#[derive(Default)]
struct Seen(Mutex<Vec<String>>);
impl Hook for Seen {
    fn name(&self) -> &str {
        "gate-observer"
    }
    fn wants(&self, k: HookKind, _t: Option<&str>) -> bool {
        k == HookKind::GateResult
    }
    fn run<'a>(&'a self, e: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            if let HookEvent::GateResult { stage, .. } = e {
                self.0.lock().unwrap().push(stage.clone());
            }
            HookReply::default()
        })
    }
}
struct GateRun {
    results: Arc<Mutex<Vec<GateResult>>>,
    no_checks: bool,
}
impl Pipeline for GateRun {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let gate = t.get::<GateBridge>().unwrap();
            let mut task = task();
            if self.no_checks {
                task.verification.clear();
                task.requirements.clear();
                for _ in 0..2 {
                    let r = gate.review(t, &task, Attempt::default()).await;
                    self.results.lock().unwrap().push(r);
                }
                return Ok(());
            }
            let plan = Plan {
                decisions: Vec::new(),
                understanding: "update component".into(),
                tasks: vec![task.clone()],
            };
            let r = gate.plan(t, &prompt, &plan, Attempt::default()).await;
            self.results.lock().unwrap().push(r);
            {
                let (agent, io) = t.split();
                agent.run(prompt.clone(), io).await?;
            }
            let r = gate.review(t, &task, Attempt::default()).await;
            self.results.lock().unwrap().push(r);
            gate.set_outcome(&task.id, Outcome::Success, Some("verified"));
            let info = TurnInfo {
                session: t.session().clone(),
                turn: t.number(),
                role: Role::Orchestrator,
                prompt,
                context_used: 0.0,
                write_set: false,
            };
            assert_eq!(gate.section(), DynamicSection::Gate);
            assert_eq!(
                gate.render(&info).await.unwrap(),
                gate.last().unwrap().to_prompt_json()
            );
            Ok(())
        })
    }
}

#[tokio::test]
async fn gate_bridge_stores_decisions_answers_outcomes_events_hooks_and_touched_evidence() {
    let env = Env::new();
    configure(&env, true);
    std::fs::write(
        env.root.join("Cargo.lock"),
        "[[package]]\nname='dep'\nversion='1.2.3'\n",
    )
    .unwrap();
    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let (settings, root, prepared_folder) = (
        Arc::new(prepared.settings.clone()),
        prepared.project.root.clone(),
        prepared.folder.clone(),
    );
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "I will change the component.",
            &[("w", "write", json!({"path":"a.txt","content":"component"}))],
        ),
        text_reply("changed"),
    ]);
    let results = Arc::new(Mutex::new(vec![]));
    let got = results.clone();
    let observer = Arc::new(Seen::default());
    let seen = observer.clone();
    let options = SessionOptions {
        approvals: Approvals::Interactive,
        builder: Some(Box::new(move |b| {
            let db = b.db().unwrap().clone();
            let sink = Arc::new(DecisionSink::new(db.clone()));
            let gate = Arc::new(GateBridge::new(
                Arc::new(scripted().with_sink(sink.clone())),
                db,
                b.index().cloned(),
                b.get(),
                settings,
                root,
                prepared_folder,
                sink,
                b.facts().unwrap().clone(),
            ));
            b.put(gate.clone());
            b.hook(gate.clone());
            b.turn_part(gate);
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
            b.hook(observer);
            b.pipeline(Arc::new(GateRun {
                results: got,
                no_checks: false,
            }));
        })),
        ..Default::default()
    };
    let (mut front, handle) = teff_core::session::open(prepared, options).unwrap();
    started(&mut front).await;
    let events = run_turn(&mut front, "component").await;
    finish(front, handle).await;
    assert_eq!(seen.0.lock().unwrap().as_slice(), ["plan", "review"]);
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Gate { .. }))
            .count(),
        2
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e,Event::Status {verb,..} if verb=="checking"))
            .count(),
        3
    );
    let rs = results.lock().unwrap();
    assert!(rs.iter().all(|r| r.verdict == teff_gate::GateVerdict::Yes));
    assert!(rs[0].evidence_refs.contains(&"Cargo.lock".into()));
    let db = env.db();
    db.flush().unwrap();
    db.read(|c| {
        let rows:i64=c.query_row("SELECT count(*) FROM gate_decisions WHERE outcome='success' AND outcome_notes='verified' AND task_id='T1'",[],|r|r.get(0))?;assert_eq!(rows,2);
        let answers:i64=c.query_row("SELECT count(*) FROM judge_answers a JOIN gate_decisions g ON a.gate_decision_id=g.id WHERE a.probabilities='[0.9]' AND g.outcome='success'",[],|r|r.get(0))?;assert_eq!(answers,3);
        let evidence:String=c.query_row("SELECT evidence FROM gate_decisions WHERE phase='review'",[],|r|r.get(0))?;let evidence:Value=serde_json::from_str(&evidence).unwrap();
        assert_eq!(evidence["changed"],json!(["a.txt"]));assert!(evidence["diff_summary"].as_str().unwrap().contains("+1 -0"));
        let narration:i64=c.query_row("SELECT count(*) FROM turn_facts WHERE json_extract(detail,'$.narration_judge')>0",[],|r|r.get(0))?;assert_eq!(narration,1);
        Ok(())
    }).unwrap();
}
struct GateSection;
impl Pipeline for GateSection {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let gate = t.get::<GateBridge>().unwrap();
            let plan = Plan { decisions: Vec::new(), understanding: "update component".into(), tasks: vec![task()] };
            gate.plan(t, &prompt, &plan, Attempt::default()).await;
            let info = |role| TurnInfo {
                session: t.session().clone(),
                turn: t.number(),
                role,
                prompt: prompt.clone(),
                context_used: 0.0,
                write_set: false,
            };
            let json = gate.last().unwrap().to_prompt_json();
            assert_eq!(gate.render(&info(Role::Implementor)).await, None);
            assert_eq!(gate.render(&info(Role::Orchestrator)).await, Some(json));
            Ok(())
        })
    }
}

#[tokio::test]
async fn the_gate_section_is_only_for_the_orchestrator() {
    let env = Env::new();
    configure(&env, true);
    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let (settings, root, prepared_folder) = (
        Arc::new(prepared.settings.clone()),
        prepared.project.root.clone(),
        prepared.folder.clone(),
    );
    let script = ScriptedProvider::new(vec![text_reply("done")]);
    let options = SessionOptions {
        approvals: Approvals::Interactive,
        builder: Some(Box::new(move |b| {
            let db = b.db().unwrap().clone();
            let sink = Arc::new(DecisionSink::new(db.clone()));
            let gate = Arc::new(GateBridge::new(
                Arc::new(scripted().with_sink(sink.clone())),
                db,
                b.index().cloned(),
                b.get(),
                settings,
                root,
                prepared_folder,
                sink,
                b.facts().unwrap().clone(),
            ));
            b.put(gate.clone());
            b.turn_part(gate);
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
            b.pipeline(Arc::new(GateSection));
        })),
        ..Default::default()
    };
    let (mut front, handle) = teff_core::session::open(prepared, options).unwrap();
    started(&mut front).await;
    let events = run_turn(&mut front, "component").await;
    finish(front, handle).await;
    assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })), "{events:?}");
}

#[tokio::test]
async fn gate_no_checks_note_once_per_session_and_review_skips_hard_checks() {
    let env = Env::new();
    configure(&env, false);
    let results = Arc::new(Mutex::new(vec![]));
    let got = results.clone();
    let (mut front, handle) = teff_core::testing::engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        move |b| {
            b.pipeline(Arc::new(GateRun {
                results: got,
                no_checks: true,
            }));
        },
    );
    started(&mut front).await;
    run_turn(&mut front, "check").await;
    finish(front, handle).await;
    let rs = results.lock().unwrap();
    assert_eq!(rs.len(), 2);
    assert!(
        rs.iter()
            .all(|r| r.hard.is_empty() && r.verdict == teff_gate::GateVerdict::Yes)
    );
    assert!(rs[0].notes.contains(&teff_gate::checks::NO_CHECKS.into()));
    assert!(!rs[1].notes.contains(&teff_gate::checks::NO_CHECKS.into()));
}

#[tokio::test]
async fn gate_without_models_has_no_warning_and_no_stderr() {
    const CHILD: &str = "TEFF_GATE_WARNING_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = format!("{}::gate_without_models_has_no_warning_and_no_stderr", module_path!().split_once("::").map_or(module_path!(), |(_, m)| m));
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                name.as_str(),
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("running 1 test"), "{stdout}");
        assert!(
            output.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let env = Env::new();
    configure(&env, false);
    std::fs::write(
        env.home().join("config.toml"),
        "[judge]\nmode='auto'\n[plan]\nenforce=false\n",
    )
    .unwrap();
    assert!(!env.home().join("models").exists());
    let slot = Arc::new(Mutex::new(None));
    let got = slot.clone();
    let (mut front, handle) = teff_core::testing::engine_with(
        &env.root,
        ScriptedProvider::new(vec![text_reply("one"), text_reply("two")]),
        Approvals::Interactive,
        move |b| {
            *got.lock().unwrap() = b.get::<Asker>();
        },
    );
    let (session, _) = started(&mut front).await;
    let ask = slot.lock().unwrap().take().unwrap();
    for _ in 0..2 {
        ask.ask(
            Use::NeedsPlan,
            &teff_gate::protocol::Card {
                text: "prompt: hello".into(),
            },
            &[teff_gate::protocol::Question {
                kind: teff_gate::protocol::Kind::Choice,
                text: "Need?".into(),
                options: vec!["yes".into(), "no".into()],
            }],
        );
    }
    let mut events = run_turn(&mut front, "one").await;
    events.extend(run_turn(&mut front, "two").await);
    finish(front, handle).await;
    let warnings: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } if text.starts_with("warning  gate:") => Some(text),
            _ => None,
        })
        .collect();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(
        env.db()
            .read(|c| Ok(c.query_row(
                "SELECT count(*) FROM errors WHERE session_id=?1 AND code='gate_warning'",
                [&session.0],
                |row| row.get::<_, i64>(0)
            )?))
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn gate_off_has_no_judge_no_warmup_and_no_depth_answer() {
    let env = Env::new();
    configure(&env, false);
    std::fs::write(
        env.home().join("config.toml"),
        "[judge]\nmode='off'\n[plan]\nenforce=true\n",
    )
    .unwrap();
    let slot = Arc::new(Mutex::new(None));
    let got = slot.clone();
    let script = ScriptedProvider::new(vec![text_reply("hello")]);
    let (mut front, handle) =
        teff_core::testing::engine_with(&env.root, script, Approvals::Interactive, move |b| {
            assert!(!b.get::<Asker>().unwrap().available());
            assert!(!b.get::<GateBridge>().unwrap().asker().available());
            *got.lock().unwrap() = b.get::<teff_core::plan_gate::PlanGate>();
        });
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "hello").await;
    finish(front, handle).await;
    assert!(
        slot.lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .decision(&session, 1)
            .unwrap()
            .judge
            .is_none()
    );
    let db = env.db();
    assert_eq!(
        db.read(|c| Ok(c.query_row(
            "SELECT count(*) FROM judge_answers WHERE use_no=1",
            [],
            |r| r.get::<_, i64>(0)
        )?))
        .unwrap(),
        0
    );
}

#[tokio::test]
async fn gate_consent_without_a_judge_model_installs_no_depth_oracle() {
    let env = Env::new();
    configure(&env, false);
    std::fs::write(
        env.home().join("config.toml"),
        "[judge]\nconsent.google=true\nconsent.jev=true\n[plan]\njudge_wait_ms=2000\n",
    )
    .unwrap();
    let slot = Arc::new(Mutex::new(None));
    let got = slot.clone();
    let (mut front, handle) = teff_core::testing::engine_with(
        &env.root,
        ScriptedProvider::new(vec![text_reply("hello")]),
        Approvals::Interactive,
        move |b| {
            // Consent alone adds no tier: the depth question is never asked.
            assert!(!b.get::<Asker>().unwrap().available());
            assert!(!b.get::<Asker>().unwrap().has_remote());
            *got.lock().unwrap() = b.get::<teff_core::plan_gate::PlanGate>();
        },
    );
    let (session, _) = started(&mut front).await;
    run_turn(&mut front, "hello").await;
    finish(front, handle).await;
    let gate = slot.lock().unwrap().take().unwrap();
    let decision = gate.decision(&session, 1).unwrap();
    assert!(decision.judge.is_none());
    assert_eq!(
        env.db()
            .read(|c| Ok(c.query_row(
                "SELECT count(*) FROM judge_answers WHERE use_no=1",
                [],
                |r| r.get::<_, i64>(0)
            )?))
            .unwrap(),
        0
    );
}

struct InstalledOracles;
impl Pipeline for InstalledOracles {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        _prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            use teff_core::permission::{PermissionRequest, Permissions, Verdict};
            use teff_core::tool::{Action, ActionKind};
            let policy = t.get::<teff_core::policy::Policy>().unwrap();
            let mut action = Action::new(ActionKind::Shell, "classify only");
            action.command = Some("gate-fixture-command".into());
            let input = json!({"command":"gate-fixture-command"});
            let actions = [action];
            let req = PermissionRequest {
                tool: "shell",
                input: &input,
                actions: &actions,
                role: Role::Orchestrator,
                mode: teff_core::protocol::PermissionMode::Auto,
                root: &t.shared().root,
                write_set: None,
                hook: None,
            };
            assert!(matches!(policy.check(&req).await, Verdict::Ask { .. }));
            let sot = t.get::<teff_core::sot::SotState>().unwrap();
            let item = teff_core::sot::AssignItem {
                kind: teff_core::sot::ItemKind::File,
                reference: "a.txt".into(),
                path: Some("a.txt".into()),
                text: "component".into(),
                symbols: vec![],
            };
            assert_eq!(sot.assign(&item).await, None);
            Ok(())
        })
    }
}
#[tokio::test]
async fn gate_risk_and_vocabulary_oracles_store_their_answers_without_a_judge() {
    let env = Env::new();
    configure(&env, false);
    std::fs::write(env.home().join("config.toml"),
        "[judge]\nmode='auto'\n[plan]\nenforce=false\n[permissions]\nmode='auto'\nask=[]\n").unwrap();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::write(
        env.root.join(".teff/sot.toml"),
        "[[keyword]]\nname='UI'\ndescription='components'\n",
    )
    .unwrap();
    let (mut front, handle) = teff_core::testing::engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        |b| {
            // No tier installs the oracles, so wire them by hand; each answer is the fallback.
            let ask = b.get::<Asker>().unwrap();
            b.get::<teff_core::policy::Policy>()
                .unwrap()
                .set_risk_oracle(Arc::new(teff_core::gate::oracles::AskerRisk(ask.clone())));
            b.get::<teff_core::sot::SotState>()
                .unwrap()
                .set_oracle(Arc::new(teff_core::gate::oracles::AskerKeyword(ask)));
            b.pipeline(Arc::new(InstalledOracles));
        },
    );
    started(&mut front).await;
    run_turn(&mut front, "classify").await;
    finish(front, handle).await;
    let uses: Vec<i32> = env
        .db()
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT use_no FROM judge_answers WHERE use_no IN (11,16) ORDER BY use_no",
            )?;
            Ok(stmt
                .query_map([], |r| r.get(0))?
                .collect::<Result<_, _>>()?)
        })
        .unwrap();
    assert_eq!(uses, [11, 16]);
}

#[tokio::test]
async fn gate_without_local_models_keeps_unknown_shell_commands_in_auto_mode() {
    use teff_core::protocol::ApprovalDecision;
    for local in ["off", "auto"] {
        for approvals in [Approvals::Interactive, Approvals::DenyAll] {
            let env = Env::new();
            configure(&env, false);
            std::fs::write(env.home().join("config.toml"), format!(
                "[judge]\nmode='{local}'\n[plan]\nenforce=false\n[permissions]\nmode='auto'\nask=[]\n"
            )).unwrap();
            assert!(!env.home().join("models").exists());
            std::fs::create_dir_all(env.root.join(".teff")).unwrap();
            std::fs::write(
                env.root.join(".teff/sot.toml"),
                "[[keyword]]\nname='UI'\ndescription='components'\n",
            )
            .unwrap();
            let slot = Arc::new(Mutex::new(None));
            let got = slot.clone();
            let script = ScriptedProvider::new(vec![
                tool_reply(
                    "",
                    &[(
                        "unknown",
                        "shell",
                        json!({"command":"gate-fixture-command"}),
                    )],
                ),
                text_reply("finished"),
            ]);
            let (mut front, handle) =
                teff_core::testing::engine_with(&env.root, script, approvals, move |b| {
                    assert!(!b.get::<Asker>().unwrap().available());
                    *got.lock().unwrap() = b.get::<teff_core::sot::SotState>();
                });
            started(&mut front).await;
            let sot = slot.lock().unwrap().take().unwrap();
            assert_eq!(
                sot.assign(&teff_core::sot::AssignItem {
                    kind: teff_core::sot::ItemKind::File,
                    reference: "a.txt".into(),
                    path: Some("a.txt".into()),
                    text: "component".into(),
                    symbols: vec![],
                })
                .await,
                None
            );
            prompt(&mut front, "run the command").await;
            let events = until(&mut front, |e| {
                matches!(e, Event::ApprovalRequested { .. } | Event::TurnEnded { .. })
            })
            .await;
            let asked = events.iter().find_map(|e| match e {
                Event::ApprovalRequested { request, .. } => Some(request.clone()),
                _ => None,
            });
            if let Some(request) = &asked {
                approve(&mut front, request, ApprovalDecision::Deny).await;
                until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
            }
            finish(front, handle).await;
            assert!(asked.is_none(), "{local}: {events:?}");
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, Event::ToolStarted { .. })),
                "{local}: {events:?}"
            );
            assert!(
                events.iter().any(|e| matches!(
                    e,
                    Event::ToolFinished {
                        status: teff_core::protocol::ToolStatus::Failed,
                        ..
                    }
                )),
                "the unknown program must be attempted, not denied: {local}: {events:?}"
            );
            assert_eq!(
                env.db()
                    .read(|c| Ok(c.query_row(
                        "SELECT count(*) FROM judge_answers WHERE use_no IN (11,16)",
                        [],
                        |r| r.get::<_, i64>(0)
                    )?))
                    .unwrap(),
                0
            );
        }
    }
}

#[tokio::test]
async fn gate_coverage_answer_joins_its_decision() {
    let env = Env::new();
    configure(&env, true);
    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let (settings, root, prepared_folder) = (
        Arc::new(prepared.settings.clone()),
        prepared.project.root.clone(),
        prepared.folder.clone(),
    );
    let results = Arc::new(Mutex::new(vec![]));
    let options = SessionOptions {
        approvals: Approvals::DenyAll,
        builder: Some(Box::new(move |b| {
            let db = b.db().unwrap().clone();
            let sink = Arc::new(DecisionSink::new(db.clone()));
            let ask = Arc::new(scripted().with_sink(sink.clone()));
            let gate = Arc::new(GateBridge::new(
                ask,
                db,
                b.index().cloned(),
                b.get(),
                settings,
                root,
                prepared_folder,
                sink,
                b.facts().unwrap().clone(),
            ));
            b.put(gate);
            b.models(Arc::new(StaticModels::new(Arc::new(
                ScriptedProvider::new(vec![text_reply("checked")]),
            ))));
            b.pipeline(Arc::new(GateRun {
                results,
                no_checks: false,
            }));
        })),
        ..Default::default()
    };
    let (mut front, handle) = teff_core::session::open(prepared, options).unwrap();
    started(&mut front).await;
    run_turn(&mut front, "component").await;
    finish(front, handle).await;
    let joined:i64=env.db().read(|c|Ok(c.query_row("SELECT count(*) FROM judge_answers a JOIN gate_decisions g ON g.id=a.gate_decision_id WHERE a.use_no=2 AND json_array_length(a.probabilities)>0",[],|r|r.get(0))?)).unwrap();
    assert!(joined > 0);
}
