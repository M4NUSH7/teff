use super::*;
use crate::agent::{Agent, AgentSpec};
use crate::context::Prefix;
use crate::engine::{BuildInputs, CallGuard, Compactor, EngineBuilder, Turn, TurnIo};
use crate::facts::{Facts, TurnSummary};
use crate::hooks::{Hook, HookEvent, HookKind, HookReply};
use crate::protocol::{Event, Role, SessionId};
use crate::session::{Approvals, prepare_in};
use crate::testing::{ScriptedProvider, StaticModels};
use crate::tool::AgentInfo;
use futures_util::future::BoxFuture;
use serde_json::json;
use std::sync::Arc;
use std::time::{Duration, Instant};
use teff_gate::protocol::{Answer, Decoded};
use teff_provider::{Message, Part, Role as MsgRole};
use teff_store::{Db, TeffHome};

struct NoUtility(StaticModels);
impl crate::models::Models for NoUtility {
    fn pick(&self, role: Role) -> Result<crate::models::Picked, crate::models::PickError> {
        if role == Role::Utility {
            return Err(crate::models::PickError::NoModel {
                role,
                hint: "set utility".into(),
            });
        }
        crate::models::Models::pick(&self.0, role)
    }
    fn report(&self, _: &teff_provider::fallback::ModelKey, _: &teff_provider::ProviderError) {}
    fn price(
        &self,
        _: &teff_provider::fallback::ModelKey,
        _: &teff_provider::Usage,
    ) -> Option<f64> {
        None
    }
}

struct Fixture {
    _temp: tempfile::TempDir,
    shared: Arc<crate::engine::Shared>,
    agent: Agent,
}

fn fixture(ask: Option<Decoded>, hook: Option<Arc<dyn Hook>>) -> Fixture {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let prepared = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    let db = Arc::new(Db::open(&prepared.paths.memory_db()).unwrap());
    seed_session(&db, "parent", None);
    let facts = Arc::new(Facts::new(db.clone()));
    let mut b = EngineBuilder::new();
    if let Some(decoded) = ask {
        b.put(Arc::new(teff_gate::ask::Asker::scripted(Arc::new(
            move |use_, card, qs| {
                assert_eq!(use_, teff_gate::ask::Use::StaleResult);
                assert!(card.text.contains("task:"));
                assert!(card.text.contains("result:"));
                assert_eq!(qs[0].text, "still relevant");
                vec![Answer {
                    decoded,
                    probabilities: vec![],
                    checkpoint: "test".into(),
                    cached: false,
                }]
            },
        ))));
    }
    if let Some(hook) = hook {
        b.hook(hook);
    }
    let shared = b
        .finish(BuildInputs {
            models: Arc::new(NoUtility(StaticModels::new(Arc::new(
                ScriptedProvider::new(vec![]),
            )))),
            facts,
            db,
            settings: Arc::new(prepared.settings),
            root,
            folder: prepared.folder,
        })
        .unwrap()
        .shared;
    let agent = Agent::new(
        AgentSpec {
            role: Role::Orchestrator,
            info: AgentInfo {
                role: Role::Orchestrator,
                depth: 0,
                writes: true,
                mcp: vec![],
                skills: None,
            },
            session: SessionId("parent".into()),
            agent: None,
            write_set: None,
        },
        Prefix {
            system: String::new(),
            tools: vec![],
            session: String::new(),
            project: String::new(),
            pieces: vec![],
        },
        vec![],
        shared.clone(),
    );
    Fixture {
        _temp: temp,
        shared,
        agent,
    }
}

fn seed_session(db: &Db, id: &str, parent: Option<&str>) {
    let (id, parent) = (id.to_string(), parent.map(str::to_string));
    db.write(move |tx| {
        tx.execute("INSERT INTO sessions (id,parent_id,role,mode,output_style,created_at,updated_at) VALUES (?1,?2,'orchestrator','manual','efficient',0,0)", (id, parent))?;
        Ok(())
    }).unwrap();
}

fn seed_usage(db: &Db, session: &str, cost: Option<f64>, time: i64) {
    let session = session.to_string();
    db.write(move |tx| {
        tx.execute("INSERT INTO usage_log (id,session_id,turn,provider,model_requested,cost_usd,created_at) VALUES (lower(hex(randomblob(16))),?1,1,'test','test',?2,?3)", (session, cost, time))?;
        Ok(())
    }).unwrap();
}

