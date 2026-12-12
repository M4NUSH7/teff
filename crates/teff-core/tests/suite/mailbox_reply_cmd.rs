use crate::loop_common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use loop_common::*;
use teff_core::commands::Registry;
use teff_core::mailbox::{Addr, AnswerError, Mailbox, NewMessage, Reply};
use teff_core::protocol::{DecidedBy, Decision, Event, MessageKind, MessageStatus, Op, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};
use tokio::sync::watch;

fn new_message(session: &SessionId, kind: MessageKind) -> NewMessage {
    NewMessage {
        session: session.clone(),
        from: "worker-1".into(),
        to: Addr::Orchestrator,
        kind,
        task: None,
        subject: "choose a file".into(),
        body: "private body".into(),
        detail: None,
        blocking: kind != MessageKind::Progress,
    }
}

enum Expected {
    List,
    Answer(Decision, &'static str),
    Error(&'static str),
}

struct Case {
    kind: MessageKind,
    count: usize,
    closed: bool,
    args: &'static str,
    expected: Expected,
}

#[tokio::test]
async fn reply_parsing_lists_answers_and_errors_are_table_driven() {
    use Decision::{Adjust, Answer, Approve, Deny};
    use MessageKind::{Deviation, NeedsOverride, Progress, Question};
    let cases = [
        Case {
            kind: Question,
            count: 0,
            closed: false,
            args: "",
            expected: Expected::List,
        },
        Case {
            kind: Question,
            count: 1,
            closed: false,
            args: "",
            expected: Expected::List,
        },
        Case {
            kind: Question,
            count: 1,
            closed: false,
            args: "$id use a.rs",
            expected: Expected::Answer(Answer, "use a.rs"),
        },
        Case {
            kind: Question,
            count: 1,
            closed: false,
            args: "use b.rs",
            expected: Expected::Answer(Answer, "use b.rs"),
        },
        Case {
            kind: Question,
            count: 2,
            closed: false,
            args: "use c.rs",
            expected: Expected::List,
        },
        Case {
            kind: Question,
            count: 0,
            closed: false,
            args: "use d.rs",
            expected: Expected::List,
        },
        Case {
            kind: Question,
            count: 1,
            closed: false,
            args: "$id",
            expected: Expected::Error("a question takes answer; next: answer with one of them"),
        },
        Case {
            kind: Question,
            count: 1,
            closed: false,
            args: "$id approve",
            expected: Expected::Answer(Answer, "approve"),
        },
        Case {
            kind: Deviation,
            count: 1,
            closed: false,
            args: "$id approve",
            expected: Expected::Answer(Approve, ""),
        },
        Case {
            kind: Deviation,
            count: 1,
            closed: false,
            args: "$id approve use a.rs",
            expected: Expected::Answer(Approve, "use a.rs"),
        },
        Case {
            kind: Deviation,
            count: 1,
            closed: false,
            args: "$id deny",
            expected: Expected::Answer(Deny, ""),
        },
        Case {
            kind: Deviation,
            count: 1,
            closed: false,
            args: "$id deny stay here",
            expected: Expected::Answer(Deny, "stay here"),
        },
        Case {
            kind: Deviation,
            count: 1,
            closed: false,
            args: "$id adjust use a.rs",
            expected: Expected::Answer(Adjust, "use a.rs"),
        },
        Case {
            kind: Deviation,
            count: 1,
            closed: false,
            args: "approve",
            expected: Expected::Answer(Approve, ""),
        },
        Case {
            kind: Deviation,
            count: 1,
            closed: false,
            args: "$id adjust",
            expected: Expected::Error("a deviation takes approve or deny or adjust; next: answer with one of them"),
        },
        Case {
            kind: Deviation,
            count: 1,
            closed: false,
            args: "$id use a.rs",
            expected: Expected::Error("a deviation takes approve or deny or adjust; next: answer with one of them"),
        },
        Case {
            kind: NeedsOverride,
            count: 1,
            closed: false,
            args: "$id retry now",
            expected: Expected::Answer(Answer, "retry now"),
        },
        Case {
            kind: NeedsOverride,
            count: 1,
            closed: false,
            args: "$id deny",
            expected: Expected::Answer(Deny, ""),
        },
        Case {
            kind: NeedsOverride,
            count: 1,
            closed: false,
            args: "$id",
            expected: Expected::Error("an override request takes answer or deny; next: answer with one of them"),
        },
        Case {
            kind: Question,
            count: 1,
            closed: true,
            args: "$id later",
            expected: Expected::Error("the message is already answered"),
        },
        Case {
            kind: Deviation,
            count: 1,
            closed: true,
            args: "$id deny",
            expected: Expected::Error("the message is already answered"),
        },
        Case {
            kind: Question,
            count: 0,
            closed: false,
            args: "9223372036854775807 hello",
            expected: Expected::Error("no such message"),
        },
        Case {
            kind: Progress,
            count: 1,
            closed: false,
            args: "$id hello",
            expected: Expected::Error("this kind of message takes no answer"),
        },
        Case {
            kind: Deviation,
            count: 1,
            closed: false,
            args: "  $id\tadjust   use a.rs  ",
            expected: Expected::Answer(Adjust, "use a.rs"),
        },
    ];
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "").unwrap();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::write(env.root.join(".teff/workflow.json"), r#"{"agents":{"max_messages_per_agent":30}}"#).unwrap();
    let slot: Arc<Mutex<Option<Arc<Mailbox>>>> = Arc::default();
    let into = slot.clone();
    let (mut front, handle) = engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        move |b| {
            *into.lock().unwrap() = b.get::<Mailbox>();
            let registry = b.get::<Registry>().unwrap();
            let command = registry
                .find("reply")
                .expect("mailbox::install registers /reply");
            assert_eq!(command.spec().usage, "[id] [approve|deny|adjust] <text>");
            assert!(command.spec().orchestrator_only);
            assert!(
                command.spec().args.is_empty(),
                "no approve completion for a question"
            );
        },
    );
    let (session, _) = started(&mut front).await;
    let mail = slot.lock().unwrap().clone().unwrap();
    for case in cases {
        mail.cancel_agent(&"worker-1".into());
        let mut ids = Vec::new();
        for _ in 0..case.count {
            ids.push(mail.post(new_message(&session, case.kind)).unwrap());
        }
        let id = ids.first().copied().unwrap_or(0);
        if case.closed {
            let decision = if case.kind == Deviation {
                Approve
            } else {
                Answer
            };
            mail.answer(id, decision, "earlier", DecidedBy::Orchestrator)
                .unwrap();
        }
        let open = mail.open(&session);
        let args = case.args.replace("$id", &id.to_string());
        front
            .ops
            .send(Op::SlashCommand {
                name: "reply".into(),
                args: args.clone(),
            })
            .await
            .unwrap();
        match case.expected {
            Expected::List => {
                let events = until(&mut front, |e| {
                    matches!(e, Event::Text { done: true, .. } | Event::Error { .. })
                })
                .await;
                let expected = if open.is_empty() {
                    "no open messages".to_owned()
                } else {
                    open.iter()
                        .map(|m| format!("#{} worker-1 {}: choose a file", m.id, m.kind.as_str()))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                assert!(
                    matches!(events.last(), Some(Event::Text { text, .. }) if text == &expected),
                    "{args:?}: {events:?}"
                );
                assert_eq!(mail.open(&session).len(), case.count);
            }
            Expected::Answer(decision, text) => {
                let events = until(&mut front, |e| matches!(e, Event::AgentMessage { message } if message.id == id && message.status == MessageStatus::Answered)).await;
                assert!(
                    !events.iter().any(|e| matches!(e, Event::Error { .. })),
                    "{args:?}: {events:?}"
                );
                let row = mail.get(id).unwrap();
                assert_eq!(
                    (row.status, row.decision, row.decided_by),
                    (
                        MessageStatus::Answered,
                        Some(decision),
                        Some(DecidedBy::User)
                    ),
                    "{args:?}"
                );
                assert_eq!(row.answer.as_deref().unwrap_or_default(), text, "{args:?}");
                assert!(!row.default_applied);
            }
            Expected::Error(prefix) => {
                let events = until(&mut front, |e| matches!(e, Event::Error { .. })).await;
                let Some(Event::Error { message }) = events.last() else {
                    panic!("{args:?}: {events:?}");
                };
                assert!(message.starts_with(prefix), "{args:?}: {message}");
                assert!(message.contains("allowed decisions:"));
                assert!(!message.contains('\n'));
                if case.kind == Question && id != 0 {
                    assert!(message.ends_with("allowed decisions: answer (with text)"));
                }
                if !case.closed && id != 0 {
                    assert_eq!(mail.get(id).unwrap().status, MessageStatus::Open);
                }
            }
        }
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn a_scripted_engine_reply_wakes_the_ask_and_the_first_answer_wins() {
    let env = Env::new();
    let slot: Arc<Mutex<Option<Arc<Mailbox>>>> = Arc::default();
    let into = slot.clone();
    let (mut front, handle) = engine_with(
        &env.root,
        ScriptedProvider::new(vec![]),
        Approvals::Interactive,
        move |b| {
            *into.lock().unwrap() = b.get::<Mailbox>();
        },
    );
    let (session, _) = started(&mut front).await;
    let mail = slot.lock().unwrap().clone().unwrap();
    let (_cancel, mut cancel_rx) = watch::channel(false);
    let asking = mail.clone();
    let task = tokio::spawn(async move {
        asking
            .ask(
                new_message(&session, MessageKind::Deviation),
                (Decision::Deny, "no answer".into()),
                &mut cancel_rx,
            )
            .await
    });
    let events = until(
        &mut front,
        |e| matches!(e, Event::AgentMessage { message } if message.status == MessageStatus::Open),
    )
    .await;
    let Some(Event::AgentMessage { message }) = events.last() else {
        panic!("{events:?}");
    };
    let id = message.id;
    assert_eq!(id, 1);
    front
        .ops
        .send(Op::SlashCommand {
            name: "reply".into(),
            args: "1 approve".into(),
        })
        .await
        .unwrap();
    until(&mut front, |e| matches!(e, Event::AgentMessage { message } if message.status == MessageStatus::Answered)).await;
    let reply = tokio::time::timeout(Duration::from_secs(10), task)
        .await
        .expect("ask did not end")
        .unwrap()
        .unwrap();
    assert_eq!(
        reply,
        Reply::Answered {
            decision: Decision::Approve,
            text: String::new(),
            by: DecidedBy::User
        }
    );
    front
        .ops
        .send(Op::SlashCommand {
            name: "reply".into(),
            args: "1 deny".into(),
        })
        .await
        .unwrap();
    let errors = until(&mut front, |e| matches!(e, Event::Error { .. })).await;
    assert!(
        matches!(errors.last(), Some(Event::Error { message }) if message.starts_with("the message is already answered")),
        "{errors:?}"
    );
    assert_eq!(
        mail.answer(id, Decision::Deny, "", DecidedBy::User),
        Err(AnswerError::NotOpen(MessageStatus::Answered))
    );
    assert_eq!(mail.get(id).unwrap().decision, Some(Decision::Approve));
    finish(front, handle).await;
}
