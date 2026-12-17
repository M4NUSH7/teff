use crate::loop_common;
use futures_util::future::BoxFuture;
use loop_common::*;
use serde_json::json;
use std::sync::{Arc, Mutex};
use teff_core::engine::{EngineError, Pipeline, Turn, WriteCheck};
use teff_core::gate::{GateBridge, LeaseCheck};
use teff_core::protocol::{AgentId, CallId, Event, Role};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};
use teff_core::tool::{AgentInfo, ToolCx, WriteSet};
use teff_provider::Part;

fn configure(env: &Env) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        "[plan]\nenforce=false\n",
    )
    .unwrap();
}
fn result(script: &ScriptedProvider, id: &str) -> String {
    script
        .requests()
        .iter()
        .flat_map(|r| &r.messages)
        .flat_map(|m| &m.parts)
        .find_map(|p| match p {
            Part::ToolResult {
                id: got,
                content,
                is_error: true,
            } if got == id => Some(content.clone()),
            _ => None,
        })
        .unwrap()
}
struct Confined;
impl Pipeline for Confined {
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
                session: t.session().clone(),
                agent: Some(AgentId("T1".into())),
                write_set: Some(Arc::new(WriteSet {
                    entries: vec!["allowed.txt".into()],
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
async fn gate_write_outside_set_and_nonapplying_edit_fail_before_approval() {
    for outside in [true, false] {
        let env = Env::new();
        configure(&env);
        std::fs::write(env.root.join("a.txt"), "original").unwrap();
        let call = if outside {
            (
                "w",
                "write",
                json!({"path":"blocked.txt","content":"blocked"}),
            )
        } else {
            (
                "w",
                "edit",
                json!({"path":"a.txt","old":"missing","new":"changed"}),
            )
        };
        let script = ScriptedProvider::new(vec![tool_reply("", &[call]), text_reply("refused")]);
        let (mut front, handle) = engine_with(
            &env.root,
            script.clone(),
            Approvals::Interactive,
            move |b| {
                if outside {
                    b.pipeline(Arc::new(Confined));
                }
            },
        );
        started(&mut front).await;
        let events = run_turn(&mut front, "change").await;
        finish(front, handle).await;
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, Event::ApprovalRequested { .. }))
        );
        assert!(result(&script, "w").starts_with(if outside {
            "gate: outside write_set:"
        } else {
            "gate: edit does not apply:"
        }));
        assert!(!env.root.join("blocked.txt").exists());
        assert_eq!(
            std::fs::read_to_string(env.root.join("a.txt")).unwrap(),
            "original"
        );
        assert_eq!(
            env.db()
                .read(|c| Ok(c.query_row(
                    "SELECT count(*) FROM gate_decisions WHERE phase='action' AND verdict='no'",
                    [],
                    |r| r.get::<_, i64>(0)
                )?))
                .unwrap(),
            1
        );
    }
}
struct NoLease;
impl LeaseCheck for NoLease {
    fn holds(&self, _a: Option<&AgentId>, _r: &str) -> bool {
        false
    }
}
struct DirectChecks(Arc<Mutex<Vec<String>>>);
impl Pipeline for DirectChecks {
    fn turn<'a>(
        &'a self,
        t: &'a mut Turn<'_>,
        _prompt: String,
    ) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let gate = t.get::<GateBridge>().unwrap();
            let shared = t.shared();
            let cx = ToolCx {
                session: t.session().clone(),
                turn: t.number(),
                call: CallId("direct".into()),
                role: Role::Orchestrator,
                agent: None,
                root: shared.root.clone(),
                folder: shared.folder.clone(),
                db: shared.db.clone(),
                settings: shared.settings.clone(),
                index: shared.index.clone(),
                write_set: None,
                cancel: t.io().cancel_rx(),
                harness: teff_core::config::HarnessCell::default(),
                access: None,
                jobs: None,
            };
            let inactive = gate
                .check(
                    "write",
                    &json!({"path":"a.txt","content":"[SOT:OLD]"}),
                    &[],
                    &cx,
                )
                .await
                .unwrap_err();
            self.0.lock().unwrap().push(inactive);
            let mut uppercase = cx.clone();
            uppercase.write_set = Some(Arc::new(WriteSet {
                entries: vec!["UPPER.txt".into()],
            }));
            assert!(
                gate.check(
                    "write",
                    &json!({"path":"UPPER.txt","content":"[SOT:UI]"}),
                    &[],
                    &uppercase
                )
                .await
                .is_ok()
            );
            assert!(
                gate.check(
                    "write",
                    &json!({"path":"binary.txt","content":"[SOT:UI]"}),
                    &[],
                    &cx
                )
                .await
                .is_ok()
            );
            let binary = gate
                .check(
                    "edit",
                    &json!({"path":"binary.txt","old":"old","new":"new"}),
                    &[],
                    &cx,
                )
                .await
                .unwrap_err();
            assert!(binary.starts_with("edit does not apply:"));
            gate.set_lease(Arc::new(NoLease));
            let lease = gate
                .check(
                    "write",
                    &json!({"path":"a.txt","content":"[SOT:UI]"}),
                    &[],
                    &cx,
                )
                .await
                .unwrap_err();
            self.0.lock().unwrap().push(lease);
            assert!(gate.check("read", &json!({}), &[], &cx).await.is_ok());
            Ok(())
        })
    }
}
#[tokio::test]
async fn gate_action_reuses_sot_validation_and_replaceable_lease_check() {
    let env = Env::new();
    std::fs::write(env.root.join("binary.txt"), [0xff, 0xfe]).unwrap();
    configure(&env);
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::write(env.root.join(".teff/sot.toml"),"[[keyword]]\nname='UI'\ndescription='components'\nstate='active'\n[[keyword]]\nname='OLD'\ndescription='old'\nstate='inactive'\n").unwrap();
    let errors = Arc::new(Mutex::new(vec![]));
    let got = errors.clone();
    let (mut front, handle) = engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        move |b| {
            b.pipeline(Arc::new(DirectChecks(got)));
        },
    );
    started(&mut front).await;
    let events = run_turn(&mut front, "check").await;
    finish(front, handle).await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, Event::ApprovalRequested { .. }))
    );
    let errors = errors.lock().unwrap();
    assert!(errors[0].contains("inactive keyword"));
    assert!(errors[1].contains("lease not held"));
    let db = env.db();
    assert_eq!(
        db.read(|c| Ok(c.query_row(
            "SELECT count(*) FROM gate_decisions WHERE phase='action'",
            [],
            |r| r.get::<_, i64>(0)
        )?))
        .unwrap(),
        3
    );
}
