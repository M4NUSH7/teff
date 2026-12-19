mod common;

use std::collections::HashMap;
use std::path::Path;
use std::process::{Command, Output};

use common::{MockServer, stderr, stdout};
use serde_json::json;
use teff_core::memory::{Filter, MemoryStore};
use teff_store::{Db, TeffHome};

fn init(root: &Path, home: &Path) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    cmd.arg("init")
        .env("TEFF_HOME", home)
        .env("HOME", home.join("user"))
        .env("USERPROFILE", home.join("user"))
        .env("INIT_TEST_KEY", "test-only")
        .current_dir(root)
        .output().expect("execute teff init")
}

/// `teff init` writes no project file: `.teff`, when there, holds only the store and its ignore line.
fn no_project_files(root: &std::path::Path) -> bool {
    std::fs::read_dir(root.join(".teff")).map_or(true, |dir| dir.flatten().all(|e| e.file_name() == "state" || e.file_name() == ".gitignore"))
}

#[test]
fn cli_init_indexes_stores_the_mock_summary_and_prints_the_vocabulary_hint() {
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("lib.rs"), "pub fn library() {}\n").unwrap();
    let text = r#"[{"content":"A Rust library","kind":"fact"}]"#;
    let delta = json!({"choices":[{"index":0,"delta":{"content":text},"finish_reason":null}]});
    let done = json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}});
    let body = format!("data: {delta}\n\ndata: {done}\n\ndata: [DONE]\n\n");
    let server = MockServer::new(HashMap::from([("/v1/chat/completions".into(), (200, body.into_bytes()))]));
    std::fs::write(home.path().join("config.toml"), format!(
        "[providers.init_mock]\nbase_url = \"{}/v1\"\nformat = \"chat_completions\"\nkey_env = \"INIT_TEST_KEY\"\n", server.base_url,
    )).unwrap();
    std::fs::write(home.path().join("workflow.json"), r#"{"version":1,"roles":{"orchestrator":["init_mock/summary"]}}"#).unwrap();
    let out = init(root.path(), home.path());
    assert!(out.status.success(), "{}", stderr(&out));
    let lines = stdout(&out);
    assert!(lines.contains("indexed 1 files, "), "{lines}");
    assert!(lines.contains("wrote 1 memories (replaced 0 earlier)"), "{lines}");
    assert!(lines.contains("vocabulary: run /sot init in the TUI to propose keywords"), "{lines}");
    assert_eq!(server.requests(), ["/v1/chat/completions"]);
    assert!(no_project_files(root.path()));
    assert!(!root.path().join("TEFF.md").exists());
    let home = TeffHome::at(home.path());
    let paths = teff_core::session::prepare_in(home, root.path()).unwrap().paths;
    let db = std::sync::Arc::new(Db::open(&paths.memory_db()).unwrap());
    assert_eq!(MemoryStore::new(db.clone()).list(&Filter::default()).unwrap().len(), 1);
    let usage: i64 = db.read(|c| Ok(c.query_row("SELECT count(*) FROM usage_log", [], |r| r.get(0))?)).unwrap();
    assert_eq!(usage, 0);
}

#[test]
fn cli_init_without_a_model_succeeds_after_indexing_and_prints_the_role_hint() {
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("lib.rs"), "pub fn library() {}\n").unwrap();
    let out = init(root.path(), home.path());
    assert!(out.status.success(), "{}", stderr(&out));
    let lines = stdout(&out);
    assert!(lines.contains("indexed 1 files, "), "{lines}");
    assert!(lines.contains("orchestrator") && lines.contains("model"), "{lines}");
    assert!(lines.contains("vocabulary: run /sot init in the TUI to propose keywords"));
    assert!(!lines.contains("wrote "));
    assert!(no_project_files(root.path()));
}
