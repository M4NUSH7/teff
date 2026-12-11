//! A pause saved while the writer runs is still there when `work` returns.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use loop_common::{Env, FnHook, finish, run_turn, started};
use serde_json::json;
use teff_core::engine::{EngineBuilder, EngineError, Pipeline, Turn};
use teff_core::hooks::{HookEvent, HookKind, HookReply};
use teff_core::kernel::milestone::work;
use teff_core::kernel::types::{KernelState, Milestone, PauseReason, Size};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_store::Db;

/// The state `work` left in memory and the one it saved.
type Left = (KernelState, KernelState);

struct RunWork {
    out: Arc<Mutex<Option<Left>>>,
}

impl Pipeline for RunWork {
    fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
        Box::pin(async move {
            let mut state = KernelState::new(&t.session().0, Size::Small);
            let milestone = Milestone {
                id: "M1".into(),
                title: "Add parser".into(),
                goal: "goal".into(),
                write_set: vec!["a.txt".into()],
                commands: Vec::new(),
                done: false,
            };
            work(t, &mut state, &milestone, None).await.expect("work succeeds");
            let saved = KernelState::load(t.db(), &state.session).unwrap().expect("the state row");
            *self.out.lock().unwrap() = Some((state, saved));
            Ok(())
        })
    }
}

#[tokio::test]
async fn pause_written_during_the_run_is_kept() {
    let env = Env::new();
    kit::configure(&env.home(), "auto", "", Some(json!({"kernel": {"enabled": true}})));
    let script = ScriptedProvider::new(vec![tool_reply("", &[("c1", "echo", json!({"text": "hi"}))]), text_reply("done")]);
    let out = Arc::new(Mutex::new(None));
    let pipeline = Arc::new(RunWork { out: out.clone() });
    let extra = move |b: &mut EngineBuilder| {
        let db: Arc<Db> = b.db().expect("a database").clone();
        b.hook(FnHook::new("pause", &[HookKind::PreTool], move |event| {
            if let HookEvent::PreTool { session, .. } = event {
                KernelState::mark_paused(&db, &session.0, PauseReason::ContextTooLong).expect("the row is saved before the run");
            }
            HookReply::default()
        }));
        b.pipeline(pipeline);
    };
    let o = kit::open(&env.home(), &env.root, kit::Fleet::single(script), kit::direct_ask(), Approvals::DenyAll, extra);
    let (mut front, handle) = (o.front, o.handle);
    started(&mut front).await;
    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert!(kit::errors(&events).is_empty(), "{events:?}");

    let (state, saved) = out.lock().unwrap().take().expect("the job ran");
    assert_eq!(saved.paused, Some(PauseReason::ContextTooLong), "the pause is still saved");
    assert_eq!(state.paused, Some(PauseReason::ContextTooLong), "the caller sees the pause too");
    assert_eq!(saved.lease, None, "the lease is released");
}
