//! Frozen scene of a resumed session: what teff wrote for the model is never drawn as the user's words.

use teff_store::Db;
use teff_store::rows::{self, Message, Session};

use super::h43::H43;
use super::started;
use crate::tui::block::Block;
use crate::tui::replay;
use teff_core::protocol::PermissionMode;

const NUDGE: &str = r#"call the plan tool now with {"summary": "<what changes and where>", "tasks": []}"#;
const REFUSAL: &str = "missing past_failure: name the failure this change answers";

fn session() -> Session {
    Session {
        id: "s1".into(),
        parent_id: None,
        role: "orchestrator".into(),
        agent_name: None,
        provider: None,
        model: None,
        title: None,
        mode: "manual".into(),
        output_style: "efficient".into(),
        created_at: 1000,
        updated_at: 1000,
        ended_at: None,
        handoff_from: None,
        handoff_doc: None,
    }
}

fn user_message(db: &Db, seq: i64, words: &str, harness: bool) {
    let message = Message {
        id: format!("m{seq}"),
        session_id: "s1".into(),
        turn: 1,
        seq,
        role: "user".into(),
        content: Some(words.to_owned()),
        blocks: None,
        tokens: None,
        created_at: 1000 + seq,
    };
    db.write(move |tx| {
        rows::insert_message(tx, &message)?;
        if harness {
            rows::set_harness_origin(tx, "s1", 1, seq)?;
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn resumed_notes_scene() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("teff.db");
    let db = Db::open(&path).unwrap();
    db.write(|tx| rows::insert_session(tx, &session())).unwrap();
    user_message(&db, 1, "add tokens to the refresh path", false);
    user_message(&db, 2, NUDGE, true);
    user_message(&db, 3, REFUSAL, true);
    drop(db);

    let loaded = replay::load(&path, "s1", dir.path()).unwrap();
    let users: Vec<&str> = loaded
        .iter()
        .filter_map(|b| match b {
            Block::User { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(users, ["add tokens to the refresh path"], "only what the user typed is in the user's lane");

    let mut launched = H43::new(100, 30);
    launched.app.full = true;
    launched.replay = loaded;
    launched.event(&started("shop-api", None, PermissionMode::Manual));
    launched.draw();
    let screen = launched.rows().join("\n");
    assert!(screen.contains("add tokens to the refresh path"), "the prompt is on the screen: {screen}");
}
