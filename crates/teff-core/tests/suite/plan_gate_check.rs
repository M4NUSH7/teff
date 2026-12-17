//! Plan enforcement through scripted turns, including checks before approval.

use crate::loop_common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::{Value, json};
use teff_core::config::{self, TeffHome};
use teff_core::context::{DynamicSection, TurnInfo, TurnPart};
use teff_core::engine::{EngineError, Pipeline, Turn, WriteCheck};
use teff_core::facts::Facts;
use teff_core::plan_gate::{Depth, DepthAnswer, DepthOracle, Need, PlanGate, TasksExt};
use teff_core::protocol::{ActivityPhase, AgentId, CallId, Event, Role};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_pair, engine_with, text_reply, tool_reply};
use teff_core::tool::{
    Action, ActionError, ActionKind, AgentInfo, FileDiff, Tool, ToolCx, ToolDef, ToolOutput,
    WriteSet,
};
use teff_provider::Part;

fn configure(env: &Env, text: &str) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), text).unwrap();
}

fn result(script: &ScriptedProvider, id: &str) -> (String, bool) {
    script
        .requests()
        .iter()
        .flat_map(|r| &r.messages)
        .flat_map(|m| &m.parts)
        .find_map(|p| match p {
            Part::ToolResult {
                id: got,
                content,
                is_error,
            } if got == id => Some((content.clone(), *is_error)),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing result {id}"))
}

struct FailCheck(Arc<AtomicUsize>);
impl WriteCheck for FailCheck {
    fn check<'a>(
        &'a self,
        _: &'a str,
        _: &'a Value,
        _: &'a [Action],
        _: &'a ToolCx,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err("outside write set".into()) })
    }
}

#[tokio::test]
async fn plan_gate_refuses_before_later_write_check_or_manual_approval() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[("w", "write", json!({"path": "a.txt", "content": "blocked"}))],
        ),
        text_reply("finished"),
    ]);
    let later = Arc::new(AtomicUsize::new(0));
    let calls = later.clone();
    let (mut front, handle) = engine_with(
        &env.root,
        script.clone(),
        Approvals::Interactive,
        move |b| {
            b.write_check(Arc::new(FailCheck(calls)));
        },
    );
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "change a.txt").await;
    finish(front, handle).await;
    assert!(!env.root.join("a.txt").exists());
    assert_eq!(later.load(Ordering::SeqCst), 0);
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::ApprovalRequested { .. }))
    );
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Denied { .. })).count(), 1, "the person sees the refusal");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::ToolStarted { .. }))
    );
    let (text, error) = result(&script, "w");
    assert!(
        error && text.starts_with("gate: plan first: this turn needs a plan before write"),
        "{text}"
    );
    let db = Arc::new(env.db());
    let rows = db
        .read(|c| teff_store::rows::tool_calls(c, &session.0))
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status, "failed");
    let facts = Facts::new(db).for_turn(&session, 1).unwrap();
    let refused = facts
        .iter()
        .find_map(|f| {
            f.fact
                .detail
                .as_ref()
                .filter(|d| d.get("plan_refused").is_some())
        })
        .unwrap();
    assert_eq!(
        refused,
        &json!({"plan_refused": "write", "required": "line", "had": "none"})
    );
    assert!(
        facts
            .iter()
            .any(|f| f.fact.paths == ["a.txt"] && f.fact.tool.as_deref() == Some("plan_gate"))
    );
}