fn io(
    turn: u32,
) -> (
    TurnIo,
    tokio::sync::mpsc::Receiver<Event>,
    tokio::sync::watch::Sender<bool>,
) {
    let (events, rx) = tokio::sync::mpsc::channel(128);
    let (cancel, watch) = tokio::sync::watch::channel(false);
    (
        TurnIo::detached(turn, events, watch, Approvals::DenyAll),
        rx,
        cancel,
    )
}

fn history(f: &mut Fixture) {
    for n in 1..=4 {
        f.agent
            .push_message(n, Message::user(format!("prompt {n}")))
            .unwrap();
        f.agent
            .push_message(
                n,
                Message {
                    role: MsgRole::Assistant,
                    parts: vec![
                        Part::Thinking {
                            text: Some(format!("private {n}")),
                            opaque: None,
                        },
                        Part::ToolCall {
                            id: format!("c{n}"),
                            name: "read".into(),
                            args: json!({"path":"file.rs"}),
                        },
                    ],
                },
            )
            .unwrap();
        f.agent
            .push_message(
                n,
                Message {
                    role: MsgRole::Tool,
                    parts: vec![Part::ToolResult {
                        id: format!("c{n}"),
                        content: format!(
                            "line {n}\n{}",
                            "the quick brown fox jumps over the lazy dog ".repeat(400)
                        ),
                        is_error: false,
                    }],
                },
            )
            .unwrap();
        f.agent
            .push_message(
                n,
                Message {
                    role: MsgRole::Assistant,
                    parts: vec![Part::Text("ok".into())],
                },
            )
            .unwrap();
        f.shared
            .facts
            .put_summary(&TurnSummary {
                session: SessionId("parent".into()),
                turn: n,
                status: "SUCCESS".into(),
                summary: format!("summary {n}"),
                sot_tags: vec!["AUTH".into()],
                model: None,
            })
            .unwrap();
    }
}

#[tokio::test]
async fn harness_stubs_off_preserves_old_results_and_can_be_enabled_live() {
    let mut f = fixture(Some(Decoded::Noul(false)), None);
    history(&mut f);
    let original = f.agent.context().history().to_vec();
    let mut controls = f.shared.harness.get();
    controls.stubs = false;
    f.shared.harness.set(controls);
    let mut kept = original.clone();
    let count = tokio::time::timeout(Duration::from_secs(5), stubs::replace(&f.shared, &mut kept, 12, "prompt 4")).await.unwrap().unwrap();
    assert_eq!(count, 0);
    assert_eq!(kept, original);
    controls.stubs = true;
    f.shared.harness.set(controls);
    let count = tokio::time::timeout(Duration::from_secs(5), stubs::replace(&f.shared, &mut kept, 12, "prompt 4")).await.unwrap().unwrap();
    assert_eq!(count, 3);
    assert!(kept.iter().flat_map(|m| &m.parts).any(|p| matches!(p, Part::ToolResult { content, .. } if content.starts_with("[stub:"))));
}

#[tokio::test]
async fn harness_compaction_off_rotates_without_summaries_or_stubs() {
    let mut f = fixture(Some(Decoded::Noul(false)), None);
    history(&mut f);
    let mut controls = f.shared.harness.get();
    controls.compaction = false;
    f.shared.harness.set(controls);
    f.shared.db.write(|tx| {
        tx.execute("DELETE FROM turn_summaries", [])?;
        Ok(())
    }).unwrap();
    let (io, mut events, _cancel) = io(4);
    tokio::time::timeout(Duration::from_secs(5), Lifecycle::new(0.1).with_harness(f.shared.harness.clone()).compact(&mut Turn::new(4, &mut f.agent, &io, &f.shared))).await.unwrap().unwrap();
    let history = f.agent.context().history();
    assert_eq!(history.len(), 1);
    assert!(matches!(&history[0].parts[0], Part::Text(text) if text.starts_with("# Handoff ") && !text.contains("[stub:")));
    assert!(f.shared.facts.summary(&SessionId("parent".into()), 1).unwrap().is_none());
    let mut rotated = false;
    while let Ok(event) = events.try_recv() {
        if let Event::Status { verb, .. } = event {
            assert_ne!(verb, "compacted");
            rotated |= verb == "rotated";
        }
    }
    assert!(rotated);
}

