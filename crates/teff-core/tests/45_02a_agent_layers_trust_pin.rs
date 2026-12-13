//! Agent files in three layers and the trust pin over a project's agents folder.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use teff_core::agents::{self, Base, layers, trust};
use teff_core::config::{self, Library, ProjectRef, Settings, TeffHome, TrustState};

fn put(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn texts(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

/// A global folder and a project folder in one temporary folder.
struct Rig {
    _tmp: TempDir,
    home: TeffHome,
    project: ProjectRef,
    library: Library,
}

impl Rig {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home_dir = tmp.path().join("home");
        let project_dir = tmp.path().join("project");
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&project_dir).unwrap();
        let home = TeffHome::at(&home_dir);
        let project = teff_store::project::discover(&project_dir).unwrap();
        let library = Library::open(&home).unwrap();
        Rig { _tmp: tmp, home, project, library }
    }

    fn global(&self, file: &str, text: &str) -> PathBuf {
        put(&self.home.root().join("agents").join(file), text)
    }

    fn project_file(&self, file: &str, text: &str) -> PathBuf {
        put(&self.project.root.join(".teff").join("agents").join(file), text)
    }

    fn layers(&self, trust: &TrustState) -> layers::LoadedAgents {
        layers::load_all(self.home.root(), &self.project.root, trust)
    }

    fn load(&self) -> Settings {
        config::load_with_session(&self.home, &self.project, &self.library, &self.project.root, &[]).unwrap().0
    }

    fn state(&self) -> TrustState {
        trust::state(&self.library, &self.project).unwrap()
    }
}

fn needs_approval() -> TrustState {
    TrustState::NeedsApproval { summary: vec!["one file".to_string()] }
}

#[test]
fn layers_apply_bundled_then_global_then_project() {
    let rig = Rig::new();
    rig.global("explore.scout.toml", "description = \"global scout\"\nmax_turns = 9\ntools = [\"read\"]\n");
    rig.project_file("explore.scout.toml", "description = \"project scout\"\ntools = [\"search\"]\nskills = [\"x\"]\n");
    let loaded = rig.layers(&TrustState::Trusted);
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    let scout = loaded.defs.get("scout").expect("a def for scout");
    assert_eq!(scout.base, Some(Base::Explore));
    assert_eq!(scout.description.as_deref(), Some("project scout"), "the project value wins for a scalar");
    assert_eq!(scout.max_turns, Some(9), "a key only the global file sets beats the bundled 4");
    assert_eq!(scout.effort.as_deref(), Some("low"), "a key no user file sets stays the bundled one");
    assert_eq!(scout.tools, Some(texts(&["search"])), "the project list replaces, it never appends");
    assert_eq!(scout.skills, Some(texts(&["x"])));
}

#[test]
fn an_unpinned_project_file_loses_widening_keys() {
    let rig = Rig::new();
    rig.project_file(
        "worker.fast.toml",
        "description = \"keeps\"\ntools = [\"read\"]\nwrite = [\"docs/**\"]\nprompt_file = \"p.md\"\n",
    );
    let loaded = rig.layers(&needs_approval());
    let fast = loaded.defs.get("fast").expect("the narrowing keys still load the file");
    assert_eq!(fast.description.as_deref(), Some("keeps"));
    assert!(fast.tools.is_none() && fast.write.is_none() && fast.prompt.is_none(), "{fast:?}");
    let named: Vec<&String> = loaded.warnings.iter().filter(|w| w.contains("worker.fast.toml")).collect();
    assert_eq!(named.len(), 1, "{:?}", loaded.warnings);
    for word in ["tools", "write", "prompt_file", "teff agents trust"] {
        assert!(named[0].contains(word), "{word} missing: {}", named[0]);
    }
}

#[test]
fn a_pinned_project_file_widens_within_the_ceiling() {
    let rig = Rig::new();
    rig.project_file("worker.writer.toml", "write = [\"docs/**\"]\n");
    rig.project_file("explore.looker.toml", "write = [\"src/**\"]\n");
    let before = rig.load();
    assert_eq!(agents::resolve("writer", &before).unwrap().access.write, texts(&["**"]), "the default stays until approval");

    trust::approve(&rig.library, &rig.project).unwrap();
    assert_eq!(rig.state(), TrustState::Trusted);
    let after = rig.load();
    assert_eq!(agents::resolve("writer", &after).unwrap().access.write, texts(&["docs/**"]));
    let (looker, notes) = agents::resolve_checked("looker", &after).unwrap();
    assert!(looker.access.write.is_empty(), "{:?}", looker.access);
    assert!(notes.iter().any(|n| n.contains("above the explore ceiling")), "{notes:?}");
}

