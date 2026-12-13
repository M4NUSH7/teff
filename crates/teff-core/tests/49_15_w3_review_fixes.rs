//! A preset's agent entry is validated, and the agent origin is the one the loader applied.

use std::fs;
use std::path::{Path, PathBuf};

use teff_core::agents::{layers, trust};
use teff_core::config::schema::Registry;
use teff_core::config::schema::presets::{self, Preset};
use teff_core::config::{self, Library, TeffHome, TrustState};

fn put(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

#[test]
fn preset_agent_entry_with_a_bad_value_is_reported() {
    let preset = Preset {
        name: "bad".to_string(),
        workflow: toml::from_str("[agents.orchestrator.deviation]\non_unapproved = \"bogus\"\n").unwrap(),
        config: toml::Table::new(),
    };
    let problems = preset.validate(Registry::shared());
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].starts_with("bad: agents.orchestrator: "), "{problems:?}");

    for shipped in presets::all().unwrap() {
        let problems = shipped.validate(Registry::shared());
        assert!(problems.is_empty(), "{}: {problems:?}", shipped.name);
    }
}

#[test]
fn untrusted_project_file_is_not_the_origin() {
    let tmp = tempfile::tempdir().unwrap();
    let home_dir = tmp.path().join("home");
    let project_dir = tmp.path().join("project");
    fs::create_dir_all(&home_dir).unwrap();
    fs::create_dir_all(&project_dir).unwrap();
    let home = TeffHome::at(&home_dir);
    let project = teff_store::project::discover(&project_dir).unwrap();
    let library = Library::open(&home).unwrap();

    let global = put(&home.root().join("agents").join("worker.fast.toml"), "description = \"global\"\n");
    let local = put(&project.root.join(".teff").join("agents").join("worker.fast.toml"), "description = \"project\"\n");
    let only = put(&project.root.join(".teff").join("agents").join("worker.alone.toml"), "description = \"alone\"\n");
    let settings = || config::load_with_session(&home, &project, &library, &project.root, &[]).unwrap().0;

    let untrusted = TrustState::NeedsApproval { summary: vec!["two files".to_string()] };
    let loaded = layers::load_all(home.root(), &project.root, &untrusted);
    assert_eq!(loaded.origins.get("fast"), Some(&global));
    assert_eq!(loaded.origins.get("alone"), Some(&only), "only a locked file defines it");
    assert_eq!(loaded.origins.get("scout"), None, "a shipped file is built in");
    assert_eq!(settings().workflow.agent_origins.get("fast"), Some(&global.display().to_string()));

    trust::approve(&library, &project).unwrap();
    let state = trust::state(&library, &project).unwrap();
    assert_eq!(state, TrustState::Trusted);
    let loaded = layers::load_all(home.root(), &project.root, &state);
    assert_eq!(loaded.origins.get("fast"), Some(&local));
    assert_eq!(settings().workflow.agent_origins.get("fast"), Some(&local.display().to_string()));
}