#[tokio::test]
async fn plan_gate_plan_then_write_same_response_and_event_order() {
    let env = Env::new();
    configure(&env, "[permissions]\nmode = 'auto'\nask = []\n");
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[
                ("p", "plan", json!({"summary": "write a.txt"})),
                ("w", "write", json!({"path": "a.txt", "content": "allowed"})),
            ],
        ),
        text_reply("finished"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let events = run_turn(&mut front, "change a.txt").await;
    finish(front, handle).await;
    assert_eq!(
        std::fs::read_to_string(env.root.join("a.txt")).unwrap(),
        "allowed"
    );
    assert_eq!(
        result(&script, "p"),
        ("plan recorded (one line); proceed with the change now, do not call plan again unless the work changes".into(), false)
    );
    assert!(!result(&script, "w").1);
    let start = events
        .iter()
        .position(|e| matches!(e, Event::ToolStarted { call, .. } if call.0 == "p"))
        .unwrap();
    let plan = events.iter().position(|e| matches!(e, Event::Plan { tasks: 0, understanding, steps, revision: 0 } if understanding == "write a.txt" && steps.is_empty())).unwrap();
    let end = events
        .iter()
        .position(|e| matches!(e, Event::ToolFinished { call, .. } if call.0 == "p"))
        .unwrap();
    let write = events
        .iter()
        .position(|e| matches!(e, Event::ToolStarted { call, .. } if call.0 == "w"))
        .unwrap();
    assert!(start < plan && plan < end && end < write);
    assert!(events.iter().any(|e| matches!(e, Event::Activity { phase: ActivityPhase::Thinking, detail: Some(d) } if d == "planning")));
}

struct Feature;
impl DepthOracle for Feature {
    fn classify(&self, _: &str) -> DepthAnswer {
        DepthAnswer {
            need: Some(Need::Feature),
            p: Some(0.9),
            checkpoint: "fixture".into(),
            cached: false,
        }
    }
}

#[tokio::test]
async fn plan_gate_depth_revision_downgrade_and_new_turn() {
    let env = Env::new();
    configure(&env, "[permissions]\nmode = 'auto'\nask = []\n");
    let write =
        |id: &str, content: &str| (id.to_owned(), json!({"path": "a.txt", "content": content}));
    let (w1, a1) = write("w1", "too early");
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[
                ("p0", "plan", json!({"summary": "change a.txt"})),
                (&w1, "write", a1),
            ],
        ),
        tool_reply(
            "",
            &[
                (
                    "p1",
                    "plan",
                    json!({"summary": "change a.txt", "steps": ["inspect", "write", "check"]}),
                ),
                ("w2", "write", json!({"path": "a.txt", "content": "good"})),
            ],
        ),
        tool_reply(
            "",
            &[
                ("p2", "plan", json!({"summary": "short again"})),
                (
                    "w3",
                    "write",
                    json!({"path": "a.txt", "content": "downgraded"}),
                ),
            ],
        ),
        text_reply("finished"),
        tool_reply(
            "",
            &[(
                "w4",
                "write",
                json!({"path": "b.txt", "content": "new turn"}),
            )],
        ),
        text_reply("finished"),
    ]);
    let (send, recv) = std::sync::mpsc::channel();
    let (mut front, handle) = engine_with(
        &env.root,
        script.clone(),
        Approvals::Interactive,
        move |b| {
            let gate = b.get::<PlanGate>().unwrap();
            gate.set_depth_oracle(Arc::new(Feature));
            send.send(gate).unwrap();
        },
    );
    // 23/03: a Steps turn with no judge plans through the workflow round first; `!direct` keeps this on the per-tool depth check.
    let gate = recv.recv().unwrap();
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "!direct change a.txt").await;
    assert!(result(&script, "p0").0.ends_with(
        "; this turn needs 2 to 12 steps: call plan again with steps before changing anything"
    ));
    assert_eq!(result(&script, "w1"), ("gate: plan too short: this turn needs 2 to 12 steps. Call plan again with steps, then retry.".into(), true));
    assert_eq!(result(&script, "w3"), result(&script, "w1"));
    assert!(!result(&script, "w2").1);
    assert_eq!(
        std::fs::read_to_string(env.root.join("a.txt")).unwrap(),
        "good"
    );
    let revisions: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Plan { revision, .. } => Some(*revision),
            _ => None,
        })
        .collect();
    assert_eq!(revisions, [0, 1, 2]);
    assert_eq!(gate.current(&session, 1, None).unwrap().revision, 2);
    assert_eq!(
        gate.current(&session, 1, None).unwrap().depth(),
        Depth::Line
    );
    run_turn(&mut front, "!direct change b.txt").await;
    assert!(result(&script, "w4").0.starts_with("gate: plan first:"));
    assert!(
        gate.current(&session, 1, None).is_none(),
        "old turn plans are dropped"
    );
    assert!(gate.decision(&session, 1).is_none());
    finish(front, handle).await;
    assert!(!env.root.join("b.txt").exists());
}

