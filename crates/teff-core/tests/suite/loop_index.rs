//! The index marker built-in: changed paths are marked dirty and reconciled at `TurnEnd`.

use crate::loop_common;

use std::sync::Arc;
use std::time::Duration;

use loop_common::*;
use serde_json::json;
use teff_core::index::CodeIndex;
use teff_core::protocol::Event;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};

async fn wait_indexed(index: &CodeIndex, path: &str) {
    for _ in 0..200 {
        if index.is_indexed(path).unwrap_or(false) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{path} was never indexed");
}

fn names(index: &CodeIndex, path: &str) -> Vec<String> {
    index.file_symbols(path).unwrap().into_iter().map(|s| s.name).collect()
}

#[tokio::test]
async fn loop_index_marker_reconciles_touched_paths_at_turn_end() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join("src")).unwrap();
    std::fs::write(env.root.join("src/lib.rs"), "pub fn alpha() {}\n").unwrap();
    let (mut edit, _) = ProbeTool::new("edit_probe", true);
    edit.touched = vec!["src/lib.rs".into()];
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("e1", "edit_probe", json!({}))]),
        text_reply("edited"),
    ]);
    let tools = Tools(vec![Arc::new(edit)]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.tools(Arc::new(tools));
    });
    started(&mut front).await;

    let index = CodeIndex::open(env.code_db(), env.root.clone()).unwrap();
    wait_indexed(&index, "src/lib.rs").await;
    assert_eq!(names(&index, "src/lib.rs"), ["alpha"]);

    std::fs::write(env.root.join("src/lib.rs"), "pub fn alpha() {}\npub fn beta() {}\n").unwrap();
    run_turn(&mut front, "edit it").await;
    finish(front, handle).await;
    assert_eq!(names(&index, "src/lib.rs"), ["alpha", "beta"], "the touched file was re-indexed");
}

#[tokio::test]
async fn loop_failing_reconcile_does_not_fail_the_turn() {
    let env = Env::new();
    std::fs::write(env.root.join("lib.rs"), "pub fn alpha() {}\n").unwrap();
    let script = ScriptedProvider::new(vec![text_reply("still fine")]);
    let (mut front, handle) = engine_with(&env.root, script, Approvals::Interactive, |_| {});
    started(&mut front).await;
    let db = Arc::new(env.db());
    let code = env.code_db();
    let index = CodeIndex::open(code.clone(), env.root.clone()).unwrap();
    wait_indexed(&index, "lib.rs").await;
    code.write(|tx| {
        tx.execute("DROP TABLE edges", ())?;
        tx.execute("DROP TABLE symbols", ())?;
        tx.execute("DROP TABLE index_files", ())?;
        Ok(())
    })
    .unwrap();

    let events = run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert!(events.iter().any(|e| matches!(e, Event::Text { text, .. } if text == "still fine")));
    assert!(!events.iter().any(|e| matches!(e, Event::Error { .. })));
    let errors = db.read(|c| teff_store::rows::errors(c, 10)).unwrap();
    assert!(
        errors.iter().any(|e| e.code.as_deref() == Some("index") && e.message.contains("reconcile")),
        "{errors:?}"
    );
}
