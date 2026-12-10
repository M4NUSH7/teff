use crate::loop_common;
use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use teff_core::engine::{EngineError, Pipeline, Turn};
use teff_core::gate::{DecisionSink, GateBridge};
use teff_core::session::{Approvals, SessionOptions, prepare_in};
use teff_core::testing::{ScriptedProvider, StaticModels, text_reply, tool_reply};
use teff_gate::ask::Asker;
use teff_gate::plan::{Plan, TaskPlan};
use teff_gate::{Attempt, GateResult, GateVerdict};
use teff_gate::protocol::{Answer, Decoded};

fn configure(env: &Env, workflow: Option<Value>) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        "[local]\n[plan]\nenforce=false\n[permissions]\nmode='auto'\nask=[]\n",
    )
    .unwrap();
    if let Some(workflow) = workflow {
        std::fs::write(env.home().join("workflow.json"), workflow.to_string()).unwrap();
    }
}

fn task() -> TaskPlan {
    TaskPlan {
        id: "T1".into(),
        title: "component".into(),
        steps: vec!["write a.py".into()],
        write_set: vec!["a.py".into()],
        files: vec!["a.py".into()],
        est_lines: 20,
        ..Default::default()
    }
}

fn scripted() -> Asker {
    Asker::scripted(Arc::new(|_, _, qs| {
        qs.iter()
            .map(|_| Answer {
                probabilities: vec![0.9],
                decoded: Decoded::Noul(true),
                checkpoint: "fixture".into(),
                cached: false,
            })
            .collect()
    }))
}

struct ReviewRun {
    results: Arc<Mutex<Vec<GateResult>>>,
}

impl Pipeline for ReviewRun {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let gate = t.get::<GateBridge>().unwrap();
            let task = task();
            let plan = Plan {
                decisions: Vec::new(),
                understanding: "write a.py".into(),
                tasks: vec![task.clone()],
            };
            gate.plan(t, &prompt, &plan, Attempt::default()).await;
            {
                let (agent, io) = t.split();
                agent.run(prompt.clone(), io).await?;
            }
            let result = gate.review(t, &task, Attempt::default()).await;
            self.results.lock().unwrap().push(result);
            Ok(())
        })
    }
}

/// Runs one turn that writes `content` to `a.py`, then reviews the task; returns the review result and the stored evidence.
async fn review_after_write(env: &Env, content: &str) -> (GateResult, Value, String) {
    let prepared = prepare_in(teff_store::TeffHome::at(env.home()), &env.root).unwrap();
    let (settings, root, folder) = (
        Arc::new(prepared.settings.clone()),
        prepared.project.root.clone(),
        prepared.folder.clone(),
    );
    let script = ScriptedProvider::new(vec![
        tool_reply(
            "I will write the file.",
            &[("w", "write", json!({"path": "a.py", "content": content}))],
        ),
        text_reply("done"),
    ]);
    let results = Arc::new(Mutex::new(vec![]));
    let got = results.clone();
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
                folder,
                sink,
                b.facts().unwrap().clone(),
            ));
            b.put(gate.clone());
            b.hook(gate.clone());
            b.turn_part(gate);
            b.models(Arc::new(StaticModels::new(Arc::new(script))));
            b.pipeline(Arc::new(ReviewRun { results: got }));
        })),
        ..Default::default()
    };
    let (mut front, handle) = teff_core::session::open(prepared, options).unwrap();
    started(&mut front).await;
    run_turn(&mut front, "write a.py").await;
    finish(front, handle).await;
    let result = results.lock().unwrap().last().cloned().expect("review ran");
    let db = env.db();
    db.flush().unwrap();
    let (verdict, evidence) = db
        .read(|c| {
            let row: (String, String) = c.query_row(
                "SELECT verdict, evidence FROM gate_decisions WHERE phase='review'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(row)
        })
        .unwrap();
    (result, serde_json::from_str(&evidence).unwrap(), verdict)
}

#[tokio::test]
async fn review_scans_the_written_file_and_a_new_error_fails_the_task() {
    let env = Env::new();
    configure(&env, None);
    let (result, evidence, stored) = review_after_write(&env, "eval(x)\n").await;
    assert_eq!(result.verdict, GateVerdict::No);
    let hard = result
        .hard
        .iter()
        .find(|c| c.name == "security")
        .expect("a security outcome");
    assert!(!hard.passed);
    assert!(hard.detail.starts_with("py-eval-exec a.py:1 "), "{}", hard.detail);
    assert_eq!(stored, "no");
    assert_eq!(evidence["security"][0]["rule"], "py-eval-exec");
    assert_eq!(evidence["security"][0]["severity"], "error");
    assert_eq!(evidence["security"][0]["path"], "a.py");
    assert_eq!(evidence["security"][0]["line"], 1);
}

#[tokio::test]
async fn a_clean_file_adds_no_security_outcome() {
    let env = Env::new();
    configure(&env, None);
    let (result, evidence, stored) = review_after_write(&env, "print(1)\n").await;
    assert!(result.hard.iter().all(|c| !c.name.starts_with("security")));
    assert_eq!(result.verdict, GateVerdict::Yes);
    assert_eq!(stored, "yes");
    assert_eq!(evidence["security"], json!([]));
}

#[tokio::test]
async fn disabling_the_security_check_in_workflow_json_skips_the_scan() {
    let env = Env::new();
    configure(&env, Some(json!({"checks": {"security": {"enabled": false}}})));
    let (result, evidence, _) = review_after_write(&env, "eval(x)\n").await;
    assert_eq!(result.verdict, GateVerdict::Yes);
    assert_eq!(evidence["security"], json!([]));
}