#[tokio::test]
async fn summaries_stubs_pairing_and_thinking() {
    for decoded in [Decoded::Noul(false), Decoded::Noul(true), Decoded::Unknown] {
        let mut f = fixture(Some(decoded), None);
        history(&mut f);
        let original = f.agent.context().history().to_vec();
        let (io, mut events, _cancel) = io(4);
        Lifecycle::new(0.6)
            .compact(&mut Turn::new(4, &mut f.agent, &io, &f.shared))
            .await
            .unwrap();
        let h = f.agent.context().history();
        assert_eq!(f.agent.context().epoch(), 1);
        assert!(
            matches!(&h[0].parts[0], Part::Text(t) if t.contains("- turn 1 SUCCESS: summary 1 [AUTH]") && t.contains("- turn 2 SUCCESS: summary 2 [AUTH]"))
        );
        assert_eq!(h[2], original[9]);
        assert_eq!(&h[5..], &original[12..]);
        crate::testing::check_pairing(h).unwrap();
        let Part::ToolResult { content, .. } = &h[3].parts[0] else {
            panic!("result")
        };
        if matches!(decoded, Decoded::Noul(false)) {
            assert!(content.starts_with("[stub: read file.rs - line 3; full result: blob "));
            let sha = content.split("blob ").nth(1).unwrap().trim_end_matches(']');
            assert_eq!(
                teff_store::blobs::get(&f.shared.folder, sha).unwrap(),
                format!(
                    "line 3\n{}",
                    "the quick brown fox jumps over the lazy dog ".repeat(400)
                )
                .as_bytes()
            );
        } else {
            assert!(content.len() > 1000);
        }
        assert!(
            std::iter::from_fn(|| events.try_recv().ok()).any(|e| matches!(e, Event::Status { verb, .. } if verb == "compacted"))
        );
        let facts = f
            .shared
            .facts
            .for_turn(&SessionId("parent".into()), 4)
            .unwrap();
        assert!(facts.iter().any(|f| {
            f.fact
                .detail
                .as_ref()
                .is_some_and(|d| d["compaction"]["summarised_turns"] == 2)
        }));
    }
}

struct SlowCompiler;
impl Hook for SlowCompiler {
    fn name(&self) -> &str {
        "slow-compiler"
    }
    fn wants(&self, kind: HookKind, _: Option<&str>) -> bool {
        kind == HookKind::PreCompact
    }
    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        assert!(matches!(ev, HookEvent::PreCompact { .. }));
        Box::pin(async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            HookReply::default()
        })
    }
}

