//! The scout: an explore agent that is read-only, takes 4 turns and returns at most 15 lines.

use serde_json::json;
use teff_core::agent::MAX_MODEL_CALLS;
use teff_core::agents::{self, Base};
use teff_core::config::{self, Settings};
use teff_core::protocol::Role;
use teff_core::subagents::SubRole;
use teff_core::subagents::returns::{schema_text, validate};
use teff_core::tool::{AgentInfo, ToolProvider};
use teff_core::tools::BuiltinTools;
use teff_store::{Library, TeffHome};

const OTHERS: [&str; 5] = ["orchestrator", "implementor", "worker", "reviewer", "utility"];

/// Settings from an empty project and one global agent file named `file` with `text`.
fn settings(file: &str, text: &str) -> Settings {
    let tmp = tempfile::tempdir().unwrap();
    let home_dir = tmp.path().join("home");
    let project_dir = tmp.path().join("project");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::create_dir_all(&project_dir).unwrap();
    std::fs::create_dir_all(home_dir.join("agents")).unwrap();
    std::fs::write(home_dir.join("agents").join(file), text).unwrap();
    let home = TeffHome::at(&home_dir);
    let project = teff_store::project::discover(&project_dir).unwrap();
    let library = Library::open(&home).unwrap();
    config::load_with_sources(&home, &project, &library, &project.root).unwrap().0
}

/// An explore return whose snippet text has `lines` lines.
fn reply(lines: usize, summary: &str) -> String {
    let text = (1..=lines).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
    json!({"files": ["src/a.rs"], "snippets": [{"location": "src/a.rs:1", "text": text}], "summary": summary}).to_string()
}

#[test]
fn scout_default_turns_is_four() {
    assert_eq!(agents::builtin("explore").unwrap().max_turns, 4);
}

#[test]
fn other_bases_keep_model_call_limit() {
    for name in OTHERS {
        assert_eq!(agents::builtin(name).unwrap().max_turns, MAX_MODEL_CALLS, "{name}");
    }
}

#[test]
fn user_override_wins() {
    let s = settings("explore.explore.toml", "max_turns = 9\n");
    assert_eq!(agents::resolve("explore", &s).unwrap().max_turns, 9);
}

#[test]
fn explore_return_over_15_lines_is_rejected() {
    let err = validate(SubRole::Explore, &reply(16, "found it")).unwrap_err();
    assert!(err.contains("limit is 15"), "{err}");
}

#[test]
fn explore_return_at_15_lines_is_accepted() {
    validate(SubRole::Explore, &reply(14, "found it")).expect("14 snippet lines and 1 summary line are 15 in total");
}

#[test]
fn schema_text_names_the_limit() {
    assert!(schema_text(SubRole::Explore).contains("at most 15 lines in total"));
}

#[test]
fn scout_spec_has_no_write_tool() {
    let scout = agents::builtin("explore").unwrap();
    assert_eq!(scout.base, Base::Explore);
    assert!(!scout.access.tools.is_empty() && scout.access.write.is_empty());
    let provider = BuiltinTools::new("home".into(), "rtk".into(), Vec::new());
    let tools = provider.tools(&AgentInfo { role: Role::Worker, depth: 1, writes: false, mcp: Vec::new(), skills: None });
    let granted: Vec<_> = tools.iter().filter(|t| scout.access.tools.contains(&t.def().name)).collect();
    assert_eq!(granted.len(), scout.access.tools.len());
    for tool in granted {
        assert!(tool.def().read_only, "{} is not read-only", tool.def().name);
    }
}
