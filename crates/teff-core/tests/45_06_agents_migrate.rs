//! `teff agents migrate`: each `[agents.name]` table becomes an agent file, is proved by loading it back, and goes only when clean.

use std::fs;
use std::path::{Path, PathBuf};

use tempfile::TempDir;
use teff_core::agents::files::{AgentScope, parse_file};
use teff_core::agents::{self, Base, migrate};
use teff_core::config::{self, Library, ProjectRef, Settings, TeffHome};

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
        let (home_dir, project_dir) = (tmp.path().join("home"), tmp.path().join("project"));
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&project_dir).unwrap();
        let home = TeffHome::at(&home_dir);
        let project = teff_store::project::discover(&project_dir).unwrap();
        let library = Library::open(&home).unwrap();
        Rig { _tmp: tmp, home, project, library }
    }

    fn global_toml(&self, text: &str) -> PathBuf {
        put(&self.home.root().join("workflow.toml"), text)
    }

    fn project_toml(&self, text: &str) -> PathBuf {
        put(&self.project.root.join(".teff").join("workflow.toml"), text)
    }

    fn global_file(&self, name: &str) -> PathBuf {
        self.home.root().join("agents").join(name)
    }

    fn project_file(&self, name: &str) -> PathBuf {
        self.project.root.join(".teff").join("agents").join(name)
    }

    fn run(&self, dry_run: bool) -> migrate::Report {
        migrate::run(self.home.root(), &self.project.root, dry_run)
    }

    fn load(&self) -> Settings {
        config::load_with_session(&self.home, &self.project, &self.library, &self.project.root, &[]).unwrap().0
    }
}