#[tokio::test]
async fn compiler_deadline_and_missing_summary_fallbacks() {
    let mut f = fixture(None, Some(Arc::new(SlowCompiler)));
    history(&mut f);
    f.shared.db.write(|tx| {
        tx.execute("DELETE FROM turn_summaries WHERE turn <= 2", [])?;
        tx.execute("INSERT INTO prompts (id,session_id,turn,input,understanding,created_at,updated_at) VALUES ('d','parent',1,'input','understood',0,0)", [])?;
        Ok(())
    }).unwrap();
    let (io, _events, _cancel) = io(4);
    let start = Instant::now();
    tokio::time::timeout(
        Duration::from_secs(33),
        Lifecycle::new(0.6).compact(&mut Turn::new(4, &mut f.agent, &io, &f.shared)),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(start.elapsed() >= Duration::from_secs(29));
    let Part::Text(text) = &f.agent.context().history()[0].parts[0] else {
        panic!("summary")
    };
    assert!(text.contains("understood"));
    assert!(text.contains("prompt 2"));
}

#[tokio::test]
async fn budget_spend_state_and_headless_pause_agree() {
    let f = fixture(None, None);
    seed_session(&f.shared.db, "child1", Some("parent"));
    seed_session(&f.shared.db, "child2", Some("parent"));
    seed_session(&f.shared.db, "grandchild", Some("child1"));
    seed_session(&f.shared.db, "other", None);
    for s in ["parent", "child1", "child2", "grandchild"] {
        seed_usage(&f.shared.db, s, Some(0.25), 10);
    }
    seed_usage(&f.shared.db, "other", Some(2.0), 20);
    seed_usage(&f.shared.db, "parent", None, 30);
    let session = SessionId("parent".into());
    assert_eq!(
        budget::spent_usd(&f.shared.db, budget::SpendScope::Session(&session)).unwrap(),
        1.0
    );
    assert_eq!(
        budget::spent_usd(&f.shared.db, budget::SpendScope::Since { since_ms: 20 }).unwrap(),
        2.0
    );
    assert_eq!(
        budget::spent_usd(&f.shared.db, budget::SpendScope::All).unwrap(),
        3.0
    );
    let (io, mut events, _cancel) = io(1);
    let guard = budget::BudgetGuard::new(f.shared.db.clone(), 1.0);
    assert_eq!(
        guard.before_call(&session, &io).await,
        Err("budget reached; next: ask the user to continue with /budget or end the session".into())
    );
    assert!(
        matches!(events.try_recv().unwrap(), Event::Paused { reason, until: None } if reason == "budget $1.00 reached ($1.00 spent)")
    );
    let mut settings = (*f.shared.settings).clone();
    settings.workflow.budget.session_usd = 1.0;
    let state = budget::state(&f.shared.db, &session, &settings).unwrap();
    assert_eq!(state.limit_usd, Some(1.0));
    assert_eq!(state.spent_usd, 1.0);
    assert!(state.paused);
    assert!(
        budget::BudgetGuard::new(f.shared.db.clone(), 0.0)
            .before_call(&session, &io)
            .await
            .is_ok()
    );
    let kinds = f
        .shared
        .db
        .read(|c| {
            Ok(c.prepare("SELECT kind FROM budget_ledger ORDER BY rowid")?
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap();
    assert_eq!(kinds, ["limit", "pause"]);
}

#[tokio::test]
async fn reproducible_handoff_note_and_rotation() {
    let mut f = fixture(None, None);
    history(&mut f);
    f.shared.db.write(|tx| {
        tx.execute("INSERT INTO prompts (id,session_id,turn,input,understanding,created_at,updated_at) VALUES ('goal','parent',4,'finish the work\nextra','keep the thread',1,1)", [])?;
        tx.execute("UPDATE turn_summaries SET status='FAILURE' WHERE turn=2", [])?;
        Ok(())
    }).unwrap();
    let rendered = render(&f.shared.db, &SessionId("parent".into()), &f.shared.root).unwrap();
    assert_eq!(
        rendered.lines().enumerate().filter(|(n, _)| *n != 1).collect::<Vec<_>>(),
        render(&f.shared.db, &SessionId("parent".into()), &f.shared.root).unwrap().lines().enumerate().filter(|(n, _)| *n != 1).collect::<Vec<_>>()
    );
    let mut previous = 0;
    for heading in [
        "# Handoff",
        "## Goal",
        "## State",
        "## Changed files",
        "## Open items",
        "## Next",
        "## Memory",
    ] {
        let at = rendered.find(heading).unwrap();
        assert!(at >= previous);
        previous = at;
    }
    assert!(rendered.contains("finish the work"));
    assert!(rendered.contains("FAILURE: summary 2"));
    assert!(rendered.contains("set the utility role to generate this"));
    let file = write_handoff(
        &f.shared,
        &SessionId("parent".into()),
        Some("preserve this note"),
    )
    .await
    .unwrap();
    assert_eq!(file.parent().unwrap(), f.shared.folder.join("handoffs"));
    let state = teff_store::project::canonical(&f.shared.root).unwrap().join(".teff").join("state");
    assert!(file.starts_with(state));
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.find("## Note from the user").unwrap() > text.find("## Next").unwrap());
    assert!(text.find("## Note from the user").unwrap() < text.find("## Memory").unwrap());
    assert!(text.contains("preserve this note"));
    let (io, mut events, _cancel) = io(4);
    Lifecycle::new(0.00001)
        .compact(&mut Turn::new(4, &mut f.agent, &io, &f.shared))
        .await
        .unwrap();
    assert_eq!(f.agent.context().history().len(), 1);
    assert_eq!(f.agent.context().epoch(), 1);
    assert!(
        matches!(&f.agent.context().history()[0].parts[0], Part::Text(t) if t.starts_with("# Handoff"))
    );
    let mut rotated = false;
    while let Ok(event) = events.try_recv() {
        rotated |= matches!(event, Event::Status { verb, target, .. } if verb == "rotated" && target.starts_with("handoff "));
    }
    assert!(rotated);
}

#[tokio::test]
async fn handoff_reads_persisted_gate_tasks_changes_and_memories() {
    let f = fixture(None, None);
    let session = SessionId("parent".into());
    let mut hook = crate::engine::EngineBuilder::new();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("repo");
    std::fs::create_dir(&root).unwrap();
    let p = prepare_in(TeffHome::at(temp.path().join("home")), &root).unwrap();
    hook.db = Some(f.shared.db.clone());
    hook.facts = Some(f.shared.facts.clone());
    install(&mut hook, &p);
    let wired = hook
        .finish(BuildInputs {
            models: f.shared.models.clone(),
            facts: f.shared.facts.clone(),
            db: f.shared.db.clone(),
            settings: f.shared.settings.clone(),
            root: f.shared.root.clone(),
            folder: f.shared.folder.clone(),
        })
        .unwrap()
        .shared;
    wired
        .hooks
        .fire(&HookEvent::PostTool {
            session: session.clone(),
            turn: 1,
            call: crate::protocol::CallId("edit1".into()),
            role: Role::Orchestrator,
            tool: "edit".into(),
            input: json!({}),
            status: crate::protocol::ToolStatus::Ok,
            exit_code: Some(0),
            summary: Some("edited".into()),
            error: None,
            paths: vec!["file.rs".into(), "read.rs".into()],
            touched: vec!["file.rs".into()],
            bytes_before: None,
            bytes_after: None,
            compression: None,
        })
        .await;
    f.shared.db.write(|tx| {
        let evidence = json!({"plan":{"tasks":[{"id":"T1","title":"repair"}]},"memories":{"T1":[{"id":"m1","content":"remember"}]},"verification":[{"command":"check","ok":false,"first_error":"broken","tail":"broken"}]});
        tx.execute("INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,behaviour,hard,soft,missing,conflicts,evidence_refs,evidence,outcome,created_at) VALUES ('g','parent',1,'T1','plan',1,'no',0,'escalate','[]','[]','[\"fix check\"]','[]','[]',?1,'failure',1)", [evidence.to_string()])?;
        tx.execute("INSERT INTO routing_outcomes (id,session_id,turn,task_id,role,attempt,difficulty,static_difficulty,confidence,outcome,created_at) VALUES ('r1','parent',1,'T1','worker',1,0.1,0.1,0.9,'failure',1),('r2','parent',1,'T1','implementor',2,0.1,0.1,0.9,'success',2)", [])?;
        Ok(())
    }).unwrap();
    let text = render(&f.shared.db, &session, &f.shared.root).unwrap();
    for required in [
        "T1",
        "repair",
        "file.rs",
        "1",
        "fix check",
        "broken",
        "m1",
    ] {
        assert!(text.contains(required), "missing {required}: {text}");
    }
    assert!(!text.contains("read.rs"));
}

#[tokio::test]
async fn handoff_state_reads_the_newest_routing_row_and_else_says_not_recorded() {
    let f = fixture(None, None);
    let session = SessionId("parent".into());
    f.shared.db.write(|tx| {
        let evidence = json!({"plan":{"tasks":[{"id":"T1","title":"repair"},{"id":"T2","title":"tidy"}]}});
        tx.execute("INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,behaviour,hard,soft,missing,conflicts,evidence_refs,evidence,outcome,created_at) VALUES ('g','parent',1,NULL,'plan',1,'yes',1,'proceed','[]','[]','[]','[]','[]',?1,NULL,1)", [evidence.to_string()])?;
        tx.execute("INSERT INTO routing_outcomes (id,session_id,turn,task_id,role,attempt,difficulty,static_difficulty,confidence,outcome,created_at) VALUES ('r1','parent',1,'T1','worker',1,0.1,0.1,0.9,'failure',1),('r2','parent',1,'T1','implementor',2,0.1,0.1,0.9,'success',1)", [])?;
        Ok(())
    }).unwrap();
    let text = render(&f.shared.db, &session, &f.shared.root).unwrap();
    assert!(text.contains("- T1: repair; role: implementor; outcome: success"), "{text}");
    assert!(text.contains("- T2: tidy; role: not recorded; outcome: pending"), "{text}");
}

#[tokio::test]
async fn handoff_survives_a_utility_provider_error_and_says_so_in_next() {
    let mut f = fixture(None, None);
    let provider = ScriptedProvider::steps(vec![crate::testing::Step::Fail(teff_provider::ProviderError::BadRequest {
        message: "boom".into(),
    })]);
    f.shared = EngineBuilder::new()
        .finish(BuildInputs {
            models: Arc::new(StaticModels::new(Arc::new(provider.clone()))),
            facts: f.shared.facts.clone(),
            db: f.shared.db.clone(),
            settings: f.shared.settings.clone(),
            root: f.shared.root.clone(),
            folder: f.shared.folder.clone(),
        })
        .unwrap()
        .shared;
    let file = write_handoff(&f.shared, &SessionId("parent".into()), None).await.unwrap();
    let text = std::fs::read_to_string(file).unwrap();
    let next = text.split("\n## Next\n").nth(1).unwrap().split("\n## Memory\n").next().unwrap();
    assert!(next.contains("set the utility role to generate this") && next.contains("generation failed") && next.contains("boom"), "{next}");
    assert_eq!(provider.requests().len(), 1);
}

#[tokio::test]
async fn stub_threshold_and_absent_oracle_keep_results() {
    let mut f = fixture(None, None);
    history(&mut f);
    let (io, _events, _cancel) = io(4);
    Lifecycle::new(0.6)
        .compact(&mut Turn::new(4, &mut f.agent, &io, &f.shared))
        .await
        .unwrap();
    assert!(
        matches!(&f.agent.context().history()[3].parts[0], Part::ToolResult { content, .. } if content.len() > 1000)
    );
    let mut f = fixture(Some(Decoded::Noul(false)), None);
    history(&mut f);
    let mut h = f.agent.context().history().to_vec();
    let Part::ToolResult { content, .. } = &mut h[10].parts[0] else {
        panic!("result")
    };
    *content = "x".repeat(1000);
    f.agent.context_mut().replace_history(h);
    Lifecycle::new(0.6)
        .compact(&mut Turn::new(4, &mut f.agent, &io, &f.shared))
        .await
        .unwrap();
    assert!(
        matches!(&f.agent.context().history()[3].parts[0], Part::ToolResult { content, .. } if content.len() == 1000)
    );
}

#[tokio::test]
async fn handoff_utility_paragraph_is_limited_and_recorded() {
    let mut f = fixture(None, None);
    let provider = ScriptedProvider::new(vec![crate::testing::text_reply(&"next ".repeat(130))]);
    let mut builder = EngineBuilder::new();
    builder.models(Arc::new(StaticModels::new(Arc::new(provider.clone()))));
    f.shared = builder
        .finish(BuildInputs {
            models: Arc::new(StaticModels::new(Arc::new(provider.clone()))),
            facts: f.shared.facts.clone(),
            db: f.shared.db.clone(),
            settings: f.shared.settings.clone(),
            root: f.shared.root.clone(),
            folder: f.shared.folder.clone(),
        })
        .unwrap()
        .shared;
    let file = write_handoff(&f.shared, &SessionId("parent".into()), None)
        .await
        .unwrap();
    let text = std::fs::read_to_string(file).unwrap();
    let next = text
        .split("\n## Next\n")
        .nth(1)
        .unwrap()
        .split("\n## Memory\n")
        .next()
        .unwrap();
    assert_eq!(next.split_whitespace().count(), 120);
    assert_eq!(next.lines().filter(|line| !line.is_empty()).count(), 1);
    assert_eq!(provider.requests().len(), 1);
    f.shared.db.flush().unwrap();
    let usage = f
        .shared
        .db
        .read(|c| teff_store::rows::usage(c, "parent"))
        .unwrap();
    assert_eq!(usage.len(), 1);
}

mod handoff_fresh {
    use std::sync::Arc;
    use crate::config::{Config, Instructions, Settings, TrustState, Workflow};
    use crate::engine::{BuildInputs, EngineBuilder, Shared};
    use crate::facts::Facts;
    use crate::lifecycle::{append_fresh, render};
    use crate::models::{Models, PickError, Picked};
    use crate::protocol::{Role, SessionId};
    use crate::testing::{ScriptedProvider, StaticModels};
    use teff_provider::fallback::ModelKey;
    use teff_provider::{ProviderError, Usage};
    use teff_store::Db;

    struct CurrentModels(StaticModels);
    impl Models for CurrentModels {
        fn pick(&self, role: Role) -> Result<Picked, PickError> {
            self.0.pick(role)
        }
        fn report(&self, key: &ModelKey, error: &ProviderError) {
            self.0.report(key, error);
        }
        fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
            self.0.price(key, usage)
        }
        fn current(&self, _: Role) -> Option<ModelKey> {
            Some(ModelKey {
                provider: "local".into(),
                model: "live-model".into(),
            })
        }
    }

    fn fixture() -> (tempfile::TempDir, Arc<Shared>, SessionId) {
        let temp = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(&temp.path().join("teff.db")).unwrap());
        db.write(|tx| {
            tx.execute("INSERT INTO sessions(id,role,mode,output_style,created_at,updated_at) VALUES('old','orchestrator','manual','efficient',1,1),('other','orchestrator','manual','efficient',1,1)", [])?;
            tx.execute("INSERT INTO sessions(id,parent_id,role,mode,output_style,created_at,updated_at) VALUES('child','old','worker','manual','efficient',1,1)", [])?;
            Ok(())
        }).unwrap();
        let mut workflow = Workflow::default();
        workflow.budget.session_usd = 5.0;
        let shared = EngineBuilder::new()
            .finish(BuildInputs {
                models: Arc::new(CurrentModels(StaticModels::new(Arc::new(
                    ScriptedProvider::new(vec![]),
                )))),
                facts: Arc::new(Facts::new(db.clone())),
                db,
                settings: Arc::new(Settings {
                    config: Config::default(),
                    workflow,
                    instructions: Instructions::default(),
                    trust: TrustState::NotNeeded,
                    warnings: vec![],
                }),
                root: temp.path().to_path_buf(),
                folder: temp.path().to_path_buf(),
            })
            .unwrap()
            .shared;
        (temp, shared, SessionId("old".into()))
    }

    fn stamp(text: &str) -> i64 {
        chrono::DateTime::parse_from_rfc3339(
            text.lines()
                .nth(1)
                .unwrap()
                .strip_prefix("Written: ")
                .unwrap(),
        )
        .unwrap()
        .timestamp_millis()
    }

    fn delta(text: &str) -> &str {
        text.split("\n## Since written\n")
            .nth(1)
            .unwrap()
            .split("\n## Live state\n")
            .next()
            .unwrap()
    }

    fn activity(db: &Db, session: &str, at: i64) {
        let session = session.to_string();
        db.write(move |tx| {
            tx.execute_batch("CREATE TABLE IF NOT EXISTS commits(sha TEXT PRIMARY KEY,parent_sha TEXT,branch TEXT,session_id TEXT,turn INTEGER,run_id TEXT,decision_id TEXT,paths TEXT,subject TEXT,made_by_teff INTEGER,at INTEGER)")?;
            tx.execute("INSERT INTO messages(id,session_id,turn,seq,role,content,created_at) VALUES('late-message',?1,8,0,'user','continue',?2)", rusqlite::params![session, at])?;
            tx.execute("INSERT INTO tool_calls(id,session_id,turn,tool,input,status,created_at) VALUES('late-call',?1,8,'edit','{}','ok',?2)", rusqlite::params![session, at])?;
            tx.execute("INSERT INTO turn_facts(id,session_id,turn,seq,kind,paths,detail,created_at) VALUES('late-fact',?1,8,0,'tool','[\"read.rs\",\"changed.rs\"]','{\"touched\":[\"changed.rs\"]}',?2)", rusqlite::params![session, at])?;
            tx.execute("INSERT INTO commits(sha,parent_sha,branch,session_id,turn,run_id,decision_id,paths,subject,made_by_teff,at) VALUES('late-sha',NULL,'main',?1,8,NULL,NULL,'[\"changed.rs\"]','late commit',1,?2)", rusqlite::params![session, at])?;
            tx.execute("INSERT INTO agent_messages(session_id,from_agent,to_agent,kind,subject,blocking,created_ms) VALUES(?1,'worker-1','orchestrator','question','late blocker',1,?2)", rusqlite::params![session, at])?;
            tx.execute("INSERT INTO subagent_runs(agent_id,session_id,parent_session,turn,role,brief,brief_tokens,ret,started_at,ended_at) VALUES('worker-done','child',?1,8,'worker','brief',1,'late result',1,?2)", rusqlite::params![session, at])?;
            Ok(())
        }).unwrap();
    }

    #[test]
    fn render_records_local_stamp_and_source_last_turn() {
        let (_temp, shared, session) = fixture();
        shared.db.write(|tx| {
            tx.execute("INSERT INTO messages(id,session_id,turn,seq,role,content,created_at) VALUES('m','old',7,0,'user','goal',1),('foreign','other',99,0,'user','unrelated',1)", [])?;
            Ok(())
        }).unwrap();
        let before = teff_store::now_ms();
        let text = render(&shared.db, &session, &shared.root).unwrap();
        assert!(text.starts_with("# Handoff "));
        let written = chrono::DateTime::parse_from_rfc3339(
            text.lines()
                .nth(1)
                .unwrap()
                .strip_prefix("Written: ")
                .unwrap(),
        )
        .unwrap();
        assert!(
            written.timestamp_millis() >= before && written.timestamp_millis() <= teff_store::now_ms()
        );
        assert_eq!(
            written.offset().local_minus_utc(),
            chrono::Local::now().offset().local_minus_utc()
        );
        assert_eq!(
            text.lines().nth(2),
            Some("Source session: old; last turn: 7")
        );
    }

    #[test]
    fn since_written_reads_all_categories_and_live_state_from_the_source() {
        let (_temp, shared, session) = fixture();
        let text = render(&shared.db, &session, &shared.root).unwrap();
        let at = stamp(&text);
        activity(&shared.db, &session.0, at + 1);
        shared.db.write(move |tx| {
            tx.execute("INSERT INTO tool_calls(id,session_id,turn,tool,input,status,created_at) VALUES('boundary','old',7,'boundary-tool','{}','ok',?1),('before','old',6,'before-tool','{}','ok',?2),('foreign-call','other',99,'foreign-tool','{}','ok',?3)", rusqlite::params![at, at - 1, at + 2])?;
            tx.execute("INSERT INTO agent_messages(session_id,from_agent,to_agent,kind,subject,blocking,status,created_ms) VALUES('old','worker','orchestrator','question','older blocker',1,'open',1),('old','worker','orchestrator','question','closed blocker',1,'answered',?1),('old','worker','orchestrator','progress','nonblocking',0,'open',?1)", [at + 1])?;
            tx.execute("INSERT INTO subagent_runs(agent_id,session_id,parent_session,turn,role,brief,brief_tokens,started_at) VALUES('worker-live','child','old',8,'worker','brief',1,1),('foreign-live','other','other',8,'worker','brief',1,1)", [])?;
            tx.execute("INSERT INTO usage_log(id,session_id,turn,provider,model_requested,input,cost_usd,created_at) VALUES('u1','old',1,'local','model',1,0.5,1),('u2','child',1,'local','model',1,0.25,1),('u3','child',1,'local','unknown',1,NULL,1),('foreign-usage','other',1,'local','model',1,99,1)", [])?;
            tx.execute("INSERT INTO budget_ledger(id,session_id,kind,amount_usd,spent_usd,created_at) VALUES('limit','old','extend',6,0,1)", [])?;
            Ok(())
        }).unwrap();
        let fresh = append_fresh(&shared, &session, &text).unwrap();
        let changes = delta(&fresh);
        for required in [
            "Turn 8",
            "Tool call late-call",
            "Files changed late-fact: changed.rs",
            "Commit late-sha: late commit",
            "late blocker",
            "Subagent result worker-done: late result",
        ] {
            assert!(changes.contains(required), "missing {required}: {fresh}");
        }
        for absent in [
            "boundary-tool",
            "before-tool",
            "foreign",
            "read.rs",
            "older blocker",
            "closed blocker",
            "nonblocking",
        ] {
            assert!(!changes.contains(absent), "unexpected {absent}: {fresh}");
        }
        let live = fresh.split("\n## Live state\n").nth(1).unwrap();
        for required in [
            format!("Mode: {}", shared.mode().as_str()),
            "Budget: $0.75 spent; limit: $6.00; unpriced calls: 1".into(),
            "Harness controls off: none".into(),
            "worker-live (worker)".into(),
            "older blocker".into(),
            "late blocker".into(),
        ] {
            assert!(live.contains(&required), "missing {required}: {fresh}");
        }
        for role in [
            "orchestrator",
            "implementor",
            "worker",
            "reviewer",
            "utility",
        ] {
            assert!(
                live.contains(&format!("- {role}: local/live-model")),
                "{live}"
            );
        }
        assert!(
            !live.contains("foreign-live")
                && !live.contains("worker-done")
                && !live.contains("closed blocker")
        );
    }

    #[test]
    fn empty_delta_handles_a_database_without_commits() {
        let (_temp, shared, session) = fixture();
        shared
            .db
            .write(|tx| {
                tx.execute_batch("DROP TABLE IF EXISTS commits")?;
                Ok(())
            })
            .unwrap();
        let text = render(&shared.db, &session, &shared.root).unwrap();
        let fresh = append_fresh(&shared, &session, &text).unwrap();
        assert_eq!(delta(&fresh), "none\n");
        assert!(fresh.contains("Running subagents:\nnone\nOpen blocking messages:\nnone\n"));
    }

    #[test]
    fn since_written_is_bounded_to_forty_single_lines() {
        let (_temp, shared, session) = fixture();
        let text = render(&shared.db, &session, &shared.root).unwrap();
        let at = stamp(&text) + 1;
        shared.db.write(move |tx| {
            for n in 0..45 {
                tx.execute("INSERT INTO tool_calls(id,session_id,turn,tool,input,status,created_at) VALUES(?1,'old',8,'edit\ncontinued','{}','ok',?2)", rusqlite::params![format!("call-{n:02}"), at + n])?;
            }
            Ok(())
        }).unwrap();
        let fresh = append_fresh(&shared, &session, &text).unwrap();
        assert_eq!(delta(&fresh).lines().count(), 40);
        assert!(delta(&fresh).contains("call-00: edit continued"));
        assert!(!delta(&fresh).contains("call-40"));
    }

}
