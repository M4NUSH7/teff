//! Agent display ids (`W-A12F`): the derivation and the collision rule, parsing and resolving an
//! input, `/agents <id>`, `/reply <id>`, and the engine's events and `/agents` rows agreeing with
//! the derivation. The internal ids and stored values stay as they were.

use crate::loop_common;
use crate::subagents_kit as kit;

use std::sync::{Arc, Mutex};

use kit::*;
use loop_common::*;
use teff_core::mailbox::{Addr, Mailbox, NewMessage};
use teff_core::protocol::{AgentId, Event, FrontEnd, MessageKind, MessageStatus, Op, SessionId};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::subagents::display::{Known, ResolveError, display_id, initial_of, parse_display, peer_sessions, resolve};
use teff_core::testing::{ScriptedProvider, Step};

/// A 32-digit session id ending in `tail`.
fn sid(tail: &str) -> SessionId {
    SessionId(format!("{tail:0>32}"))
}

fn known(agent: &str, session: SessionId) -> Known {
    Known { agent: AgentId::from(agent), session }
}

#[test]
fn the_id_is_the_initial_and_the_last_four_hex_digits_in_upper_case() {
    assert_eq!(display_id('w', &sid("0123abcd"), &[]), "W-ABCD");
    assert_eq!(display_id('O', &SessionId("0192f0c1a2b34d5e8f60718293a4b5c6".into()), &[]), "O-B5C6");
    assert_eq!(display_id('I', &sid("a12f"), &[sid("beef")]), "I-A12F");
}

#[test]
fn another_agent_with_the_same_four_digits_makes_both_use_six() {
    let (a, b) = (sid("11a12f"), sid("22a12f"));
    let peers = [a.clone(), b.clone()];
    assert_eq!(display_id('W', &a, &peers), "W-11A12F");
    assert_eq!(display_id('R', &b, &peers), "R-22A12F");
    // the agent's own session in the peer set is not a clash
    assert_eq!(display_id('W', &a, std::slice::from_ref(&a)), "W-A12F");
    // a third agent with other digits keeps four
    let c = sid("33beef");
    assert_eq!(display_id('E', &c, &[a, b, c.clone()]), "E-BEEF");
}

#[test]
fn the_peer_set_is_the_agents_and_the_orchestrators_each_once() {
    let (agent, orchestrator) = (sid("11a12f"), sid("22a12f"));
    let peers = peer_sessions([&agent, &agent], [&orchestrator, &agent]);
    assert_eq!(peers, [agent.clone(), orchestrator.clone()]);
    // An orchestrator that spawned nothing still makes a clashing agent widen, and the other way round.
    assert_eq!(display_id('W', &agent, &peers), "W-11A12F");
    assert_eq!(display_id('O', &orchestrator, &peers), "O-22A12F");
}

#[test]
fn the_initial_comes_from_the_label() {
    for (label, initial) in [
        ("orchestrator", 'O'),
        ("implementor", 'I'),
        ("worker", 'W'),
        ("explore", 'E'),
        ("reviewer", 'R'),
        ("utility", 'U'),
        ("planner", 'P'),
        ("auditor", 'A'),
    ] {
        assert_eq!(initial_of(label), initial, "{label}");
    }
}

#[test]
fn parse_display_splits_the_initial_and_the_upper_case_hex_part() {
    assert_eq!(parse_display("W-A12F"), Some(('W', "A12F".to_string())));
    assert_eq!(parse_display("w-a12f34"), Some(('W', "A12F34".to_string())));
    for bad in ["", "W", "W-", "W-A1", "W-A12F345", "WW-A12F", "-A12F", "1-A12F", "W-A12!", "worker-1"] {
        assert_eq!(parse_display(bad), None, "{bad:?}");
    }
}

#[test]
fn resolve_takes_the_label_and_four_or_six_digits_with_or_without_the_initial_in_any_case() {
    let list = [known("worker-1", sid("11a12f")), known("explore-1", sid("22beef")), known("orchestrator-1", sid("33c0de"))];
    for input in ["worker-1", "WORKER-1", "W-A12F", "w-a12f", "a12f", "A12F", "W-11A12F", "11a12f", " a12f "] {
        assert_eq!(resolve(input, &list).unwrap().agent, AgentId::from("worker-1"), "{input:?}");
    }
    for input in ["explore-1", "e-beef", "BEEF", "22beef"] {
        assert_eq!(resolve(input, &list).unwrap().agent, AgentId::from("explore-1"), "{input:?}");
    }
    assert_eq!(resolve("O-C0DE", &list).unwrap().agent, AgentId::from("orchestrator-1"));
    // the wrong initial names nobody
    assert_eq!(resolve("R-A12F", &list), Err(ResolveError::None("R-A12F".into())));
    assert_eq!(resolve("ffff", &list), Err(ResolveError::None("ffff".into())));
    assert_eq!(resolve("", &list), Err(ResolveError::None(String::new())));
}

