use crate::loop_common;
use crate::policy_common;
use crate::skills_support;

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use loop_common::{Env, finish, run_turn, started};
use serde_json::json;
use teff_core::context::TurnInfo;
use teff_core::contract::{Contract, ContractBook, DeviationGate, Outcome};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::gate::{
    GateBridge,
    oracles::{AskerKeyword, AskerRisk},
};
use teff_core::mailbox::Mailbox;
use teff_core::overrides::{AskerIntent, IntentOracle, IntentRequest};
use teff_core::protocol::{
    AgentId, CallId, DecidedBy, Decision, Event, PermissionMode, Role, SessionId,
};
use teff_core::run_audit::{ActionRow, steps::AskerSteps};
use teff_core::session::Approvals;
use teff_core::skills::{Armed, InvocationLog, SkillMatcher, Skills};
use teff_core::sot::{AssignItem, ItemKind, SotState, Vocabulary};
use teff_core::subagents::{Manager, SpawnRequest, SubRole};
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};
use teff_core::tool::{ToolCx, WriteSet};
use teff_gate::ask::Asker;
use teff_gate::evidence::{MemoryRef, PlanEvidence, ReviewEvidence};
use teff_gate::judge::JudgeMode;
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::{Attempt, GateConfig, GateVerdict, Severity, plan_gate, review_gate};

const WAIT: Duration = Duration::from_secs(15);

async fn bounded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(WAIT, future)
        .await
        .expect("fallback timed out")
}

fn off() -> Arc<Asker> {
    let asker = Asker::scripted(Arc::new(|_, _, _| panic!("mode off must never ask a tier")));
    asker.set_mode(JudgeMode::Off);
    assert!(!asker.has_model_tier());
    Arc::new(asker)
}

fn task() -> TaskPlan {
    TaskPlan {
        id: "T1".into(),
        title: "update component".into(),
        steps: vec!["update component".into()],
        write_set: vec!["src/a.rs".into()],
        verification: vec!["check".into()],
        requirements: vec!["a component".into()],
        ..Default::default()
    }
}

fn evidence() -> PlanEvidence {
    PlanEvidence {
        request: "a component".into(),
        plan: Plan {
            decisions: Vec::new(),
            understanding: "a component".into(),
            tasks: vec![task()],
        },
        checks_configured: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn shell_risk_off_follows_the_fixed_rules() {
    bounded(async {
        let harness = policy_common::Harness::new();
        harness.policy.set_risk_oracle(Arc::new(AskerRisk(off())));
        let verdict = policy_common::check(
            &harness.policy,
            PermissionMode::Yolo,
            &[policy_common::shell("mystery")],
            "shell",
            &harness.root,
            &policy_common::input(),
        )
        .await;
        // With decisions off the oracle is ignored, so the answer is the one of a policy without an oracle.
        let plain = policy_common::Harness::new();
        let fixed = policy_common::check(
            &plain.policy,
            PermissionMode::Yolo,
            &[policy_common::shell("mystery")],
            "shell",
            &plain.root,
            &policy_common::input(),
        )
        .await;
        assert!(!policy_common::is_ask(&verdict), "{verdict:?}");
        assert_eq!(format!("{verdict:?}"), format!("{fixed:?}"));
    })
    .await;
}

#[tokio::test]
async fn sot_keyword_off_records_an_untagged_item() {
    bounded(async {
        let env = Env::new();
        let db = Arc::new(env.db());
        let state = SotState::new(
            env.root.clone(),
            Vocabulary::default(),
            Some(db.clone()),
            None,
        );
        state.set_oracle(Arc::new(AskerKeyword(off())));
        let item = AssignItem {
            kind: ItemKind::File,
            reference: "src/a.rs".into(),
            path: Some("src/a.rs".into()),
            text: "component".into(),
            symbols: vec![],
        };
        assert_eq!(state.assign(&item).await, None);
        db.flush().unwrap();
        let count = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT count(*) FROM sot_untagged WHERE kind='file' AND ref='src/a.rs'",
                    [],
                    |r| r.get::<_, i64>(0),
                )?)
            })
            .unwrap();
        assert_eq!(count, 1);
    })
    .await;
}

#[test]
fn coverage_off_marks_the_requirement_missing() {
    let result = plan_gate(
        &evidence(),
        &GateConfig::default(),
        Attempt::default(),
        &off(),
    );
    assert!(
        result
            .soft
            .iter()
            .any(|c| c.name == "coverage" && c.score.is_none())
    );
    assert!(
        result
            .missing
            .iter()
            .any(|m| m.check == "coverage" && m.detail.starts_with("judge unsure:"))
    );
}

#[test]
fn scope_off_marks_the_scope_missing() {
    let result = plan_gate(
        &evidence(),
        &GateConfig::default(),
        Attempt::default(),
        &off(),
    );
    assert!(
        result
            .soft
            .iter()
            .any(|c| c.name == "scope" && c.score.is_none())
    );
    assert!(
        result
            .missing
            .iter()
            .any(|m| m.check == "scope" && m.detail.starts_with("judge unsure:"))
    );
}

