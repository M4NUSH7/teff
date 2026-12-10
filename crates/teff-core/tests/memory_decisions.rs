//! The decision log: prompts stored verbatim, commands skipped, the understanding line, and the
//! log wired into a real session.

#[path = "memory_support.rs"]
mod support;

use support::*;
use teff_core::hooks::{Hook, HookEvent};
use teff_core::memory::{DecisionLog, MemoryError};
use teff_core::protocol::{Event, Op, SessionId};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};

fn prompt(session: &str, turn: u32, text: &str) -> HookEvent {
    HookEvent::UserPrompt {
        session: SessionId(session.into()),
        turn,
        prompt: text.into(),
    }
}

fn inputs(db: &teff_store::Db) -> Vec<(u32, String, Option<String>)> {
    db.flush().unwrap();
    db.read(|c| {
        let mut q = c.prepare("SELECT turn, input, understanding FROM decisions ORDER BY turn, created_at")?;
        let rows = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    })
    .unwrap()
}

#[tokio::test]
async fn every_prompt_is_stored_verbatim_and_commands_are_not() {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    let log = DecisionLog::new(db.clone());
    let odd = "  use tabs\r\nin \"Go\" files — naïve ß  \n\n";
    log.run(&prompt("s1", 1, odd)).await;
    log.run(&prompt("s1", 2, "/memory list")).await;
    log.run(&prompt("s1", 3, "/path/to/file.rs is wrong")).await;
    log.run(&prompt("s1", 4, "second real prompt")).await;
    let got = inputs(&db);
    let want = vec![(1u32, odd.to_string()), (4, "second real prompt".to_string())];
    assert_eq!(got.iter().map(|(t, i, _)| (*t, i.clone())).collect::<Vec<_>>(), want);
    assert!(got.iter().all(|(_, _, u)| u.is_none()));
}

#[tokio::test]
async fn current_follows_the_turn_and_ends_with_the_session() {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    let log = DecisionLog::new(db.clone());
    let sid = SessionId("s1".into());
    assert_eq!(log.current(&sid), None);
    log.run(&prompt("s1", 1, "one")).await;
    let first = log.current(&sid).unwrap();
    log.run(&prompt("s1", 2, "two")).await;
    assert_ne!(log.current(&sid).unwrap(), first);
    // A command clears it: nothing is left to attach an understanding to.
    log.run(&prompt("s1", 3, "/help")).await;
    assert_eq!(log.current(&sid), None);
    log.run(&prompt("s1", 4, "four")).await;
    assert!(log.current(&sid).is_some());
    log.run(&HookEvent::SessionEnd { session: sid.clone() }).await;
    assert_eq!(log.current(&sid), None);
}

#[tokio::test]
async fn set_understanding_takes_200_characters_and_rejects_201() {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    let log = DecisionLog::new(db.clone());
    let sid = SessionId("s1".into());
    assert!(matches!(log.set_understanding(&sid, "no decision yet"), Err(MemoryError::NotFound(_))));
    log.run(&prompt("s1", 1, "fix the build")).await;
    log.set_understanding(&sid, "repair the failing build").unwrap();
    assert_eq!(inputs(&db)[0].2.as_deref(), Some("repair the failing build"));
    log.set_understanding(&sid, &"é".repeat(200)).unwrap();
    let err = log.set_understanding(&sid, &"é".repeat(201)).unwrap_err();
    assert!(err.to_string().contains("201"), "{err}");
    assert_eq!(inputs(&db)[0].2.as_deref(), Some("é".repeat(200).as_str()));
}

#[tokio::test]
async fn the_wired_session_logs_each_prompt_and_exposes_the_log() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let script = ScriptedProvider::new(vec![text_reply("first answer"), text_reply("second answer")]);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(None));
    let slot = seen.clone();
    let (mut front, handle) = engine_with(&root, script, Approvals::Interactive, move |b| {
        *slot.lock().unwrap() = b.get::<DecisionLog>();
    });
    for text in ["add a retry to the fetch", "/not-a-prompt-but-text-from-the-user"] {
        front.ops.send(Op::UserPrompt { text: text.into(), images: vec![] }).await.unwrap();
        loop {
            match front.events.recv().await.unwrap() {
                Event::TurnEnded { .. } => break,
                _ => continue,
            }
        }
    }
    assert!(seen.lock().unwrap().is_some(), "the log is in the builder's slots");
    front.ops.send(Op::Shutdown).await.unwrap();
    while !matches!(front.events.recv().await, Some(Event::SessionEnded) | None) {}
    handle.wait().await.unwrap();

    let home = teff_core::testing::test_home(&root);
    let project = teff_store::project::discover(&root).unwrap();
    let db = teff_store::Db::open(&home.join("library").join(project.folder_name()).join("teff.db")).unwrap();
    let got = inputs(&db);
    assert_eq!(got.iter().map(|(t, i, _)| (*t, i.as_str())).collect::<Vec<_>>(), [(1, "add a retry to the fetch")]);
}