struct Marker(DynamicSection, &'static str);
impl TurnPart for Marker {
    fn section(&self) -> DynamicSection {
        self.0
    }
    fn render<'a>(&'a self, _: &'a TurnInfo) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { Some(self.1.into()) })
    }
}

#[tokio::test]
async fn plan_gate_dynamic_line_sits_between_gate_and_reminder() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![text_reply("finished")]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |b| {
        b.turn_part(Arc::new(Marker(
            DynamicSection::Reminder,
            "reminder marker",
        )));
        b.turn_part(Arc::new(Marker(DynamicSection::Gate, "gate marker")));
    });
    started(&mut front).await;
    run_turn(&mut front, "change a.txt").await;
    finish(front, handle).await;
    let req = &script.requests()[0];
    let dynamic = req
        .messages
        .last()
        .unwrap()
        .parts
        .iter()
        .find_map(|p| if let Part::Text(t) = p { Some(t) } else { None })
        .unwrap();
    let line = "plan: before your first change in this turn (write, edit, a shell command that is not read-only, spawn), call plan with a one-line summary: what changes and where.";
    assert!(
        dynamic.contains(&format!("gate marker\n\n{line}\n\nreminder marker")),
        "{dynamic}"
    );
}

#[tokio::test]
async fn plan_gate_off_has_no_tool_line_or_refusal() {
    for config in [
        "[plan]\nenforce = false\n",
        "[plan.roles]\norchestrator = false\n",
    ] {
        let env = Env::new();
        configure(
            &env,
            &format!("{config}\n[permissions]\nmode = 'auto'\nask = []\n"),
        );
        let script = ScriptedProvider::new(vec![
            tool_reply(
                "",
                &[("w", "write", json!({"path":"a.txt", "content":"yes"}))],
            ),
            text_reply("finished"),
        ]);
        let (mut front, handle) = engine_pair(&env.root, script.clone());
        let (session, _) = started(&mut front).await;
        let events = run_turn(&mut front, "change a.txt").await;
        finish(front, handle).await;
        assert!(!result(&script, "w").1);
        assert!(!events.iter().any(|e| matches!(e, Event::Plan { .. })));
        for req in script.requests() {
            // The workflow unit offers `plan` (with tasks) to the session agent whatever the gate says.
            assert!(req.tools.iter().filter(|t| t.name == "plan").all(|t| t.schema["properties"].get("tasks").is_some()));
            assert!(!format!("{:?}", req.messages).contains("plan: before"));
        }
        let facts = Facts::new(Arc::new(env.db()))
            .for_session(&session)
            .unwrap();
        assert!(
            !facts
                .iter()
                .any(|f| f.fact.tool.as_deref() == Some("plan_gate"))
        );
    }
}

