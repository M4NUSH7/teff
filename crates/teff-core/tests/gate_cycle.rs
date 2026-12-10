use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use teff_core::gate::oracles::{AskerDepth, AskerKeyword, AskerRisk};
use teff_core::judge_context::JudgeContextSource;
use teff_core::overrides::{AskerIntent, OverrideGate};
use teff_core::plan_gate::PlanGate;
use teff_core::policy::Policy;
use teff_core::protocol::Op;
use teff_core::session::{SessionOptions, open, prepare_in};
use teff_core::sot::SotState;
use teff_core::testing::{ScriptedProvider, StaticModels};
use teff_gate::ask::{Asker, unknown};
use teff_store::TeffHome;

#[tokio::test]
async fn a_closed_session_frees_its_judge_engine() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("project");
    std::fs::create_dir(&root).unwrap();
    let home = TeffHome::at(temp.path().join("home"));
    let prepared = prepare_in(home.clone(), &root).unwrap();
    let context = prepare_in(home.clone(), &root).unwrap();
    let warmed = Arc::new(AtomicBool::new(false));
    // The scripted asker holds an engine whose lifetime the probe watches.
    let engine = Arc::new(());
    let fake_probe = Arc::downgrade(&engine);
    let ask = {
        let warmed = warmed.clone();
        Asker::scripted(Arc::new(move |_, _, questions| {
            let _engine = &engine;
            warmed.store(true, Ordering::Release);
            questions.iter().map(|_| unknown(0)).collect()
        }))
    };
    let ask = Arc::new(ask);
    let judge = Arc::downgrade(&ask);
    let session_ask = ask.clone();
    let (front, handle) = open(
        prepared,
        SessionOptions {
            builder: Some(Box::new(move |b| {
                let db = b.db().unwrap().clone();
                session_ask.set_context_source(Arc::new(JudgeContextSource::new(b, &context, db)));
                b.get::<PlanGate>()
                    .unwrap()
                    .set_depth_oracle(Arc::new(AskerDepth::new(session_ask.clone())));
                b.get::<SotState>()
                    .unwrap()
                    .set_oracle(Arc::new(AskerKeyword(session_ask.clone())));
                b.get::<OverrideGate>()
                    .unwrap()
                    .set_intent(Arc::new(AskerIntent(session_ask.clone())));
                b.get::<Policy>()
                    .unwrap()
                    .set_risk_oracle(Arc::new(AskerRisk(session_ask.clone())));
                b.put(session_ask);
                b.models(Arc::new(StaticModels::new(Arc::new(
                    ScriptedProvider::new(vec![]),
                ))));
            })),
            ..Default::default()
        },
    )
    .unwrap();
    let probes = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let probes = vec![fake_probe.clone()];
            if warmed.load(Ordering::Acquire) {
                break probes;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the plan oracle warm-up must load a judge engine within five seconds");
    drop(ask);
    assert!(probes.iter().all(|probe| probe.upgrade().is_some()));
    tokio::time::timeout(Duration::from_secs(5), async {
        front.ops.send(Op::Shutdown).await.unwrap();
        drop(front);
        handle.wait().await.unwrap();
    })
    .await
    .expect("session shutdown timed out");
    tokio::time::timeout(Duration::from_secs(5), async {
        while probes.iter().any(|probe| probe.upgrade().is_some()) || judge.upgrade().is_some() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a closed session retained its judge engine");
}
