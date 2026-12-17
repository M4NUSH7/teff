//! The blocking ask: answer, timeout, at-once defaults, cancel and the engine op (acceptance 5, 6, 7, 8, 11).

use crate::loop_common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use loop_common::*;
use teff_core::config::AgentsCfg;
use teff_core::mailbox::{AnswerError, Addr, MailSink, Mailbox, NewMessage, PostError, Reply, Responders};
use teff_core::protocol::{DecidedBy, Decision, Event, MessageKind, MessageStatus, Op, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_store::Db;
use tokio::sync::watch;

#[derive(Default)]
struct Collector(Mutex<Vec<Event>>);

impl MailSink for Collector {
    fn event(&self, ev: Event) {
        self.0.lock().unwrap().push(ev);
    }
}

struct Probe(AtomicBool);

impl Responders for Probe {
    fn available(&self, _session: &SessionId) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

struct Kit {
    _dir: tempfile::TempDir,
    mail: Mailbox,
    events: Arc<Collector>,
}

fn kit(cfg: AgentsCfg, interactive: bool) -> Kit {
    let dir = tempfile::tempdir().unwrap();
    let db = Arc::new(Db::open(&dir.path().join("p").join("teff.db")).unwrap());
    db.write(|tx| {
        tx.execute(
            "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1','orchestrator','manual','efficient',1,1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let mail = Mailbox::new(db, cfg);
    let events = Arc::new(Collector::default());
    mail.set_sink(events.clone());
    mail.set_interactive(interactive);
    Kit { _dir: dir, mail, events }
}

fn session() -> SessionId {
    "s1".into()
}

fn question(from: &str) -> NewMessage {
    NewMessage {
        session: session(),
        from: from.into(),
        to: Addr::Orchestrator,
        kind: MessageKind::Question,
        task: None,
        subject: "which file?".into(),
        body: String::new(),
        detail: None,
        blocking: false,
    }
}

fn default_reply() -> (Decision, String) {
    (Decision::Deny, "no answer".into())
}

type Asked = tokio::task::JoinHandle<Result<Reply, PostError>>;

fn spawn_ask(mail: &Mailbox, new: NewMessage, mut cancel: watch::Receiver<bool>) -> Asked {
    let mail = mail.clone();
    tokio::spawn(async move { mail.ask(new, default_reply(), &mut cancel).await })
}

async fn open_ids(mail: &Mailbox, count: usize) -> Vec<i64> {
    for _ in 0..500 {
        let ids: Vec<i64> = mail.open(&session()).iter().map(|m| m.id).collect();
        if ids.len() >= count {
            return ids;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the ask never posted {count} message(s)");
}

async fn joined(task: Asked) -> Reply {
    tokio::time::timeout(Duration::from_secs(10), task).await.expect("the ask did not end").unwrap().unwrap()
}

#[tokio::test]
async fn an_answer_ends_the_ask() {
    let k = kit(AgentsCfg::default(), true);
    let (_tx, rx) = watch::channel(false);
    let task = spawn_ask(&k.mail, question("a1"), rx);
    let id = open_ids(&k.mail, 1).await[0];
    let row = k.mail.get(id).unwrap();
    assert!(row.blocking && row.due_ms.is_some());
    k.mail.answer(id, Decision::Answer, "use b.rs", DecidedBy::Orchestrator).unwrap();
    assert_eq!(joined(task).await, Reply::Answered { decision: Decision::Answer, text: "use b.rs".into(), by: DecidedBy::Orchestrator });
    let states: Vec<MessageStatus> = k
        .events
        .0
        .lock()
        .unwrap()
        .iter()
        .filter(|e| !matches!(e, Event::ReplyDeadline { .. }))
        .map(|e| match e {
            Event::AgentMessage { message } => message.status,
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(states, [MessageStatus::Open, MessageStatus::Answered], "one event on post, one on the state change");
}

#[tokio::test]
async fn ask_refuses_a_kind_that_cannot_block() {
    let k = kit(AgentsCfg::default(), true);
    let (_tx, mut rx) = watch::channel(false);
    let mut progress = question("a1");
    progress.kind = MessageKind::Progress;
    let result = k.mail.ask(progress, default_reply(), &mut rx).await;
    assert_eq!(result, Err(PostError::Invalid("blocking")));
}

#[tokio::test]
async fn a_timeout_applies_the_default_and_a_late_answer_is_refused() {
    let k = kit(AgentsCfg { message_timeout_s: 1, ..AgentsCfg::default() }, true);
    let (_tx, rx) = watch::channel(false);
    let started = Instant::now();
    let task = spawn_ask(&k.mail, question("a1"), rx);
    let reply = joined(task).await;
    assert_eq!(reply, Reply::Defaulted { decision: Decision::Deny, text: "no answer".into() });
    assert!(started.elapsed() >= Duration::from_millis(900), "{:?}", started.elapsed());
    let id = k.mail.recent(&session(), 1)[0].id;
    let row = k.mail.get(id).unwrap();
    assert_eq!((row.status, row.default_applied, row.decided_by), (MessageStatus::Expired, true, Some(DecidedBy::Default)));
    assert_eq!((row.decision, row.answer.as_deref()), (Some(Decision::Deny), Some("no answer")));
    let late = k.mail.answer(id, Decision::Answer, "too late", DecidedBy::User);
    assert_eq!(late.map(|_| ()), Err(AnswerError::NotOpen(MessageStatus::Expired)));
    let sent = k.events.0.lock().unwrap();
    assert_eq!(sent.iter().filter(|e| matches!(e, Event::AgentMessage { .. })).count(), 2);
    assert_eq!(sent.iter().filter(|e| matches!(e, Event::ReplyDeadline { .. })).count(), 1, "the deadline is said once");
}

#[tokio::test]
async fn sweep_expires_a_row_the_ask_has_not_reached_yet() {
    let k = kit(AgentsCfg { message_timeout_s: 1, ..AgentsCfg::default() }, true);
    let mut new = question("a1");
    new.blocking = true;
    let id = k.mail.post(new).unwrap();
    assert_eq!(k.mail.sweep(), 0, "not due yet");
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(k.mail.sweep(), 1);
    assert_eq!(k.mail.sweep(), 0);
    let row = k.mail.get(id).unwrap();
    assert_eq!((row.status, row.default_applied), (MessageStatus::Expired, true));
    assert_eq!(row.decision, Some(Decision::Answer));
}

#[tokio::test]
async fn the_default_applies_at_once_without_a_wait_or_a_responder() {
    let ended = |k: &Kit| {
        let (_tx, rx) = watch::channel(false);
        spawn_ask(&k.mail, question("a1"), rx)
    };
    let default = Reply::Defaulted { decision: Decision::Deny, text: "no answer".into() };

    let zero = kit(AgentsCfg { message_timeout_s: 0, ..AgentsCfg::default() }, true);
    assert_eq!(joined(ended(&zero)).await, default);

    let headless = kit(AgentsCfg::default(), false);
    assert_eq!(joined(ended(&headless)).await, default);
    let row = headless.mail.recent(&session(), 1)[0].clone();
    assert_eq!((row.status, row.default_applied), (MessageStatus::Expired, true));

    let silent = Arc::new(Probe(AtomicBool::new(false)));
    let probed = kit(AgentsCfg::default(), false);
    probed.mail.add_responders(silent.clone());
    assert_eq!(joined(ended(&probed)).await, default);
}

#[tokio::test]
async fn a_probe_that_answers_true_makes_the_ask_wait() {
    let k = kit(AgentsCfg::default(), false);
    k.mail.add_responders(Arc::new(Probe(AtomicBool::new(true))));
    let (_tx, rx) = watch::channel(false);
    let task = spawn_ask(&k.mail, question("a1"), rx);
    let id = open_ids(&k.mail, 1).await[0];
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!task.is_finished(), "a responder exists, so the ask waits");
    k.mail.answer(id, Decision::Answer, "go on", DecidedBy::User).unwrap();
    assert!(matches!(joined(task).await, Reply::Answered { by: DecidedBy::User, .. }));
}

#[tokio::test]
async fn cancel_ends_the_ask_and_marks_the_row() {
    let k = kit(AgentsCfg::default(), true);
    let (tx, rx) = watch::channel(false);
    let task = spawn_ask(&k.mail, question("a1"), rx);
    let id = open_ids(&k.mail, 1).await[0];
    tx.send(true).unwrap();
    assert_eq!(joined(task).await, Reply::Cancelled);
    assert_eq!(k.mail.get(id).unwrap().status, MessageStatus::Cancelled);

    let (_tx, rx) = watch::channel(true);
    assert_eq!(joined(spawn_ask(&k.mail, question("a1"), rx)).await, Reply::Cancelled);
}

#[tokio::test]
async fn a_dropped_cancel_sender_does_not_end_or_spin_the_ask() {
    let k = kit(AgentsCfg::default(), true);
    let (tx, rx) = watch::channel(false);
    let task = spawn_ask(&k.mail, question("a1"), rx);
    let id = open_ids(&k.mail, 1).await[0];
    drop(tx);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!task.is_finished());
    k.mail.answer(id, Decision::Answer, "ok", DecidedBy::User).unwrap();
    assert!(matches!(joined(task).await, Reply::Answered { .. }));
}

#[tokio::test]
async fn cancel_agent_cancels_its_open_rows_and_wakes_the_waiters() {
    let k = kit(AgentsCfg::default(), true);
    let (_tx, rx) = watch::channel(false);
    let first = spawn_ask(&k.mail, question("a1"), rx.clone());
    let second = spawn_ask(&k.mail, question("a1"), rx.clone());
    let other = spawn_ask(&k.mail, question("a2"), rx);
    open_ids(&k.mail, 3).await;
    let mut to_a1 = question("orchestrator");
    to_a1.to = Addr::Agent("a1".into());
    k.mail.post(to_a1).unwrap();

    assert_eq!(k.mail.cancel_agent(&"a1".into()), 3);
    assert_eq!(joined(first).await, Reply::Cancelled);
    assert_eq!(joined(second).await, Reply::Cancelled);
    assert!(!other.is_finished());
    let remaining = k.mail.open(&session());
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].from, "a2".into());
    k.mail.answer(remaining[0].id, Decision::Answer, "fine", DecidedBy::User).unwrap();
    assert!(matches!(joined(other).await, Reply::Answered { .. }));
    assert_eq!(k.mail.cancel_agent(&"a1".into()), 0);
}

#[tokio::test]
async fn changed_wakes_on_a_post() {
    let k = kit(AgentsCfg::default(), true);
    let mail = k.mail.clone();
    let waiter = tokio::spawn(async move { mail.changed().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    k.mail.post(question("a1")).unwrap();
    tokio::time::timeout(Duration::from_secs(5), waiter).await.expect("changed() did not wake").unwrap();
}

#[tokio::test]
async fn an_agent_reply_op_answers_an_open_message_and_a_bad_id_is_an_error() {
    let env = Env::new();
    let slot: Arc<Mutex<Option<Arc<Mailbox>>>> = Arc::default();
    let into = slot.clone();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        *into.lock().unwrap() = b.get::<Mailbox>();
    });
    let (session, _) = started(&mut front).await;
    let mail = slot.lock().unwrap().clone().expect("the mailbox is installed");

    let mut new = question("worker-1");
    new.session = session;
    new.kind = MessageKind::Deviation;
    new.blocking = true;
    let id = mail.post(new).unwrap();
    until(&mut front, |e| matches!(e, Event::AgentMessage { message } if message.id == id && message.status == MessageStatus::Open)).await;

    front.ops.send(Op::AgentReply { id, decision: Decision::Approve, text: String::new() }).await.unwrap();
    let events = until(&mut front, |e| matches!(e, Event::AgentMessage { message } if message.status == MessageStatus::Answered)).await;
    let Some(Event::AgentMessage { message }) = events.last() else { panic!("{events:?}") };
    assert_eq!((message.decision, message.decided_by), (Some(Decision::Approve), Some(DecidedBy::User)));

    front.ops.send(Op::AgentReply { id: id + 100, decision: Decision::Approve, text: String::new() }).await.unwrap();
    let errors = until(&mut front, |e| matches!(e, Event::Error { .. })).await;
    assert!(matches!(errors.last(), Some(Event::Error { message }) if message.contains("no such message")), "{errors:?}");

    front.ops.send(Op::AgentReply { id, decision: Decision::Deny, text: String::new() }).await.unwrap();
    let errors = until(&mut front, |e| matches!(e, Event::Error { .. })).await;
    assert!(matches!(errors.last(), Some(Event::Error { message }) if message.contains("already answered")), "{errors:?}");
    finish(front, handle).await;
}
