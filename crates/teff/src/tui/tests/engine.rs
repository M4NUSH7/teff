//! Both front ends against the real agent loop (scripted provider, temporary global
//! directory), through the same channel the binary uses.

use std::time::Duration;

use crossterm::event::Event as CtEvent;
use ratatui::backend::TestBackend;
use serde_json::json;
use teff_core::protocol::OutputStyle;
use teff_core::testing::{ScriptedProvider, engine_pair, text_reply, tool_reply};
use tokio::sync::mpsc;

use super::*;
use crate::headless::run_with;
use crate::tui::{Screen, ShellInfo, drive};

fn project() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    (tmp, root)
}

fn script() -> ScriptedProvider {
    ScriptedProvider::new(vec![
        tool_reply("", &[("a", "echo", json!({"text": "src/lib.rs"}))]),
        text_reply("All **done**."),
    ])
}

#[tokio::test(flavor = "current_thread")]
async fn headless_prints_a_real_turn_and_ends_the_session() {
    let (_tmp, root) = project();
    let (front, handle) = engine_pair(&root, script());
    let mut out = Vec::new();
    let code = tokio::time::timeout(
        Duration::from_secs(30),
        run_with(front, "go".into(), &mut out, OutputStyle::Efficient, false),
    )
    .await
    .expect("the printer finished");
    handle.wait().await.expect("the session ended cleanly");
    let out = String::from_utf8(out).unwrap();
    assert_eq!(code, 0, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines.contains(&"● Echo(src/lib.rs)"), "{out}");
    assert!(lines.contains(&"All done."), "{out}");
    assert!(
        lines.last().unwrap().starts_with("tokens in 200 out 20"),
        "{out}"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn the_tui_drives_a_real_turn_until_the_session_ends() {
    let (_tmp, root) = project();
    let (front, handle) = engine_pair(&root, script());
    let (keys_tx, keys) = mpsc::unbounded_channel::<CtEvent>();
    let mut screen = Screen::new(TestBackend::new(80, 24)).unwrap();
    let info = ShellInfo {
        subagents_max: 3,
        style: OutputStyle::Efficient,
        initial_prompt: Some("go".into()),
        clear_on_start: false,
        resize_settle_ms: 0,
    };
    // Ctrl+C twice once the turn is over ends the session
    let quit = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        for _ in 0..2 {
            let ev = crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Char('c'),
                crossterm::event::KeyModifiers::CONTROL,
            );
            let _ = keys_tx.send(CtEvent::Key(ev));
        }
        keys_tx
    });
    tokio::time::timeout(
        Duration::from_secs(30),
        drive(&mut screen, front, info, keys),
    )
    .await
    .expect("the shell finished")
    .unwrap();
    handle.wait().await.expect("the session ended cleanly");
    drop(quit.await);
    let rows = screen_rows(&screen.backend());
    let prompt = rows.iter().position(|r| r == "› go").expect("the prompt echo");
    assert!(rows[rows.len() - 4].starts_with('╭'), "the input box is on the last rows: {rows:?}");
    assert!(rows[prompt..].iter().any(|r| r.contains("src/lib.rs")), "{rows:?}");
    // the agent's reply carries the orb in its gutter
    assert!(
        rows.iter()
            .any(|r| r.ends_with(" All done.") && r.chars().count() == "All done.".len() + 3),
        "{rows:?}"
    );
}