#[tokio::test]
async fn plan_gate_validation_and_unicode_limits() {
    let env = Env::new();
    let invalid = vec![
        json!({}),
        json!({"summary":""}),
        json!({"summary":" \t"}),
        json!({"summary":"one\ntwo"}),
        json!({"summary":"one\rtwo"}),
        json!({"summary":"x".repeat(201)}),
        json!({"summary":"x", "steps":["one"]}),
        json!({"summary":"x", "steps":vec!["x";13]}),
        json!({"summary":"x", "steps":["", "two"]}),
        json!({"summary":"x", "steps":["one\ntwo", "three"]}),
        json!({"summary":"x", "steps":["x".repeat(201), "two"]}),
        json!({"summary":"x", "steps":null}),
        json!({"summary":"x", "tasks":[]}),
    ];
    let calls: Vec<_> = invalid
        .iter()
        .enumerate()
        .map(|(i, v)| (format!("bad{i}"), v.clone()))
        .collect();
    let refs: Vec<_> = calls
        .iter()
        .map(|(id, v)| (id.as_str(), "plan", v.clone()))
        .collect();
    // The breaker stops a turn at the third refused plan call, so a turn takes at most two.
    let mut replies = Vec::new();
    for pair in refs[..12].chunks(2) {
        replies.push(tool_reply("", pair));
        replies.push(text_reply("validation batch finished"));
    }
    replies.push(tool_reply("", &refs[12..]));
    replies.push(tool_reply(
        "",
        &[(
            "good",
            "plan",
            json!({"summary":"é".repeat(200), "steps":[]}),
        )],
    ));
    replies.push(text_reply("finished"));
    let script = ScriptedProvider::new(replies);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let mut events = Vec::new();
    for i in 0..7 {
        events.extend(run_turn(&mut front, &format!("go {i}")).await);
    }
    finish(front, handle).await;
    for (id, _) in &calls {
        assert!(result(&script, id).1, "{id}");
    }
    assert!(!result(&script, "good").1);
    assert!(events.iter().any(|e| matches!(e, Event::ToolStarted { tool,target,.. } if tool=="plan" && target.chars().count()==80)));
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Plan { .. }))
            .count(),
        1
    );
}

struct Tasks;
impl TasksExt for Tasks {
    fn schema(&self) -> Value {
        json!({"type":"array", "items":{"type":"string"}})
    }
    fn validate(&self, tasks: &Value) -> Result<u32, String> {
        tasks
            .as_array()
            .filter(|a| a.iter().all(Value::is_string))
            .map(|a| a.len() as u32)
            .ok_or_else(|| "fixture tasks must be strings".into())
    }
}

#[tokio::test]
async fn plan_gate_tasks_extension_and_agent_isolation_and_write_set() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[
                ("bad", "plan", json!({"summary":"work", "tasks":42})),
                ("good", "plan", json!({"summary":"work", "tasks":["T1"]})),
            ],
        ),
        text_reply("finished"),
    ]);
    let (send, recv) = std::sync::mpsc::channel();
    let (mut front, handle) = engine_with(
        &env.root,
        script.clone(),
        Approvals::Interactive,
        move |b| {
            let gate = b.get::<PlanGate>().unwrap();
            gate.set_tasks_ext(Arc::new(Tasks));
            send.send((gate, b.db().unwrap().clone())).unwrap();
        },
    );
    let (gate, shared_db) = recv.recv().unwrap();
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    assert!(events.iter().any(|e| matches!(
        e,
        Event::Plan {
            tasks: 1,
            revision: 0,
            ..
        }
    )));
    assert_eq!(
        result(&script, "bad"),
        ("fixture tasks must be strings".into(), true)
    );
    assert_eq!(
        result(&script, "good"),
        ("plan recorded (1 tasks); proceed with the change now, do not call plan again unless the work changes".into(), false)
    );
    let plan = gate.current(&session, 1, None).unwrap();
    assert_eq!(plan.tasks, Some(json!(["T1"])));
    assert_eq!(plan.depth(), Depth::Steps);
    let prepared = teff_core::session::prepare_in(TeffHome::at(env.home()), &env.root).unwrap();
    let mut cx = ToolCx {
        session: session.clone(),
        turn: 1,
        call: CallId("direct".into()),
        role: Role::Worker,
        agent: Some(AgentId("worker-a".into())),
        root: env.root.clone(),
        folder: prepared.folder,
        db: shared_db,
        settings: Arc::new(prepared.settings),
        index: None,
        write_set: None,
        cancel: tokio::sync::watch::channel(false).1,
        harness: teff_core::config::HarnessCell::default(),
        access: None,
        jobs: None,
    };
    let actions = [Action::new(ActionKind::Write, "write a.txt")];
    assert!(
        gate.check("write", &json!({}), &actions, &cx)
            .await
            .unwrap_err()
            .starts_with("plan first:")
    );
    assert!(gate.current(&session, 1, cx.agent.as_ref()).is_none());
    cx.turn = 2;
    cx.write_set = Some(Arc::new(WriteSet {
        entries: vec!["a.txt".into()],
    }));
    assert!(gate.check("write", &json!({}), &actions, &cx).await.is_ok());
    let info = TurnInfo {
        session: session.clone(),
        turn: 2,
        role: Role::Worker,
        prompt: "go".into(),
        context_used: 0.0,
        write_set: true,
    };
    assert!(gate.render(&info).await.is_none());
    assert!(gate.decision(&session, 2).is_none());
    cx.turn = 3;
    cx.write_set = None;
    cx.db.submit({
        let session=session.0.clone();
        move |tx| {
            tx.execute("INSERT INTO messages (id,session_id,turn,seq,role,content,created_at) VALUES ('fallback',?1,3,1,'user','add the serde crate',0)", [session])?;
            Ok(())
        }
    });
    let refusal = gate
        .check("write", &json!({}), &actions, &cx)
        .await
        .unwrap_err();
    assert!(refusal.contains("(2 to 12 steps)"));
    assert_eq!(gate.decision(&session, 3).unwrap().depth, Depth::Steps);
    finish(front, handle).await;
}