#[test]
fn four_digits_that_match_two_agents_are_an_error_naming_both_six_digit_ids() {
    let list = [known("worker-1", sid("11a12f")), known("worker-2", sid("22a12f"))];
    let error = resolve("a12f", &list).unwrap_err();
    assert_eq!(error, ResolveError::Ambiguous(vec!["W-11A12F".into(), "W-22A12F".into()]));
    let text = error.to_string();
    assert!(text.contains("W-11A12F") && text.contains("W-22A12F"), "{text}");
    // six digits, or the label, settle it
    assert_eq!(resolve("22a12f", &list).unwrap().agent, AgentId::from("worker-2"));
    assert_eq!(resolve("w-11a12f", &list).unwrap().agent, AgentId::from("worker-1"));
    assert_eq!(resolve("worker-2", &list).unwrap().agent, AgentId::from("worker-2"));
    // the same four under another initial is not a clash for an input that gives the initial
    let mixed = [known("worker-1", sid("11a12f")), known("reviewer-1", sid("22a12f"))];
    assert_eq!(resolve("r-a12f", &mixed).unwrap().agent, AgentId::from("reviewer-1"));
    assert!(matches!(resolve("a12f", &mixed), Err(ResolveError::Ambiguous(_))));
}

/// Two agents, `explore-1` running and `worker-1` queued behind it, and the engine idle again.
struct Fixture {
    _env: Env,
    front: FrontEnd,
    handle: SessionHandle,
    root: SessionId,
    events: Vec<Event>,
    mailbox: Arc<Mailbox>,
}

async fn two_agents() -> Fixture {
    let env = Env::new();
    configure(&env.home(), "manual", "[subagents]\nmax = 1\n", None);
    let script = ScriptedProvider::steps(vec![
        Step::Respond(spawn_call("s1", vec![agent("explore", "first"), agent("worker", "second")])),
        Step::Hang(vec![]),
        Step::Hang(vec![]),
    ]);
    let slot: Arc<Mutex<Option<Arc<Mailbox>>>> = Arc::default();
    let put = slot.clone();
    let o = open(&env.home(), &env.root, Fleet::single(script), direct_ask(), Approvals::DenyAll, move |b| {
        *put.lock().unwrap() = b.get::<Mailbox>();
    });
    let (mut front, handle) = (o.front, o.handle);
    let (root, _) = started(&mut front).await;
    prompt(&mut front, "explore").await;
    let mut events = until(&mut front, |e| matches!(e, Event::SubagentQueued { .. })).await;
    front.ops.send(Op::Interrupt).await.unwrap();
    events.extend(until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await);
    let mailbox = slot.lock().unwrap().clone().expect("the mailbox is installed");
    Fixture { _env: env, front, handle, root, events, mailbox }
}