#[test]
fn a_changed_byte_asks_again() {
    let rig = Rig::new();
    let file = rig.project_file("worker.fast.toml", "description = \"one\"\n");
    assert!(matches!(rig.state(), TrustState::NeedsApproval { .. }));
    let hash = trust::approve(&rig.library, &rig.project).unwrap();
    assert_eq!(rig.state(), TrustState::Trusted);
    assert_eq!(trust::hash(&rig.project.root), Some(hash));
    fs::write(&file, "description = \"one\" \n").unwrap();
    assert!(matches!(rig.state(), TrustState::NeedsApproval { summary } if !summary.is_empty()));
}

#[test]
fn no_project_folder_means_not_needed() {
    let rig = Rig::new();
    assert_eq!(trust::hash(&rig.project.root), None);
    assert_eq!(rig.state(), TrustState::NotNeeded);
}

#[test]
fn a_duplicate_name_drops_both_files() {
    let rig = Rig::new();
    rig.project_file("explore.dup.toml", "description = \"a\"\n");
    rig.project_file("worker.dup.toml", "description = \"b\"\n");
    let loaded = rig.layers(&TrustState::Trusted);
    assert!(!loaded.defs.contains_key("dup"), "{:?}", loaded.defs.keys().collect::<Vec<_>>());
    assert_eq!(loaded.warnings.len(), 1, "{:?}", loaded.warnings);
    assert!(loaded.warnings[0].contains("explore.dup.toml") && loaded.warnings[0].contains("worker.dup.toml"), "{:?}", loaded.warnings);
}

#[test]
fn a_table_beside_a_file_is_refused() {
    let rig = Rig::new();
    put(
        &rig.home.root().join("workflow.toml"),
        "version = 2\n[agents.docs-writer]\nbase = \"worker\"\ndescription = \"from the table\"\n",
    );
    rig.global("worker.docs-writer.toml", "description = \"from the file\"\n");
    let loaded = config::load_with_session(&rig.home, &rig.project, &rig.library, &rig.project.root, &[]);
    let message = loaded.expect_err("the table was loaded").to_string();
    assert!(message.contains("docs/agents.md"), "{message}");
    assert!(message.contains("/help"), "{message}");
    assert!(!message.contains("agents migrate"), "{message}");
}

#[test]
fn the_bundled_files_are_the_lowest_layer() {
    let rig = Rig::new();
    let settings = rig.load();
    assert!(settings.warnings.is_empty(), "{:?}", settings.warnings);
    for name in ["scout", "verifier", "scribe"] {
        let (_, notes) = agents::resolve_checked(name, &settings).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert!(notes.is_empty(), "{name}: {notes:?}");
    }
    assert_eq!(agents::resolve("scout", &settings).unwrap().max_turns, 4);

    rig.global("explore.scout.toml", "max_turns = 9\n");
    let settings = rig.load();
    assert_eq!(agents::resolve("scout", &settings).unwrap().max_turns, 9);
}

#[test]
fn skills_is_not_widening() {
    let rig = Rig::new();
    rig.project_file("worker.helper.toml", "skills = [\"a\"]\ntools = [\"read\"]\n");
    let loaded = rig.layers(&needs_approval());
    let helper = loaded.defs.get("helper").expect("the file loads");
    assert_eq!(helper.skills, Some(texts(&["a"])));
    assert_eq!(helper.tools, None);
}

#[test]
fn load_with_session_fills_the_agent_entries() {
    let rig = Rig::new();
    rig.project_file("explore.scout.toml", "description = \"project scout\"\n");
    rig.project_file("worker.fresh.toml", "description = \"only in the project\"\nslash = true\nreturns = \"text\"\n");
    let settings = rig.load();
    assert!(settings.workflow.agent_entries.contains_key("scout") && settings.workflow.agent_entries.contains_key("fresh"));
    assert_eq!(agents::resolve("scout", &settings).unwrap().description, "project scout");
    let fresh = agents::resolve("fresh", &settings).unwrap();
    assert_eq!(fresh.description, "only in the project");
    assert!(fresh.slash, "the file-only keys reach resolve through the settings");
    assert_eq!(fresh.returns, agents::ReturnShape::Text);
}