struct WorkerTurn;
impl Pipeline for WorkerTurn {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let info = AgentInfo {
                role: Role::Worker,
                depth: 1,
                writes: true,
                mcp: vec![],
                skills: None,
            };
            let spec = teff_core::agent::AgentSpec {
                role: info.role,
                info,
                session: t.agent().session().clone(),
                agent: Some(AgentId("leased-worker".into())),
                write_set: Some(Arc::new(WriteSet {
                    entries: vec!["a.txt".into()],
                })),
            };
            let prefix = t.agent().context().prefix().clone();
            t.spawn_agent(spec, prefix)
                .run(prompt, t.io())
                .await
                .map(|_| ())
        })
    }
}

#[tokio::test]
async fn plan_gate_worker_with_write_set_needs_no_dynamic_plan() {
    let env = Env::new();
    configure(&env, "[permissions]\nmode='auto'\nask=[]\n");
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[("w", "write", json!({"path":"a.txt","content":"leased"}))],
        ),
        text_reply("finished"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |b| {
        b.pipeline(Arc::new(WorkerTurn));
        // The lease check is the subagent manager's now: this agent holds its set there.
        let leased = teff_core::tool::WriteSet { entries: vec!["a.txt".into()] };
        let manager = b.get::<teff_core::subagents::Manager>().expect("installed");
        assert!(manager.leases().try_acquire(&AgentId("leased-worker".into()), &leased));
    });
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "change a.txt").await;
    finish(front, handle).await;
    assert_eq!(
        std::fs::read_to_string(env.root.join("a.txt")).unwrap(),
        "leased"
    );
    assert!(!events.iter().any(|e| matches!(e, Event::Plan { .. })));
    for req in script.requests() {
        assert!(!format!("{:?}", req.messages).contains("plan: before"));
    }
    let facts = Facts::new(Arc::new(env.db()))
        .for_session(&session)
        .unwrap();
    assert!(
        !facts
            .iter()
            .any(|f| f.fact.tool.as_deref() == Some("plan_gate"))
    );
}

#[tokio::test]
async fn writing_agents_are_not_offered_the_plan_tool() {
    for (worker, offered) in [(true, false), (false, true)] {
        let env = Env::new();
        configure(&env, "[permissions]\nmode='auto'\nask=[]\n");
        let script = ScriptedProvider::new(vec![text_reply("finished")]);
        let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, move |b| {
            if worker {
                b.pipeline(Arc::new(WorkerTurn));
                let leased = teff_core::tool::WriteSet { entries: vec!["a.txt".into()] };
                let manager = b.get::<teff_core::subagents::Manager>().expect("installed");
                assert!(manager.leases().try_acquire(&AgentId("leased-worker".into()), &leased));
            }
        });
        started(&mut front).await;
        run_turn(&mut front, "go").await;
        finish(front, handle).await;
        let req = &script.requests()[0];
        assert_eq!(req.tools.iter().any(|t| t.name == "plan"), offered, "worker={worker}");
    }
}