#[test]
fn contradiction_off_is_a_low_severity_conflict() {
    let mut ev = evidence();
    ev.memories.insert(
        "T1".into(),
        vec![MemoryRef {
            id: "D1".into(),
            content: "keep the component".into(),
            kind: "decision".into(),
            tags: vec![],
        }],
    );
    let result = plan_gate(&ev, &GateConfig::default(), Attempt::default(), &off());
    assert_eq!(result.conflicts.len(), 1);
    assert_eq!(result.conflicts[0].severity, Severity::Low);
    assert_eq!(result.verdict, GateVerdict::Yes);
}

#[test]
fn requirement_off_leaves_the_decision_to_the_reviewer() {
    let ev = ReviewEvidence {
        task: TaskPlan {
            verification: vec![],
            ..task()
        },
        typecheck: None,
        verification: vec![],
        lint: None,
        changed: vec![],
        diff_summary: "component updated".into(),
        sot: vec![],
        security: vec![],
        security_notes: vec![],
        quality: vec![],
        quality_notes: vec![],
    };
    let result = review_gate(&ev, &GateConfig::default(), Attempt::default(), &off());
    assert_eq!(result.verdict, GateVerdict::Yes);
    assert!(
        result
            .soft
            .iter()
            .any(|c| c.name == "requirement" && c.score.is_none())
    );
    assert!(result.missing.iter().any(|m| m.check == "requirement"));
    assert!(GateBridge::review_passes(&result));
}

#[test]
fn git_kind_off_defaults_to_a_feature_branch() {
    assert_eq!(
        teff_core::git::kind::decide(Some(&off()), &evidence().plan),
        "feature"
    );
}

#[tokio::test]
async fn override_intent_off_does_not_authorise_an_override() {
    bounded(async {
        assert_eq!(
            AskerIntent(off())
                .authorises(IntentRequest {
                    user_text: "please change the component",
                    action: "write src/a.rs",
                    rule: "writes require approval",
                })
                .await,
            None
        );
    })
    .await;
}

#[test]
fn step_done_off_leaves_the_step_unjudged() {
    let judge = AskerSteps(off());
    let actions = [ActionRow {
        tool: "edit".into(),
        target: "src/a.rs".into(),
        ok: true,
    }];
    let verdicts = judge.batch(&task().steps, &actions);
    assert_eq!(verdicts.answer("update component"), None);
}

#[tokio::test]
async fn skill_off_names_candidates_without_loading_a_body() {
    bounded(async {
        let env = Env::new();
        let home = teff_store::TeffHome::at(env.home());
        skills_support::install_valid(&home);
        let (skills, warnings) = Skills::load(&home, &env.root, &["workflow-reference".to_string()]);
        assert!(warnings.is_empty(), "{warnings:?}");
        let matcher = SkillMatcher::new(
            Arc::new(skills),
            Some(off()),
            Arc::new(InvocationLog::new(None)),
            Arc::new(Armed::default()),
        );
        let info = TurnInfo {
            session: SessionId("s1".into()),
            turn: 1,
            role: Role::Orchestrator,
            prompt: "my healthcheck and dockerfile entrypoint are failing".into(),
            context_used: 0.0,
            write_set: false,
        };
        assert_eq!(
            matcher.build(&info).await,
            Some("possibly relevant skills: docker-compose; load with the skill tool".into())
        );
    })
    .await;
}

fn configure(env: &Env) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "[judge]\nmode='off'\n[plan]\nenforce=false\njudge_wait_ms=0\n[permissions]\nmode='manual'\nask=[]\nallow=['spawn(*)','read(*)','search(*)','echo(*)']\n").unwrap();
}

fn assert_engine_off(asker: &Asker) {
    assert_eq!(asker.judge_status().mode, JudgeMode::Off);
    assert!(!asker.has_model_tier());
}

#[tokio::test]
async fn narration_off_counts_tool_text_as_a_finding() {
    bounded(async {
        let env = Env::new();
        configure(&env);
        // The default `output.narration = "strip"` drops tool-call text before it is stored; keep it so the use has text to judge.
        std::fs::write(env.home().join("workflow.toml"), "[output]\nnarration = \"keep\"\n").unwrap();
        let script = ScriptedProvider::new(vec![
            tool_reply("I will inspect the component.", &[("e1", "echo", json!({"text":"component"}))]),
            text_reply("found the component"),
        ]);
        let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::DenyAll, |b| {
            assert_engine_off(b.get::<GateBridge>().unwrap().asker());
        });
        started(&mut front).await;
        let events = run_turn(&mut front, "what does the component do?").await;
        finish(front, handle).await;
        assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })), "{events:?}");
        assert_eq!(script.remaining(), 0);
        let db = env.db();
        db.flush().unwrap();
        let counts = db.read(|c| {
            let facts = c.query_row("SELECT count(*), coalesce(sum(json_extract(detail,'$.narration_judge')),0) FROM turn_facts WHERE json_extract(detail,'$.narration_judge') IS NOT NULL", [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
            let blocks = c.query_row("SELECT count(*) FROM messages WHERE role='assistant' AND content LIKE '%I will inspect the component.%' AND blocks IS NOT NULL", [], |r| r.get::<_, i64>(0))?;
            Ok((facts, blocks))
        }).unwrap();
        assert_eq!(counts.0, (1, 0));
        assert_eq!(counts.1, 1);
    }).await;
}

