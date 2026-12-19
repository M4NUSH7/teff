//! `orchestrators.ttl` with a controlled clock: a stopped orchestrator expires, drops its state
//! and ends its session, stays listed until killed, and cannot be switched to.

use crate::loop_common;
use crate::subagents_kit as kit;
use crate::orchestrators_kit as okit;

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use kit::{Fleet, configure, direct_ask, open};
use loop_common::*;
use okit::*;
use teff_core::orchestrators::Clock;
use teff_core::protocol::{Event, FrontEnd, Op, OrchestratorState};
use teff_core::session::Approvals;

type Now = Arc<Mutex<SystemTime>>;

async fn barrier(front: &mut FrontEnd) -> Vec<Event> {
    front.ops.send(Op::AgentInterrupt { agent: "barrier-0".into() }).await.unwrap();
    until(front, |e| matches!(e, Event::Error { message } if message.contains("barrier-0"))).await
}

fn advance(now: &Now, by: Duration) {
    *now.lock().unwrap() += by;
}

#[tokio::test]
async fn a_stopped_orchestrator_expires_after_the_ttl_and_stays_listed_until_killed() {
    let env = Env::new();
    configure(&env.home(), "manual", "[orchestrators]\nttl = '1m'\n", None);
    let now: Now = Arc::new(Mutex::new(SystemTime::now()));
    let clock = Clock { now: { let now = now.clone(); Arc::new(move || *now.lock().unwrap()) }, every: Duration::from_millis(50) };
    let router = Router::standard();
    let o = open(&env.home(), &env.root, Fleet::single(router.clone()), direct_ask(), Approvals::DenyAll, move |b| {
        b.put(Arc::new(clock));
    });
    let (mut front, handle) = (o.front, o.handle);
    let (first, _) = started(&mut front).await;
    let turn = run_turn(&mut front, "first").await;
    assert!(error_messages(&turn).is_empty(), "{turn:?}");

    command(&mut front, "handoff-next", "").await;
    until(&mut front, |e| orchestrators(e).is_some_and(|(l, c)| c == "orchestrator-2" && l.len() == 2)).await;

    // Within the ttl it stays stopped, with its minutes counting down.
    advance(&now, Duration::from_secs(30));
    tokio::time::sleep(Duration::from_millis(250)).await;
    command(&mut front, "orchestrator", "").await;
    let lines = findings(&barrier(&mut front).await);
    assert!(lines.iter().any(|l| l.starts_with("1  stopped") && l.ends_with("1m")), "{lines:?}");

    // Past it, the next check expires it: state dropped, kept in the list.
    advance(&now, Duration::from_secs(31));
    let events = until(&mut front, |e| orchestrators(e).is_some_and(|(l, _)| l[0].state == OrchestratorState::Expired)).await;
    let (list, current) = orchestrators(events.last().unwrap()).unwrap();
    assert_eq!(current, "orchestrator-2");
    assert_eq!(list.len(), 2, "an expired orchestrator stays in the strip");
    assert!(list[0].expires.is_some() && list[0].stopped.is_some());
    let at_expiry = kit::rows(&env.db(), "SELECT id, ended_at IS NOT NULL FROM sessions WHERE role = 'orchestrator'");
    assert!(
        at_expiry.iter().any(|r| r[0] == first.0 && r[1] == "1"),
        "the session ended at expiry, before any /orchestrator-kill: {at_expiry:?}"
    );

    command(&mut front, "orchestrator", "1").await;
    let refused = error_messages(&barrier(&mut front).await);
    assert!(
        refused.iter().any(|m| m.starts_with("orchestrator-1 expired") && m.contains("min ago") && m.contains("(orchestrators.ttl 1m)")),
        "{refused:?}"
    );
    command(&mut front, "orchestrator", "").await;
    let lines = findings(&barrier(&mut front).await);
    assert!(lines.iter().any(|l| l.starts_with("1  expired") && l.ends_with("expired")), "{lines:?}");

    command(&mut front, "orchestrator-kill", "1").await;
    let after = until(&mut front, |e| orchestrators(e).is_some_and(|(l, _)| l.len() == 1)).await;
    let (list, _) = orchestrators(after.last().unwrap()).unwrap();
    assert_eq!(states(list), [(2, OrchestratorState::Working)]);
    finish(front, handle).await;

    let rows = kit::rows(&env.db(), "SELECT id, ended_at IS NOT NULL FROM sessions WHERE role = 'orchestrator'");
    assert!(rows.iter().any(|r| r[0] == first.0 && r[1] == "1"), "the expired session was ended: {rows:?}");
}