fn put(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn a_table_becomes_a_file_and_is_removed() {
    let rig = Rig::new();
    let toml = rig.global_toml(
        "version = 2\n# keep this comment\n[agents]\nmessage_timeout_s = 30\n\n[agents.scout]\nbase = \"explore\"\ndescription = \"finds things\"\nmax_turns = 3\n\n[review]\nwhen = \"per_wave\"\n",
    );
    let report = rig.run(false);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    let file = rig.global_file("explore.scout.toml");
    assert!(report.lines.contains(&format!("migrated agents.scout -> {}", file.display())), "{:?}", report.lines);
    assert_eq!(report.lines.last().map(String::as_str), Some("1 migrated, 0 kept"), "{:?}", report.lines);

    let parsed = parse_file(&file, &read(&file), AgentScope::Global).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(parsed.base, Base::Explore);
    assert_eq!(parsed.def.description.as_deref(), Some("finds things"));
    assert_eq!(parsed.def.max_turns, Some(3));

    let left = read(&toml);
    assert!(!left.contains("agents.scout") && !left.contains("finds things"), "{left}");
    for kept in ["# keep this comment", "message_timeout_s = 30", "[review]", "when = \"per_wave\""] {
        assert!(left.contains(kept), "{kept} missing: {left}");
    }
}

#[test]
fn a_built_in_name_needs_no_base() {
    let rig = Rig::new();
    rig.global_toml("version = 2\n[agents.worker]\nmax_turns = 9\n");
    let report = rig.run(false);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    let file = rig.global_file("worker.worker.toml");
    let parsed = parse_file(&file, &read(&file), AgentScope::Global).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!((parsed.base, parsed.def.max_turns), (Base::Worker, Some(9)));
}

#[test]
fn prompt_becomes_prompt_file() {
    let rig = Rig::new();
    rig.global_toml("version = 2\n[agents.docs-bot]\nbase = \"worker\"\nprompt = \"prompts/docs.md\"\n");
    let report = rig.run(false);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    let table: toml::Table = read(&rig.global_file("worker.docs-bot.toml")).parse().unwrap();
    assert_eq!(table.get("prompt_file").and_then(toml::Value::as_str), Some("prompts/docs.md"), "{table:?}");
    assert!(!table.contains_key("prompt") && !table.contains_key("base"), "{table:?}");
}

#[test]
fn a_field_difference_keeps_the_table() {
    let rig = Rig::new();
    let text = "version = 2\n[agents.chatty]\nbase = \"worker\"\nslash = true\n";
    let toml = rig.global_toml(text);
    let report = rig.run(false);
    assert_eq!(report.code, 1, "{:?}", report.lines);
    assert!(report.lines.contains(&"agents.chatty.slash differs after migration; table kept".to_string()), "{:?}", report.lines);
    assert_eq!(report.lines.last().map(String::as_str), Some("0 migrated, 1 kept"), "{:?}", report.lines);
    assert!(!rig.global_file("worker.chatty.toml").exists(), "a file that does not match the table must not stay");
    assert_eq!(read(&toml), text);
}

// The name predates the agent-file keys: a table with `may_spawn` or `id_prefix` now moves like any other.
#[test]
fn may_spawn_keeps_the_table() {
    let rig = Rig::new();
    let toml = rig.global_toml("version = 2\n[agents.lead]\nbase = \"worker\"\nmay_spawn = [\"explore\"]\nid_prefix = \"l\"\n");
    let report = rig.run(false);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    let file = rig.global_file("worker.lead.toml");
    let parsed = parse_file(&file, &read(&file), AgentScope::Global).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(parsed.def.may_spawn, Some(vec!["explore".to_string()]));
    assert_eq!(parsed.def.id_prefix, Some('l'));
    assert!(!read(&toml).contains("agents.lead"), "{}", read(&toml));
}

#[test]
fn an_existing_file_with_other_content_is_not_overwritten() {
    let rig = Rig::new();
    let text = "version = 2\n[agents.scout]\nbase = \"explore\"\nmax_turns = 3\n";
    let toml = rig.global_toml(text);
    let file = put(&rig.global_file("explore.scout.toml"), "description = \"mine\"\n");
    let report = rig.run(false);
    assert_eq!(report.code, 1, "{:?}", report.lines);
    let expected = format!("{} exists with other content; table kept", file.display());
    assert!(report.lines.contains(&expected), "{:?}", report.lines);
    assert_eq!(read(&file), "description = \"mine\"\n");
    assert_eq!(read(&toml), text);
}

#[test]
fn dry_run_writes_nothing() {
    let rig = Rig::new();
    let text = "version = 2\n[agents.scout]\nbase = \"explore\"\nmax_turns = 3\n";
    let toml = rig.global_toml(text);
    let report = rig.run(true);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    let file = rig.global_file("explore.scout.toml");
    assert!(report.lines.contains(&format!("would migrate agents.scout -> {}", file.display())), "{:?}", report.lines);
    assert!(!file.exists(), "a dry run creates no file");
    assert_eq!(read(&toml), text);
}

#[test]
fn the_second_run_finds_nothing() {
    let rig = Rig::new();
    rig.global_toml("version = 2\n[agents.scout]\nbase = \"explore\"\nmax_turns = 3\n");
    assert_eq!(rig.run(false).code, 0);
    let file = rig.global_file("explore.scout.toml");
    let written = read(&file);
    let again = rig.run(false);
    assert_eq!(again.code, 0, "{:?}", again.lines);
    assert!(again.lines.iter().any(|l| l == "nothing to migrate"), "{:?}", again.lines);
    assert_eq!(read(&file), written);
}

#[test]
fn global_and_project_tables_go_to_their_own_folders() {
    let rig = Rig::new();
    rig.global_toml("version = 2\n[agents.gscout]\nbase = \"explore\"\n");
    rig.project_toml("version = 2\n[agents.pscout]\nbase = \"worker\"\ndescription = \"project helper\"\n");
    let report = rig.run(false);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    assert_eq!(report.lines.last().map(String::as_str), Some("2 migrated, 0 kept"), "{:?}", report.lines);
    assert!(rig.global_file("explore.gscout.toml").is_file());
    assert!(rig.project_file("worker.pscout.toml").is_file());
    assert!(!rig.global_file("worker.pscout.toml").exists() && !rig.project_file("explore.gscout.toml").exists());
}

#[test]
fn the_migrated_file_resolves_like_the_table() {
    let rig = Rig::new();
    rig.global_toml(
        "version = 2\n[agents.docs-writer]\nbase = \"worker\"\ndescription = \"writes docs\"\neffort = \"low\"\nmax_turns = 5\nbudget_usd = 0.5\nskills = [\"a\"]\nwrite = [\"docs/**\"]\n",
    );
    let report = rig.run(false);
    assert_eq!(report.code, 0, "{:?}", report.lines);
    let after_settings = rig.load();
    assert!(after_settings.warnings.iter().all(|w| !w.contains("docs-writer")), "{:?}", after_settings.warnings);
    let after = agents::resolve("docs-writer", &after_settings).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!((after.base, after.description.as_str(), after.effort.as_str()), (Base::Worker, "writes docs", "low"));
    assert_eq!((after.max_turns, after.budget_usd), (5, Some(0.5)));
    assert_eq!((after.skills, after.access.write), (vec!["a".to_string()], vec!["docs/**".to_string()]));
}
