//! The mailbox store: post, caps, answers and restart (phase 15 unit 01, acceptance 2, 3, 4, 9).

use std::sync::{Arc, Mutex};

use serde_json::json;
use teff_core::config::AgentsCfg;
use teff_core::mailbox::{
    AnswerError, Addr, DENY_DEFAULT, MailSink, Mailbox, NewMessage, PostError, QUESTION_DEFAULT,
};
use teff_core::protocol::{AgentId, DecidedBy, Decision, Event, MessageKind, MessageStatus, SessionId};
use teff_store::Db;

#[derive(Default)]
struct Collector(Mutex<Vec<Event>>);

impl MailSink for Collector {
    fn event(&self, ev: Event) {
        self.0.lock().unwrap().push(ev);
    }
}

struct Kit {
    _dir: tempfile::TempDir,
    db: Arc<Db>,
    mail: Mailbox,
    events: Arc<Collector>,
}

fn kit(cfg: AgentsCfg) -> Kit {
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
    let mail = Mailbox::new(db.clone(), cfg);
    let events = Arc::new(Collector::default());
    mail.set_sink(events.clone());
    Kit { _dir: dir, db, mail, events }
}

fn session() -> SessionId {
    "s1".into()
}

fn msg(from: &str, kind: MessageKind, blocking: bool) -> NewMessage {
    NewMessage {
        session: session(),
        from: from.into(),
        to: Addr::Orchestrator,
        kind,
        task: Some("k1".into()),
        subject: "subject".into(),
        body: "body".into(),
        detail: None,
        blocking,
    }
}

const KINDS: [MessageKind; 6] = [
    MessageKind::Question,
    MessageKind::Deviation,
    MessageKind::Progress,
    MessageKind::NeedsOverride,
    MessageKind::Redirect,
    MessageKind::Stop,
];

#[test]
fn post_stores_every_kind_and_sets_a_deadline_only_for_blocking_rows() {
    let k = kit(AgentsCfg::default());
    for kind in KINDS {
        let blocking = matches!(kind, MessageKind::Question | MessageKind::Deviation | MessageKind::NeedsOverride);
        let id = k.mail.post(msg("a1", kind, blocking)).unwrap();
        let row = k.mail.get(id).unwrap();
        assert_eq!((row.kind, row.blocking, row.task.clone()), (kind, blocking, Some("k1".into())));
        assert_eq!(row.due_ms.is_some(), blocking, "{kind:?}");
        if blocking {
            assert_eq!(row.due_ms, Some(row.created_ms + 120_000));
        }
        let record = matches!(kind, MessageKind::Redirect | MessageKind::Stop);
        assert_eq!(row.status, if record { MessageStatus::Answered } else { MessageStatus::Open }, "{kind:?}");
        if record {
            assert_eq!((row.decided_by, row.decision), (Some(DecidedBy::Orchestrator), None));
        }
    }
    let sent = k.events.0.lock().unwrap();
    let (deadlines, events): (Vec<&Event>, Vec<&Event>) = sent.iter().partition(|e| matches!(e, Event::ReplyDeadline { .. }));
    assert_eq!(deadlines.len(), 3, "one deadline per blocking post");
    assert_eq!(events.len(), KINDS.len(), "one message event per post");
    for (event, kind) in events.iter().zip(KINDS) {
        let Event::AgentMessage { message } = event else { panic!("{event:?}") };
        assert_eq!((message.kind, message.to.as_str()), (kind, "orchestrator"));
    }
}

