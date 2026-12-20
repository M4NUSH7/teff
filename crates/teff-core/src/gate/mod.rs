//! Evidence gates and the local question boundary installed at session open.
mod action;
pub mod affected;
pub mod basediff;
mod bridge;
mod codec;
mod evidence;
pub mod oracles;
pub mod runner;
pub mod store;
pub mod view;

pub use bridge::{GateBridge, LeaseCheck, MemorySource, Outcome};
pub use store::DecisionSink;

use crate::{engine::EngineBuilder, session::Prepared};
use std::sync::Arc;
use teff_gate::ask::Asker;

pub fn install(b: &mut EngineBuilder, p: &Prepared) {
    let (Some(db), Some(facts)) = (b.db().cloned(), b.facts().cloned()) else {
        return;
    };
    b.get::<crate::commands::Registry>().inspect(|r| r.register(Arc::new(view::GateCommand::default())));
    let sink = Arc::new(DecisionSink::new(db.clone()));
    let ask = Arc::new(Asker::new(
        Arc::new(crate::tokens::count),
        Some(sink.clone()),
    ));
    let judge = &p.settings.config.judge;
    ask.set_mode(judge.mode);
    crate::judge_privacy::install(b, p, &ask, &sink);
    ask.set_context_source(Arc::new(crate::judge_context::JudgeContextSource::new(b, p, db.clone())));
    let bridge = Arc::new(GateBridge::new(
        ask.clone(),
        db,
        b.index().cloned(),
        b.get(),
        Arc::new(p.settings.clone()),
        p.project.root.clone(),
        p.folder.clone(),
        sink,
        facts,
    ));
    install_oracles(b, ask.clone());
    b.put(ask);
    b.put(bridge.clone());
    b.write_check(bridge.clone());
    b.turn_part(bridge.clone());
    b.hook(bridge);
}

fn install_oracles(b: &mut EngineBuilder, ask: Arc<Asker>) {
    // [SOT:kernel:first-depth] Installed before any source resolves; each call asks the asker, so a later source answers the first depth.
    if let Some(plan) = b.get::<crate::plan_gate::PlanGate>() {
        plan.set_depth_oracle(Arc::new(oracles::AskerDepth::new(ask.clone())));
    }
    if !(ask.has_remote() || ask.available()) {
        return;
    }
    b.get::<crate::overrides::OverrideGate>().inspect(|g| g.set_intent(Arc::new(crate::overrides::AskerIntent(ask.clone()))));
    if let Some(policy) = b.get::<crate::policy::Policy>() {
        policy.set_risk_oracle(Arc::new(oracles::AskerRisk(ask.clone())));
    }
    if let Some(sot) = b.get::<crate::sot::SotState>() {
        sot.set_oracle(Arc::new(oracles::AskerKeyword(ask)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn oracles_require_enabled_and_available_asker() {
        use crate::permission::{PermissionRequest, Permissions, Verdict};
        use crate::protocol::{PermissionMode, Role};
        use crate::tool::{Action, ActionKind};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            "[permissions]\nmode='auto'\nask=[]\n",
        )
        .unwrap();
        let prepared = crate::session::prepare_in(teff_store::TeffHome::at(home), &root).unwrap();
        for (available, expected) in [(false, false), (true, true)] {
            let calls = Arc::new(AtomicUsize::new(0));
            let count = calls.clone();
            let ask = Arc::new(if available {
                Asker::scripted(Arc::new(move |_, _, qs| {
                    count.fetch_add(1, Ordering::SeqCst);
                    qs.iter().map(|_| teff_gate::ask::unknown(0)).collect()
                }))
            } else {
                Asker::new(Arc::new(crate::tokens::count), None)
            });
            let mut builder = EngineBuilder::new();
            crate::policy::install(&mut builder, &prepared);
            crate::sot::install(&mut builder, &prepared);
            install_oracles(&mut builder, ask);
            assert_eq!(
                builder
                    .get::<crate::sot::SotState>()
                    .unwrap()
                    .oracle()
                    .is_some(),
                expected
            );
            let policy = builder.get::<crate::policy::Policy>().unwrap();
            let mut action = Action::new(ActionKind::Shell, "classify only");
            action.command = Some("gate-fixture-command".into());
            let input = serde_json::json!({"command":"gate-fixture-command"});
            let actions = [action];
            let request = PermissionRequest {
                tool: "shell",
                input: &input,
                actions: &actions,
                role: Role::Orchestrator,
                mode: PermissionMode::Auto,
                root: &prepared.project.root,
                write_set: None,
                hook: None,
            };
            let verdict = policy.check(&request).await;
            assert_eq!(matches!(verdict, Verdict::Ask { .. }), expected);
            if !expected {
                assert!(matches!(verdict, Verdict::Allow { .. }));
            }
            assert_eq!(calls.load(Ordering::SeqCst), usize::from(expected));
        }
    }
}
