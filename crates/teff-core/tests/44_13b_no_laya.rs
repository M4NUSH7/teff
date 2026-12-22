//! 44-13b: teff-core holds no `laya` identifier outside the old config value and the old-version seeds.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/workflow_kit.rs"]
mod workflow_kit;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use loop_common::{Env, finish, run_turn, started};
use teff_core::context::{TurnInfo, TurnPart};
use teff_core::facts::Facts;
use teff_core::plan_gate::{DepthAnswer, DepthOracle, Need, PlanGate};
use teff_core::protocol::{FrontEnd, Role};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_gate::ask::Use;
use workflow_kit::{Ask, choice, configure, done, noul, open, plan_call, score, task, unsure};

// engines started in parallel contend for the database and break the render timing bound
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct Oracle {
    need: Option<Need>,
}
impl DepthOracle for Oracle {
    fn classify(&self, card: &str) -> DepthAnswer {
        assert!(card.starts_with("prompt: "));
        DepthAnswer { need: self.need, p: Some(0.8), checkpoint: "fixture".into(), cached: true }
    }
    fn warm(&self) {}
}

struct GateSession {
    gate: Arc<PlanGate>,
    front: FrontEnd,
    handle: SessionHandle,
    facts: Arc<Facts>,
}

fn open_gate(env: &Env, config: &str, oracle: Arc<Oracle>) -> GateSession {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), config).unwrap();
    let (send, recv) = std::sync::mpsc::channel();
    let (front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        let gate = b.get::<PlanGate>().unwrap();
        gate.set_depth_oracle(oracle);
        send.send((gate, b.facts().unwrap().clone())).unwrap();
    });
    let (gate, facts) = recv.recv_timeout(Duration::from_secs(15)).unwrap();
    GateSession { gate, front, handle, facts }
}

/// The `source` the plan gate traced for one turn whose judge answers `need` within `wait` ms.
async fn traced_source(need: Option<Need>, wait: u64) -> String {
    let env = Env::new();
    let GateSession { gate, mut front, handle, facts } =
        open_gate(&env, &format!("[plan]\njudge_wait_ms={wait}\n"), Arc::new(Oracle { need }));
    let (session, _) = started(&mut front).await;
    let turn = TurnInfo {
        session: session.clone(),
        turn: 1,
        role: Role::Orchestrator,
        prompt: "change a.rs".into(),
        context_used: 0.0,
        write_set: false,
    };
    gate.render(&turn).await.unwrap();
    let facts = facts.for_turn(&session, 1).unwrap();
    let traced: Vec<_> = facts.iter().filter_map(|f| f.fact.detail.as_ref().filter(|v| v.get("plan_depth").is_some())).collect();
    assert_eq!(traced.len(), 1, "one plan gate trace per turn");
    let source = traced[0]["source"].as_str().expect("source is a string").to_string();
    finish(front, handle).await;
    source
}

#[tokio::test]
async fn depth_trace_names_judge() {
    let _serial = SERIAL.lock().await;
    assert_eq!(traced_source(Some(Need::Feature), 250).await, "judge");
    assert_eq!(traced_source(None, 250).await, "rule");
    assert_eq!(traced_source(Some(Need::Feature), 0).await, "rule");
}

fn rows(env: &Env, sql: &'static str) -> Vec<Vec<String>> {
    use rusqlite::types::ValueRef;
    let db = env.db();
    db.read(|c| {
        let mut query = c.prepare(sql)?;
        let n = query.column_count();
        let cells = |r: &rusqlite::Row<'_>| {
            (0..n)
                .map(|i| {
                    Ok(match r.get_ref(i)? {
                        ValueRef::Null => "NULL".to_string(),
                        ValueRef::Integer(v) => v.to_string(),
                        ValueRef::Real(v) => v.to_string(),
                        ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned(),
                        ValueRef::Blob(_) => "blob".to_string(),
                    })
                })
                .collect::<Result<Vec<_>, rusqlite::Error>>()
        };
        Ok(query.query_map([], cells)?.collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap()
}

#[tokio::test]
async fn workflow_row_keeps_the_stored_column() {
    let _serial = SERIAL.lock().await;
    let env = Env::new();
    configure(&env.home(), false, "", None);
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = asked.clone();
    let ask: Ask = Arc::new(move |use_, _, _| match use_ {
        Use::NeedsPlan => choice(2),
        Use::Difficulty => {
            counter.fetch_add(1, Ordering::SeqCst);
            score(4)
        }
        Use::Coverage | Use::Scope | Use::Requirement => noul(0.9, true),
        _ => unsure(),
    });
    let script = vec![plan_call("p", "change a", vec![task("T1", &["a.txt"])]), done("planned"), done("task done")];
    let provider = ScriptedProvider::new(script);
    let o = open(&env.home(), &env.root, provider, ask, vec![], Approvals::DenyAll, |_| {});
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    run_turn(&mut front, "add the feature").await;
    finish(front, handle).await;
    assert!(asked.load(Ordering::SeqCst) > 0, "the judge was never asked for a difficulty");
    let columns = rows(&env, "SELECT name FROM pragma_table_info('routing_outcomes') WHERE name IN ('laya_difficulty', 'judge_difficulty')");
    assert_eq!(columns, [["judge_difficulty".to_string()]], "the stored column has the new name");
    let stored = rows(&env, "SELECT judge_difficulty FROM routing_outcomes");
    assert_eq!(stored.len(), 1, "{stored:?}");
    let value: f32 = stored[0][0].parse().unwrap_or_else(|_| panic!("no judge difficulty stored: {stored:?}"));
    assert!((value - 1.0).abs() < 1e-3, "{stored:?}");
}