#[tokio::test]
async fn plan_gate_tasks_are_available_to_root_when_enforcement_is_off() {
    let env = Env::new();
    configure(&env, "[plan]\nenforce=false\n");
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[("p", "plan", json!({"summary":"task work","tasks":["T1"]}))],
        ),
        text_reply("finished"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |b| {
        b.get::<PlanGate>().unwrap().set_tasks_ext(Arc::new(Tasks));
    });
    started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert!(!result(&script, "p").1);
    let req = &script.requests()[0];
    let tool = req.tools.iter().find(|t| t.name == "plan").unwrap();
    assert_eq!(tool.schema["properties"]["tasks"], Tasks.schema());
    assert!(!format!("{:?}", req.messages).contains("plan: before"));
}

struct EventTool(ToolDef);
impl Tool for EventTool {
    fn def(&self) -> &ToolDef {
        &self.0
    }
    fn target(&self, _: &Value) -> String {
        "a.txt".into()
    }
    fn actions(&self, _: &Value, _: &ToolCx) -> Result<Vec<Action>, ActionError> {
        Ok(vec![])
    }
    fn call<'a>(&'a self, _: Value, _: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async {
            let mut out = ToolOutput::ok("fixture");
            out.diffs.push(FileDiff {
                path: "a.txt".into(),
                old: "old".into(),
                new: "new".into(),
            });
            out.events.push(Event::Plan {
                tasks: 0,
                understanding: "fixture".into(),
                steps: vec![],
                revision: 0,
            });
            out
        })
    }
}

#[tokio::test]
async fn plan_gate_output_events_follow_diffs_and_precede_finish() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("e", "events", json!({}))]),
        text_reply("finished"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |b| {
        b.tools(Arc::new(Tools(vec![Arc::new(EventTool(ToolDef {
            name: "events".into(),
            description: "fixture".into(),
            schema: json!({}),
            read_only: true,
        }))])));
    });
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    let diff = events
        .iter()
        .position(|e| matches!(e, Event::Diff { .. }))
        .unwrap();
    let plan = events
        .iter()
        .position(|e| matches!(e, Event::Plan { .. }))
        .unwrap();
    let end = events
        .iter()
        .position(|e| matches!(e, Event::ToolFinished { .. }))
        .unwrap();
    assert!(diff < plan && plan < end);
}

#[test]
fn plan_gate_config_defaults_and_command_validation() {
    let env = Env::new();
    let defaults: config::Config = toml::from_str(config::DEFAULT_CONFIG_TOML).unwrap();
    assert!(defaults.plan.enforce);
    assert_eq!(defaults.plan.steps_at, 0.12);
    assert_eq!(defaults.plan.judge_wait_ms, 1500);
    assert!(
        defaults.plan.roles.orchestrator
            && defaults.plan.roles.implementor
            && defaults.plan.roles.worker
    );
    assert!(!defaults.plan.roles.reviewer && !defaults.plan.roles.utility);
    let home = TeffHome::at(env.home());
    let project = teff_store::project::discover(&env.root).unwrap();
    for (key, value) in [("plan.steps_at", "2"), ("plan.judge_wait_ms", "20000")] {
        assert!(config::set(&home, &project, key, value, config::Target::Global).is_err());
        assert!(!home.config_toml().exists());
    }
    config::set(&home, &project, "judge.mode", "off", config::Target::Global).unwrap();
    config::set(
        &home,
        &project,
        "plan.enforce",
        "false",
        config::Target::Project,
    )
    .unwrap();
    let mut prepared = teff_core::session::prepare_in(home, &env.root).unwrap();
    prepared.approve_trust().unwrap();
    assert_eq!(prepared.settings.config.judge.mode, teff_gate::judge::JudgeMode::Off);
    assert!(!prepared.settings.config.plan.enforce);
}