#[test]
fn post_cuts_subject_body_and_detail_and_refuses_bad_input() {
    let k = kit(AgentsCfg::default());
    let mut long = msg("a1", MessageKind::Question, false);
    long.subject = format!("  {}  ", "s".repeat(300));
    long.body = "b".repeat(5_000);
    long.detail = Some(json!({"text": "d".repeat(9_000)}));
    let row = k.mail.get(k.mail.post(long).unwrap()).unwrap();
    assert_eq!(row.subject, "s".repeat(120));
    assert_eq!(row.body.chars().count(), 2_000);
    let detail = row.detail.unwrap();
    assert_eq!(detail.len(), 4_000);
    assert!(detail.ends_with("..."));

    let mut small = msg("a1", MessageKind::Question, false);
    small.detail = Some(json!({"k": 1}));
    assert_eq!(k.mail.get(k.mail.post(small).unwrap()).unwrap().detail.as_deref(), Some(r#"{"k":1}"#));

    let mut empty = msg("a1", MessageKind::Question, false);
    empty.subject = "  \n ".into();
    assert_eq!(k.mail.post(empty), Err(PostError::Invalid("subject")));
    for kind in [MessageKind::Progress, MessageKind::Redirect, MessageKind::Stop] {
        assert_eq!(k.mail.post(msg("a1", kind, true)), Err(PostError::Invalid("blocking")), "{kind:?}");
    }
    assert_eq!(k.events.0.lock().unwrap().len(), 2, "a refused post sends nothing");
}

#[test]
fn the_cap_counts_every_kind_per_agent_and_stores_nothing_when_refused() {
    let k = kit(AgentsCfg::default());
    for i in 0..12 {
        let kind = if i % 2 == 0 { MessageKind::Progress } else { MessageKind::Question };
        k.mail.post(msg("a1", kind, false)).unwrap();
    }
    assert_eq!(k.mail.post(msg("a1", MessageKind::Question, false)), Err(PostError::Full { limit: 12 }));
    assert_eq!(k.mail.post(msg("a1", MessageKind::Progress, false)), Err(PostError::Full { limit: 12 }));
    let stored = |agent: &str| k.mail.recent(&session(), 100).iter().filter(|m| m.from == AgentId(agent.into())).count();
    assert_eq!(stored("a1"), 12);
    assert_eq!(k.events.0.lock().unwrap().len(), 12);
    k.mail.post(msg("a2", MessageKind::Question, false)).unwrap();
    assert_eq!(stored("a2"), 1);
    // answered rows still count
    let first = k.mail.recent(&session(), 100).into_iter().rev().find(|m| m.kind == MessageKind::Question).unwrap();
    k.mail.answer(first.id, Decision::Answer, "yes", DecidedBy::User).unwrap();
    assert_eq!(k.mail.post(msg("a1", MessageKind::Question, false)), Err(PostError::Full { limit: 12 }));
}

fn fresh(k: &Kit, kind: MessageKind) -> i64 {
    fresh_from(k, "a1", kind)
}

fn fresh_from(k: &Kit, agent: &str, kind: MessageKind) -> i64 {
    let blocking = matches!(kind, MessageKind::Question | MessageKind::Deviation | MessageKind::NeedsOverride);
    k.mail.post(msg(agent, kind, blocking)).unwrap()
}

#[test]
fn answers_are_checked_per_kind() {
    use Decision::{Adjust, Answer, Approve, Deny};
    let k = kit(AgentsCfg::default());
    let table: [(MessageKind, Decision, &str, bool); 15] = [
        (MessageKind::Question, Answer, "yes", true),
        (MessageKind::Question, Answer, "  ", false),
        (MessageKind::Question, Approve, "yes", false),
        (MessageKind::Question, Deny, "", false),
        (MessageKind::Question, Adjust, "x", false),
        (MessageKind::Deviation, Approve, "", true),
        (MessageKind::Deviation, Deny, "no", true),
        (MessageKind::Deviation, Adjust, "use b.rs", true),
        (MessageKind::Deviation, Adjust, "", false),
        (MessageKind::Deviation, Answer, "yes", false),
        (MessageKind::NeedsOverride, Answer, "ask the user", true),
        (MessageKind::NeedsOverride, Answer, "", false),
        (MessageKind::NeedsOverride, Deny, "", true),
        (MessageKind::NeedsOverride, Approve, "", false),
        (MessageKind::NeedsOverride, Adjust, "x", false),
    ];
    for (i, (kind, decision, text, ok)) in table.into_iter().enumerate() {
        let id = fresh_from(&k, &format!("a{i}"), kind);
        let result = k.mail.answer(id, decision, text, DecidedBy::Orchestrator);
        if ok {
            let row = result.unwrap_or_else(|e| panic!("{kind:?} {decision:?}: {e}"));
            assert_eq!((row.status, row.decision, row.decided_by), (MessageStatus::Answered, Some(decision), Some(DecidedBy::Orchestrator)));
            assert_eq!(row.answer.is_some(), !text.trim().is_empty());
            assert!(row.answered_ms.is_some() && !row.default_applied);
        } else {
            assert!(matches!(result, Err(AnswerError::BadDecision(list)) if !list.is_empty()), "{kind:?} {decision:?}: {result:?}");
            assert_eq!(k.mail.get(id).unwrap().status, MessageStatus::Open, "a refused answer changes nothing");
        }
    }
    for kind in [MessageKind::Progress, MessageKind::Redirect, MessageKind::Stop] {
        let id = fresh_from(&k, "a-unanswerable", kind);
        assert_eq!(k.mail.answer(id, Answer, "x", DecidedBy::User).map(|_| ()), Err(AnswerError::NotAnswerable), "{kind:?}");
    }
    assert_eq!(k.mail.answer(9_999, Answer, "x", DecidedBy::User).map(|_| ()), Err(AnswerError::NoSuchMessage));
}

#[test]
fn the_first_answer_wins() {
    let k = kit(AgentsCfg::default());
    let id = fresh(&k, MessageKind::Deviation);
    k.mail.answer(id, Decision::Approve, "", DecidedBy::Judge).unwrap();
    let second = k.mail.answer(id, Decision::Deny, "", DecidedBy::User);
    assert_eq!(second.map(|_| ()), Err(AnswerError::NotOpen(MessageStatus::Answered)));
    let row = k.mail.get(id).unwrap();
    assert_eq!((row.decision, row.decided_by), (Some(Decision::Approve), Some(DecidedBy::Judge)));
}

#[test]
fn two_threads_answering_at_once_leave_one_winner() {
    let k = kit(AgentsCfg::default());
    for _ in 0..5 {
        let id = fresh(&k, MessageKind::Deviation);
        let barrier = std::sync::Barrier::new(8);
        let results: Vec<Result<DecidedBy, AnswerError>> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8)
                .map(|i| {
                    let (mail, barrier) = (&k.mail, &barrier);
                    s.spawn(move || {
                        let (decision, by) = if i % 2 == 0 { (Decision::Approve, DecidedBy::User) } else { (Decision::Deny, DecidedBy::Orchestrator) };
                        barrier.wait();
                        mail.answer(id, decision, "", by).map(|m| m.decided_by.unwrap())
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        let winners: Vec<&DecidedBy> = results.iter().filter_map(|r| r.as_ref().ok()).collect();
        assert_eq!(winners.len(), 1, "{results:?}");
        for r in results.iter().filter(|r| r.is_err()) {
            assert!(matches!(r, Err(AnswerError::NotOpen(MessageStatus::Answered))), "{r:?}");
        }
        assert_eq!(k.mail.get(id).unwrap().decided_by, Some(*winners[0]));
    }
}

#[test]
fn rows_left_open_by_an_earlier_process_are_expired_with_their_default() {
    let k = kit(AgentsCfg::default());
    let question = fresh(&k, MessageKind::Question);
    let deviation = fresh(&k, MessageKind::Deviation);
    let override_ask = fresh(&k, MessageKind::NeedsOverride);
    let progress = k.mail.post(msg("a1", MessageKind::Progress, false)).unwrap();
    let answered = fresh(&k, MessageKind::Question);
    k.mail.answer(answered, Decision::Answer, "done", DecidedBy::User).unwrap();

    let reopened = Mailbox::new(k.db.clone(), AgentsCfg::default());
    assert!(reopened.open(&session()).is_empty());
    for id in [question, deviation, override_ask, progress] {
        let row = reopened.get(id).unwrap();
        assert_eq!(row.status, MessageStatus::Expired, "{:?}", row.kind);
        assert_eq!((row.default_applied, row.decided_by), (true, Some(DecidedBy::Default)));
    }
    let q = reopened.get(question).unwrap();
    assert_eq!((q.decision, q.answer.as_deref()), (Some(Decision::Answer), Some(QUESTION_DEFAULT)));
    for id in [deviation, override_ask] {
        let row = reopened.get(id).unwrap();
        assert_eq!((row.decision, row.answer.as_deref()), (Some(Decision::Deny), Some(DENY_DEFAULT)));
    }
    assert_eq!(reopened.get(progress).unwrap().decision, None);
    let a = reopened.get(answered).unwrap();
    assert_eq!((a.status, a.default_applied, a.decided_by), (MessageStatus::Answered, false, Some(DecidedBy::User)));
    assert!(reopened.open(&session()).is_empty());
}

#[test]
fn a_second_session_leaves_the_first_sessions_open_rows_alone() {
    let k = kit(AgentsCfg::default());
    k.db.write(|tx| {
        tx.execute(
            "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s2','orchestrator','manual','efficient',1,1)",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let blocking = fresh(&k, MessageKind::Deviation);
    let mut theirs = msg("a1", MessageKind::Question, true);
    theirs.session = "s2".into();
    let their_id = k.mail.post(theirs).unwrap();
    // a new process handling session s2 leaves the open blocking message of s1 alone
    let second = Mailbox::new(k.db.clone(), AgentsCfg::default());
    assert!(second.open(&"s2".into()).is_empty());
    assert_eq!(second.get(their_id).unwrap().status, MessageStatus::Expired);
    assert_eq!(second.get(blocking).unwrap().status, MessageStatus::Open);
    // handling s1 expires it, once
    assert!(second.open(&session()).is_empty());
    assert_eq!(second.get(blocking).unwrap().status, MessageStatus::Expired);
    // cancelling an agent in s2 leaves the same agent id in s1 open
    let third = Mailbox::new(k.db.clone(), AgentsCfg::default());
    let kept = third.post(msg("a1", MessageKind::Question, true)).unwrap();
    let mut more = msg("a1", MessageKind::Question, true);
    more.session = "s2".into();
    let cancelled = third.post(more).unwrap();
    assert_eq!(third.cancel_agent(&"a1".into()), 1);
    assert_eq!(third.get(cancelled).unwrap().status, MessageStatus::Cancelled);
    assert_eq!(third.get(kept).unwrap().status, MessageStatus::Open);
}

#[test]
fn reads_list_open_unseen_and_recent_rows() {
    let k = kit(AgentsCfg::default());
    let first = fresh(&k, MessageKind::Question);
    let second = fresh(&k, MessageKind::Deviation);
    let third = k.mail.post(msg("a1", MessageKind::Progress, false)).unwrap();
    let ids = |rows: Vec<teff_core::mailbox::Message>| rows.iter().map(|m| m.id).collect::<Vec<_>>();
    assert_eq!(ids(k.mail.open(&session())), [first, second, third]);
    assert_eq!(ids(k.mail.open_blocking_unseen(&session())), [first, second]);
    k.mail.mark_seen(&[first]);
    assert_eq!(ids(k.mail.open_blocking_unseen(&session())), [second]);
    k.mail.answer(second, Decision::Deny, "", DecidedBy::User).unwrap();
    assert!(k.mail.open_blocking_unseen(&session()).is_empty());
    assert_eq!(ids(k.mail.recent(&session(), 2)), [third, second]);
    assert!(k.mail.open(&"other".into()).is_empty());
}
