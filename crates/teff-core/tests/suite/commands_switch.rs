//! `/new` and `/clear` are instant: the new session begins first and the old one ends in the
//! background; a failed begin keeps the old session (ADR 0008 A.7).

use crate::commands_common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use commands_common::*;
use futures_util::future::BoxFuture;
use teff_core::commands::{Command, CommandSpec, Registry};
use teff_core::engine::CommandCx;
use teff_core::hooks::{Hook, HookEvent, HookKind, HookReply};
use teff_core::protocol::{Event, FrontEnd, Op, SessionId};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};

const HOOK_SLEEP: Duration = Duration::from_millis(1500);

/// A `SessionEnd` hook that sleeps, recording which sessions it ended and when it finished.
#[derive(Default)]
struct SlowEnd {
    ended: Mutex<Vec<(SessionId, Instant)>>,
}

impl Hook for SlowEnd {
    fn name(&self) -> &str {
        "slow-end"
    }

    fn wants(&self, kind: HookKind, _tool: Option<&str>) -> bool {
        kind == HookKind::SessionEnd
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move {
            tokio::time::sleep(HOOK_SLEEP).await;
            if let HookEvent::SessionEnd { session } = ev {
                self.ended.lock().unwrap().push((session.clone(), Instant::now()));
            }
            HookReply::default()
        })
    }
}

/// `/switch-to <id>`: `cx.switch_session(Some(id))` with no checks, so a bad id reaches the
/// engine's begin.
struct SwitchTo(CommandSpec);

impl Command for SwitchTo {
    fn spec(&self) -> &CommandSpec {
        &self.0
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move { cx.switch_session(Some(SessionId(args.to_string()))) })
    }
}

fn session(env: &Env, script: ScriptedProvider, hook: Arc<SlowEnd>) -> (FrontEnd, SessionHandle) {
    engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.hook(hook);
        b.get::<Registry>()
            .expect("the registry is installed")
            .register(Arc::new(SwitchTo(CommandSpec::new("switch-to", "switch", "/switch-to <id>"))));
    })
}

fn ended_at(env: &Env, session: &SessionId) -> Option<i64> {
    env.db()
        .read(|c| Ok(c.query_row("SELECT ended_at FROM sessions WHERE id = ?1", [&session.0], |r| r.get(0))?))
        .unwrap()
}

async fn switch_is_instant(name: &str) {
    let env = Env::new();
    let hook = Arc::new(SlowEnd::default());
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]), hook.clone());
    let (first, _) = start(&mut front).await;

    let sent = Instant::now();
    front
        .ops
        .send(Op::SlashCommand { name: name.into(), args: String::new() })
        .await
        .unwrap();
    let events = until(&mut front, |e| matches!(e, Event::SessionStarted { .. })).await;
    let waited = sent.elapsed();
    let Some(Event::SessionStarted { session: second, .. }) = events.last() else {
        panic!("{events:?}");
    };
    assert_ne!(*second, first);
    assert!(waited < HOOK_SLEEP, "/{name}: the new session waited {waited:?} for the old one's SessionEnd hook");
    let new_started = Instant::now();
    let second = second.clone();

    finish(front, handle).await;
    let ended = hook.ended.lock().unwrap().clone();
    let old_end = ended.iter().find(|(s, _)| *s == first).expect("the old session's SessionEnd ran");
    assert!(old_end.1 > new_started, "the old session ended after the new one started");
    assert!(ended_at(&env, &first).is_some(), "the old session is ended in the store");
    assert!(ended_at(&env, &second).is_some());
}

#[tokio::test]
async fn new_starts_a_fresh_session_without_waiting_for_the_old_ones_end_hook() {
    switch_is_instant("new").await;
}

#[tokio::test]
async fn clear_starts_a_fresh_session_without_waiting_for_the_old_ones_end_hook() {
    switch_is_instant("clear").await;
}

#[tokio::test]
async fn a_failing_begin_keeps_the_old_session_running_and_current() {
    let env = Env::new();
    let hook = Arc::new(SlowEnd::default());
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![text_reply("still here")]), hook.clone());
    let (first, _) = start(&mut front).await;

    let events = command(&mut front, "switch-to", "no-such-session").await;
    assert!(!events.iter().any(|e| matches!(e, Event::SessionStarted { .. })), "{events:?}");
    assert_eq!(errors(&events).len(), 1, "{events:?}");
    assert!(hook.ended.lock().unwrap().is_empty(), "the old session was not ended");
    assert_eq!(ended_at(&env, &first), None);

    front.ops.send(Op::UserPrompt { images: Vec::new(), text: "hello".into() }).await.unwrap();
    until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    finish(front, handle).await;
    let turns: i64 = env
        .db()
        .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM messages WHERE session_id = ?1", [&first.0], |r| r.get(0))?))
        .unwrap();
    assert_eq!(turns, 2, "the prompt and its answer belong to the old session");
    let ended = hook.ended.lock().unwrap().clone();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].0, first);
}