#[tokio::test]
async fn plan_gate_fix_round_identical_plan_is_refused_without_an_event() {
    let env = Env::new();
    let plan = json!({"summary": "change a.txt"});
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("p1", "plan", plan.clone()), ("p2", "plan", plan)]),
        text_reply("finished"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let events = run_turn(&mut front, "change a.txt").await;
    finish(front, handle).await;
    assert_eq!(
        result(&script, "p2"),
        (
            "plan already recorded; do not call plan again. Make the change now, or reply to the user if the work is done"
                .into(),
            true
        )
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Plan { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn plan_gate_fix_round_third_consecutive_plan_is_refused() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[
                ("p1", "plan", json!({"summary": "change a.txt"})),
                (
                    "p2",
                    "plan",
                    json!({"summary": "change a.txt", "steps": ["inspect", "change"]}),
                ),
                ("p3", "plan", json!({"summary": "change a.txt differently"})),
            ],
        ),
        text_reply("finished"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let events = run_turn(&mut front, "change a.txt").await;
    finish(front, handle).await;
    assert!(!result(&script, "p1").1);
    assert!(!result(&script, "p2").1);
    assert_eq!(
        result(&script, "p3"),
        (
            "plan already recorded (3 calls this turn); stop calling plan. Make the change or reply to the user"
                .into(),
            true
        )
    );
    let revisions: Vec<_> = events
        .iter()
        .filter_map(|e| match e {
            Event::Plan { revision, .. } => Some(*revision),
            _ => None,
        })
        .collect();
    assert_eq!(revisions, [0, 1]);
}

#[tokio::test]
async fn plan_gate_fix_round_edit_resets_the_plan_call_count() {
    let env = Env::new();
    configure(&env, "[permissions]\nmode = 'auto'\nask = []\n");
    std::fs::write(env.root.join("a.txt"), "old").unwrap();
    let plan = json!({"summary": "change a.txt"});
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "",
            &[
                ("p1", "plan", plan.clone()),
                (
                    "e",
                    "edit",
                    json!({"path": "a.txt", "old": "old", "new": "new"}),
                ),
                ("p2", "plan", plan),
            ],
        ),
        text_reply("finished"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let events = run_turn(&mut front, "change a.txt").await;
    finish(front, handle).await;
    assert_eq!(
        std::fs::read_to_string(env.root.join("a.txt")).unwrap(),
        "new"
    );
    assert!(!result(&script, "e").1);
    assert_eq!(
        result(&script, "p2"),
        ("plan recorded (one line); earlier changes are done: make only the remaining changes, or reply to the user if none remain".into(), false)
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Plan { .. }))
            .count(),
        2
    );
}

#[tokio::test]
async fn plan_gate_changed_plan_appends_hint_then_refuses_with_changed_wording() {
    let env = Env::new();
    configure(&env, "[permissions]\nmode='auto'\nask=[]\n");
    std::fs::write(env.root.join("a.txt"), "old").unwrap();
    let plan = json!({"summary":"change a.txt"});
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[
            ("p1", "plan", plan.clone()),
            ("e", "edit", json!({"path":"a.txt","old":"old","new":"new"})),
            ("p2", "plan", plan.clone()),
            ("p3", "plan", plan.clone()),
        ]),
        text_reply("finished"),
        tool_reply("", &[("next", "plan", plan.clone()), ("repeat", "plan", plan)]),
        text_reply("finished next turn"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    let events = run_turn(&mut front, "change a.txt").await;
    run_turn(&mut front, "change a.txt again").await;
    finish(front, handle).await;
    assert!(!result(&script, "e").1);
    assert_eq!(result(&script, "p1"), ("plan recorded (one line); proceed with the change now, do not call plan again unless the work changes".into(), false));
    assert_eq!(result(&script, "p2"), (
        "plan recorded (one line); earlier changes are done: make only the remaining changes, or reply to the user if none remain".into(), false));
    assert_eq!(result(&script, "p3"), (
        "plan already recorded and the change is made; do not call plan again. Reply to the user with what you did, or make the next change".into(), true));
    assert_eq!(result(&script, "next"), ("plan recorded (one line); proceed with the change now, do not call plan again unless the work changes".into(), false));
    assert_eq!(result(&script, "repeat"), (
        "plan already recorded; do not call plan again. Make the change now, or reply to the user if the work is done".into(), true));
    let revisions: Vec<_> = events.iter().filter_map(|e| match e {
        Event::Plan { revision, .. } => Some(*revision), _ => None,
    }).collect();
    assert_eq!(revisions, [0, 1]);
}

