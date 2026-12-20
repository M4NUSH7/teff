use crate::commands_common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use commands_common::*;
use teff_core::memory::{Filter, MemoryStore};
use teff_core::protocol::Event;
use teff_core::session::Approvals;
use teff_core::sot::INIT_MENU;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};

const SUMMARY: &str = r#"[{"content":"A small Rust library","kind":"fact"}]"#;
const VOCABULARY: &str = r#"[{"name":"CORE","description":"Library code","paths":["src/**"]}]"#;

fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut pending = vec![root.to_path_buf()];
    let mut found = BTreeMap::new();
    for _ in 0..1000 {
        let Some(dir) = pending.pop() else { break };
        for entry in std::fs::read_dir(dir).unwrap().take(1000) {
            let entry = entry.unwrap();
            let path = entry.path();
            let content = if entry.file_type().unwrap().is_dir() {
                pending.push(path.clone());
                None
            } else { Some(std::fs::read(&path).unwrap()) };
            found.insert(path.strip_prefix(root).unwrap().to_path_buf(), content);
        }
    }
    assert!(pending.is_empty(), "fixture exceeds visit budget");
    found
}

/// The project's files without what the store adds: `.teff/state/` and its ignore line.
fn project_files(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = tree(root);
    found.retain(|path, _| {
        !path.starts_with(".teff/state") && path != Path::new(".teff/.gitignore") && path != Path::new(".teff")
    });
    found
}

#[tokio::test]
async fn init_has_the_setup_hint_first_and_changes_no_project_files() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join("src")).unwrap();
    std::fs::write(env.root.join("src/lib.rs"), "pub fn library() {}\n").unwrap();
    let before = project_files(&env.root);
    let script = ScriptedProvider::new(vec![text_reply(SUMMARY), text_reply(VOCABULARY)]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
    let (session, startup) = start(&mut front).await;
    let listed = startup.iter().find_map(|e| match e {
        Event::CommandList { commands } => commands.iter().find(|c| c.name == "init"),
        _ => None,
    }).expect("init remains registered");
    assert_eq!(listed.summary, "Teach the model this codebase: index, summary, vocabulary");
    assert!(listed.summary.chars().count() <= 60);
    let events = command(&mut front, "init", "").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let lines = said_lines(&events);
    assert_eq!(lines[0], "this project has no .teff/ yet; run teff init-teff to create it");
    assert!(lines[1].starts_with("indexed 1 files, "));
    assert!(lines.contains(&"wrote 1 memories (replaced 0 earlier)".into()));
    assert!(menu_event(&events, INIT_MENU).is_some(), "{events:?}");
    assert_eq!(project_files(&env.root), before);
    assert_eq!(script.requests().len(), 2);
    assert!(script.requests().iter().all(|r| r.session.as_deref() == Some(session.0.as_str())));
    finish(front, handle).await;
    let db = env.db();
    db.flush().unwrap();
    let usage: i64 = db.read(|c| Ok(c.query_row("SELECT count(*) FROM usage_log", [], |r| r.get(0))?)).unwrap();
    assert_eq!(usage, 2);
}

#[tokio::test]
async fn existing_keywords_are_kept_without_another_model_call_or_menu() {
    let env = Env::new();
    std::fs::create_dir_all(env.root.join(".teff")).unwrap();
    std::fs::write(env.root.join(".teff/sot.toml"), "[[keyword]]\nname = \"CORE\"\ndescription = \"Library\"\n[[keyword]]\nname = \"OLD\"\ndescription = \"Earlier code\"\nstate = \"inactive\"\n").unwrap();
    let before = project_files(&env.root);
    let script = ScriptedProvider::new(vec![text_reply(SUMMARY)]);
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
    start(&mut front).await;
    let events = command(&mut front, "init", "").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let lines = said_lines(&events);
    assert!(lines[0].starts_with("indexed "), "{lines:?}");
    assert!(lines.contains(&"vocabulary: 2 keywords kept".into()));
    assert!(!events.iter().any(|e| matches!(e, Event::Menu { .. })));
    assert_eq!(script.requests().len(), 1);
    assert_eq!(project_files(&env.root), before);
    assert_eq!(MemoryStore::new(std::sync::Arc::new(env.db())).list(&Filter::default()).unwrap().len(), 1);
    finish(front, handle).await;
}

#[test]
fn old_scaffolding_assertions_are_removed_and_the_registry_still_lists_init() {
    let old = include_str!("commands_session.rs");
    for assertion in ["wrote TEFF.md", "wrote .teff/workflow.json", "init_writes_both_files", "init_does_not_approve"] {
        assert!(!old.contains(assertion), "old assertion remains: {assertion}");
    }
    assert!(include_str!("commands_registry.rs").contains("\"init\""));
}