impl Fixture {
    /// The session an agent's lifecycle event carried.
    fn session_of(&self, agent: &str) -> SessionId {
        self.events
            .iter()
            .find_map(|e| match e {
                Event::SubagentStarted { agent: a, session, .. } | Event::SubagentQueued { agent: a, session, .. } if a.0 == agent => session.clone(),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no session on the events of {agent}: {:?}", self.events))
    }

    async fn command(&mut self, name: &str, args: &str) {
        self.front.ops.send(Op::SlashCommand { name: name.into(), args: args.into() }).await.unwrap();
    }

    async fn finish(self) {
        finish(self.front, self.handle).await;
    }
}

#[tokio::test]
async fn lifecycle_events_carry_the_session_and_the_internal_ids_are_unchanged() {
    let mut fx = two_agents().await;
    let seen = lifecycle(&fx.events);
    assert!(seen.contains(&"started explore-1".to_string()) && seen.contains(&"queued worker-1".to_string()), "{seen:?}");
    let (explore, worker) = (fx.session_of("explore-1"), fx.session_of("worker-1"));
    assert_ne!(explore, worker);
    assert_ne!(explore, fx.root);
    fx.command("agents", "").await;
    let menu = until(&mut fx.front, |e| matches!(e, Event::Menu { menu, .. } if menu == "agents")).await;
    let Some(Event::Menu { rows, .. }) = menu.last().cloned() else { panic!("{menu:?}") };
    // the row keys, and so every id the engine acts on, are the internal ones
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).take(2).collect();
    assert_eq!(keys, ["agent:explore-1", "agent:worker-1"]);
    fx.finish().await;
}

#[tokio::test]
async fn the_agents_menu_shows_the_same_id_as_the_derivation() {
    let mut fx = two_agents().await;
    let (explore, worker) = (fx.session_of("explore-1"), fx.session_of("worker-1"));
    let peers = [explore.clone(), worker.clone(), fx.root.clone()];
    fx.command("agents", "").await;
    let menu = until(&mut fx.front, |e| matches!(e, Event::Menu { menu, .. } if menu == "agents")).await;
    let Some(Event::Menu { rows, .. }) = menu.last().cloned() else { panic!("{menu:?}") };
    assert_eq!(rows[0].cells[0], format!("explore-1 {}", display_id('E', &explore, &peers)));
    assert_eq!(rows[1].cells[0], format!("worker-1 {}", display_id('W', &worker, &peers)));
    let orchestrator = rows.iter().find(|r| r.key == "role:orchestrator").unwrap();
    assert!(orchestrator.cells[0].starts_with("orchestrator O-"), "{:?}", orchestrator.cells);
    assert_eq!(rows[0].cells[1], "explore", "the other columns are as before");
    fx.finish().await;
}

#[tokio::test]
async fn agents_with_an_id_focuses_the_agent_by_label_or_display_id() {
    let mut fx = two_agents().await;
    let explore = fx.session_of("explore-1");
    let hex: String = explore.0.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    for arg in [
        "explore-1".to_string(),
        format!("E-{}", hex.to_uppercase()),
        format!("e-{}", hex.to_lowercase()),
        hex.to_uppercase(),
        hex.to_lowercase(),
    ] {
        fx.command("agents", &arg).await;
        let seen = until(&mut fx.front, |e| matches!(e, Event::FocusAgent { .. } | Event::Error { .. })).await;
        assert!(
            matches!(seen.last(), Some(Event::FocusAgent { agent }) if agent.0 == "explore-1"),
            "{arg}: {seen:?}"
        );
        assert!(!seen.iter().any(|e| matches!(e, Event::Menu { .. })), "an id focuses without opening the menu: {arg}");
    }
    fx.finish().await;
}

#[tokio::test]
async fn agents_with_an_unknown_id_is_an_error() {
    let mut fx = two_agents().await;
    fx.command("agents", "nobody-9").await;
    let seen = until(&mut fx.front, |e| matches!(e, Event::FocusAgent { .. } | Event::Error { .. })).await;
    assert!(matches!(seen.last(), Some(Event::Error { message }) if message.contains("no agent nobody-9")), "{seen:?}");
    fx.finish().await;
}

fn post(fx: &Fixture, from: &str, subject: &str) -> i64 {
    fx.mailbox
        .post(NewMessage {
            session: fx.root.clone(),
            from: from.into(),
            to: Addr::Orchestrator,
            kind: MessageKind::Question,
            task: None,
            subject: subject.into(),
            body: "body".into(),
            detail: None,
            blocking: true,
        })
        .unwrap()
}

fn status(fx: &Fixture, id: i64) -> MessageStatus {
    fx.mailbox.get(id).unwrap().status
}

/// Waits until the command has answered the message.
async fn answered(fx: &mut Fixture, id: i64) {
    for _ in 0..200 {
        if status(fx, id) == MessageStatus::Answered {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("message {id} was not answered");
}

#[tokio::test]
async fn reply_with_a_display_id_answers_that_agents_oldest_open_message() {
    let mut fx = two_agents().await;
    let explore = fx.session_of("explore-1");
    let hex: String = explore.0.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
    let (first, second, other) = (post(&fx, "explore-1", "one"), post(&fx, "explore-1", "two"), post(&fx, "worker-1", "three"));

    fx.command("reply", &format!("e-{} use a.rs", hex.to_lowercase())).await;
    answered(&mut fx, first).await;
    assert_eq!(status(&fx, first), MessageStatus::Answered);
    assert_eq!(fx.mailbox.get(first).unwrap().answer.as_deref(), Some("use a.rs"));
    assert_eq!(status(&fx, second), MessageStatus::Open, "only the oldest");
    assert_eq!(status(&fx, other), MessageStatus::Open, "another agent's message is left");

    // the bare digits, then the label, take the next one
    // an all-digit tail is a message number to /reply, so that form takes the label then
    let bare = if hex.chars().all(|c| c.is_ascii_digit()) { format!("E-{hex}") } else { hex.to_uppercase() };
    fx.command("reply", &format!("{bare} use b.rs")).await;
    answered(&mut fx, second).await;
    assert_eq!(fx.mailbox.get(second).unwrap().answer.as_deref(), Some("use b.rs"));

    // a number keeps today's meaning
    fx.command("reply", &format!("{other} use c.rs")).await;
    answered(&mut fx, other).await;
    assert_eq!(fx.mailbox.get(other).unwrap().answer.as_deref(), Some("use c.rs"));
    fx.finish().await;
}

#[tokio::test]
async fn reply_with_the_label_or_an_agent_with_nothing_open() {
    let mut fx = two_agents().await;
    let id = post(&fx, "worker-1", "pick one");
    fx.command("reply", "worker-1 go left").await;
    answered(&mut fx, id).await;
    assert_eq!(fx.mailbox.get(id).unwrap().answer.as_deref(), Some("go left"));

    fx.command("reply", "worker-1 again").await;
    let seen = until(&mut fx.front, |e| matches!(e, Event::Error { .. })).await;
    assert!(matches!(seen.last(), Some(Event::Error { message }) if message == "no open message from worker-1"), "{seen:?}");
    fx.finish().await;
}

#[tokio::test]
async fn reply_still_takes_the_only_open_message_without_an_id() {
    let mut fx = two_agents().await;
    let id = post(&fx, "explore-1", "pick one");
    fx.command("reply", "go right").await;
    answered(&mut fx, id).await;
    assert_eq!(fx.mailbox.get(id).unwrap().answer.as_deref(), Some("go right"));
    fx.finish().await;
}