#[tokio::test]
async fn return_valid_off_keeps_a_successful_return_unverified() {
    bounded(async {
        let env = Env::new();
        configure(&env);
        let script = ScriptedProvider::new(vec![
            tool_reply("", &[("s1", "spawn", json!({"agents":[{"role":"explore","goal":"find the parser","context":[]}]}))]),
            text_reply(&json!({"files":["a.rs"],"snippets":[{"location":"a.rs:1","text":"fn a()"}],"summary":"found the parser"}).to_string()),
            text_reply("read the return and found the parser"),
        ]);
        let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::DenyAll, |b| {
            assert_engine_off(b.get::<GateBridge>().unwrap().asker());
        });
        started(&mut front).await;
        let events = run_turn(&mut front, "find the parser").await;
        finish(front, handle).await;
        assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })), "{events:?}");
        assert_eq!(script.remaining(), 0);
        let db = env.db();
        db.flush().unwrap();
        let runs = db.read(|c| {
            let mut q = c.prepare("SELECT ok, verified, ret FROM subagent_runs")?;
            Ok(q.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?, r.get::<_, String>(2)?)))?.collect::<Result<Vec<_>, _>>()?)
        }).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].0, runs[0].1), (1, Some(0)));
        assert!(runs[0].2.contains("found the parser"));
        let last = script.requests().pop().unwrap();
        assert!(format!("{:?}", last.messages).contains("found the parser"));
    }).await;
}

struct DeviationFallback;

impl Pipeline for DeviationFallback {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        _prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let book = t.get::<ContractBook>().unwrap();
            let mailbox = t.get::<Mailbox>().unwrap();
            mailbox.set_interactive(true);
            let manager = t.get::<Manager>().unwrap();
            let agent = AgentId("worker-1".into());
            let req = SpawnRequest {
                role: SubRole::Worker,
                task: None,
                goal: "update the component".into(),
                context: vec![],
                write_set: vec!["src/".into()],
                checks: vec![],
                commands: vec![],
                agent: None,
            };
            book.register(Contract::from_request(
                &agent,
                t.session(),
                &req,
                &["write".into()],
            ));
            assert!(manager.leases().try_acquire(
                &agent,
                &WriteSet {
                    entries: req.write_set.clone()
                }
            ));
            let gate = DeviationGate::new(
                off(),
                (*mailbox).clone(),
                book.clone(),
                t.settings().clone(),
                manager.leases(),
            );
            let (_cancel, cancel_rx) = tokio::sync::watch::channel(false);
            let cx = ToolCx {
                session: t.session().clone(),
                turn: t.number(),
                call: CallId("w1".into()),
                role: Role::Worker,
                agent: Some(agent.clone()),
                root: t.shared().root.clone(),
                folder: t.shared().folder.clone(),
                db: t.db().clone(),
                settings: t.settings().clone(),
                index: None,
                write_set: Some(Arc::new(WriteSet {
                    entries: req.write_set,
                })),
                cancel: cancel_rx,
                harness: teff_core::config::HarnessCell::default(),
                access: None,
                jobs: None,
            };
            let refusal = format!("outside write_set: {}", cx.root.join("docs/a.md").display());
            let input = json!({"path":"docs/a.md"});
            let answer = async {
                for _ in 0..500 {
                    if let Some(row) = mailbox.open(t.session()).into_iter().next() {
                        assert!(row.blocking);
                        let detail: serde_json::Value =
                            serde_json::from_str(row.detail.as_deref().unwrap()).unwrap();
                        assert_eq!(detail["judge"], "none");
                        assert!(book.get(&agent).unwrap().grants.is_empty());
                        mailbox
                            .answer(
                                row.id,
                                Decision::Deny,
                                "outside the brief",
                                DecidedBy::Orchestrator,
                            )
                            .unwrap();
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                panic!("no deviation message");
            };
            let (result, ()) = bounded(async {
                tokio::join!(
                    gate.on_write_refused(&cx, "write", &input, &refusal, None),
                    answer
                )
            })
            .await;
            assert!(
                matches!(result, Some(Outcome::Refuse { reason }) if reason.contains("outside the brief"))
            );
            assert!(book.get(&agent).unwrap().grants.is_empty());
            Ok(())
        })
    }
}

#[tokio::test]
async fn deviation_off_waits_for_the_orchestrator() {
    bounded(async {
        let env = Env::new();
        configure(&env);
        let (mut front, handle) = engine_with(
            &env.root,
            ScriptedProvider::new(vec![]),
            Approvals::DenyAll,
            |b| {
                b.pipeline(Arc::new(DeviationFallback));
            },
        );
        started(&mut front).await;
        let events = run_turn(&mut front, "update the component").await;
        finish(front, handle).await;
        assert!(
            !events.iter().any(|e| matches!(e, Event::Error { .. })),
            "{events:?}"
        );
    })
    .await;
}