#[tokio::test]
async fn plan_gate_refused_edit_does_not_mark_changed_or_reset_the_plan_count() {
    let env = Env::new();
    configure(&env, "[permissions]\nmode='auto'\nask=[]\n");
    std::fs::write(env.root.join("a.txt"), "old").unwrap();
    let plan = json!({"summary":"change a.txt"});
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[
            ("p1", "plan", plan.clone()),
            ("e", "edit", json!({"path":"a.txt","old":"old","new":"new"})),
            ("p2", "plan", plan),
        ]),
        text_reply("finished"),
    ]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |b| {
        b.write_check(Arc::new(FailCheck(Arc::new(AtomicUsize::new(0)))));
    });
    started(&mut front).await;
    let events = run_turn(&mut front, "change a.txt").await;
    finish(front, handle).await;
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "old");
    assert_eq!(result(&script, "e"), ("gate: outside write set".into(), true));
    assert_eq!(result(&script, "p2"), (
        "plan already recorded; do not call plan again. Make the change now, or reply to the user if the work is done".into(), true));
    assert_eq!(events.iter().filter(|e| matches!(e, Event::Plan { .. })).count(), 1);
}

#[tokio::test]
async fn plan_gate_changed_plan_loop_stops_after_three_refusals() {
    let env = Env::new();
    configure(&env, "[permissions]\nmode='auto'\nask=[]\n");
    std::fs::write(env.root.join("a.txt"), "old").unwrap();
    let plan = json!({"summary":"change a.txt"});
    let mut replies = vec![tool_reply("", &[
        ("p1", "plan", plan.clone()),
        ("e", "edit", json!({"path":"a.txt","old":"old","new":"new"})),
    ])];
    for i in 0..10 {
        replies.push(tool_reply("", &[(format!("p{}", i + 2).as_str(), "plan", plan.clone())]));
    }
    let script = ScriptedProvider::new(replies);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    let (session, _) = started(&mut front).await;
    let events = run_turn(&mut front, "change a.txt").await;
    finish(front, handle).await;
    assert_eq!(std::fs::read_to_string(env.root.join("a.txt")).unwrap(), "new");
    assert_eq!(script.requests().len(), 5);
    let rows = env.db().read(|c| teff_store::rows::tool_calls(c, &session.0)).unwrap();
    assert_eq!(rows.iter().filter(|r| r.tool == "plan" && r.status == "failed").count(), 3);
    assert_eq!(rows.iter().filter(|r| r.tool == "edit").count(), 1);
    assert!(events.iter().any(|e| matches!(e, Event::Status { verb, target, .. }
        if verb == "stopped:" && target == "plan failed 3 times in a row")));
}

#[tokio::test]
async fn plan_gate_third_refusal_in_a_turn_says_stop_calling_plan() {
    let env = Env::new();
    let plan = json!({"summary": "change a.txt"});
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[
            ("p1", "plan", plan.clone()),
            ("p2", "plan", plan.clone()),
            ("p3", "plan", plan),
        ]),
        text_reply("finished"),
    ]);
    let (mut front, handle) = engine_pair(&env.root, script.clone());
    started(&mut front).await;
    run_turn(&mut front, "change a.txt").await;
    finish(front, handle).await;
    let (content, is_error) = result(&script, "p3");
    assert!(is_error);
    assert!(content.contains("stop calling plan"));
    assert_eq!(content, "plan already recorded (3 calls this turn); stop calling plan. Make the change or reply to the user");
}
