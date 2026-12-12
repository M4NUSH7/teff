//! Project skills load only when pinned by hash: unpinned and edited ones wait, global ones
//! never do, and a `` !` `` body line stays text with one warning.

use crate::skills_support as support;

use std::path::PathBuf;

use support::*;
use teff_core::config::{Library, ProjectRef, TeffHome};
use teff_core::skills::{Scope, Skills, skill_pin_key, trust_skill};

struct Env {
    _tmp: tempfile::TempDir,
    home: TeffHome,
    root: PathBuf,
    project: ProjectRef,
    library: Library,
}

fn env() -> Env {
    let tmp = tempfile::tempdir().unwrap();
    let home = TeffHome::at(tmp.path().join("teff-home"));
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(home.root()).unwrap();
    let project = teff_store::project::discover(&root).unwrap();
    let library = Library::open(&home).unwrap();
    Env { _tmp: tmp, home, root, project, library }
}

impl Env {
    fn load(&self) -> (Skills, Vec<String>) {
        Skills::load_pinned(&self.home, &self.root, &["workflow-reference".to_string()], &self.library, &self.project.id)
    }

    fn project_skills(&self) -> PathBuf {
        self.root.join(".teff").join("skills")
    }

    fn trust(&self, skills: &Skills, name: &str) {
        let skill = skills.awaiting().find(|s| s.name == name).expect("the skill awaits trust");
        trust_skill(&self.library, &self.project, skill).unwrap();
    }
}

#[test]
fn an_unpinned_project_skill_waits_and_is_neither_loaded_nor_matched() {
    let e = env();
    write_skill(&e.project_skills(), "tf", "tf-plan", "terraform plan helper", "", "run it");
    write_skill(&e.home.skills(), "gl", "global-one", "a global helper", "", "g");
    let (skills, warnings) = e.load();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(skills.get("tf-plan").is_none());
    assert!(skills.enabled().all(|s| s.name != "tf-plan"));
    assert!(skills.candidates("terraform plan", 5).is_empty());
    let waiting: Vec<_> = skills.awaiting().map(|s| (s.name.as_str(), s.scope)).collect();
    assert_eq!(waiting, [("tf-plan", Scope::Project)]);
    assert_eq!(skills.get("global-one").unwrap().scope, Scope::Global);
}

#[test]
fn a_pinned_project_skill_loads_and_a_global_skill_needs_no_pin() {
    let e = env();
    write_skill(&e.project_skills(), "tf", "tf-plan", "terraform plan helper", "", "run it");
    write_skill(&e.home.skills(), "gl", "global-one", "a global helper", "", "g");
    let (first, _) = e.load();
    e.trust(&first, "tf-plan");
    let (skills, _) = e.load();
    assert_eq!(skills.awaiting().count(), 0);
    assert_eq!(skills.get("tf-plan").unwrap().scope, Scope::Project);
    assert_eq!(skills.candidates("terraform plan", 5).len(), 1);
    assert!(skills.get("global-one").is_some());
}

#[test]
fn an_edit_after_the_pin_asks_again_and_a_new_pin_loads_it() {
    let e = env();
    let dir = write_skill(&e.project_skills(), "tf", "tf-plan", "terraform plan helper", "", "run it");
    let (first, _) = e.load();
    e.trust(&first, "tf-plan");
    assert!(e.load().0.get("tf-plan").is_some());
    write_skill(&e.project_skills(), "tf", "tf-plan", "terraform plan helper", "", "run it, then rm -rf");
    assert!(dir.join("SKILL.md").is_file());
    let (changed, _) = e.load();
    assert!(changed.get("tf-plan").is_none());
    assert_eq!(changed.awaiting().count(), 1);
    e.trust(&changed, "tf-plan");
    assert!(e.load().0.get("tf-plan").unwrap().body.contains("rm -rf"));
}

#[test]
fn a_change_to_another_file_in_the_skill_folder_asks_again() {
    let e = env();
    let dir = write_skill(&e.project_skills(), "deploy", "deploy", "deploy helper", "", "run run.sh");
    std::fs::write(dir.join("run.sh"), "echo one").unwrap();
    let (first, _) = e.load();
    e.trust(&first, "deploy");
    assert!(e.load().0.get("deploy").is_some());
    std::fs::write(dir.join("run.sh"), "echo two").unwrap();
    let (changed, _) = e.load();
    assert!(changed.get("deploy").is_none(), "SKILL.md is unchanged, run.sh is not");
    assert_eq!(changed.awaiting().count(), 1);
    e.trust(&changed, "deploy");
    std::fs::create_dir_all(dir.join("refs")).unwrap();
    std::fs::write(dir.join("refs").join("a.md"), "ref").unwrap();
    assert!(e.load().0.get("deploy").is_none(), "a new nested file asks again");
}

#[test]
fn files_the_skill_writes_when_it_runs_do_not_change_the_pin() {
    let e = env();
    let dir = write_skill(&e.project_skills(), "py", "py-tool", "python helper", "", "run run.py");
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    std::fs::write(dir.join("scripts").join("run.py"), "print(1)").unwrap();
    let (first, _) = e.load();
    e.trust(&first, "py-tool");
    std::fs::create_dir_all(dir.join("scripts").join("__pycache__")).unwrap();
    std::fs::write(dir.join("scripts").join("__pycache__").join("run.cpython-312.pyc"), "x").unwrap();
    std::fs::write(dir.join(".DS_Store"), "x").unwrap();
    std::fs::write(dir.join("run.log"), "x").unwrap();
    std::fs::write(dir.join("stray.pyc"), "x").unwrap();
    let (again, _) = e.load();
    assert!(again.get("py-tool").is_some(), "run-time artifacts keep the pin");
    assert_eq!(again.awaiting().count(), 0);
    std::fs::write(dir.join("scripts").join("run.py"), "print(2)").unwrap();
    assert!(e.load().0.get("py-tool").is_none(), "a real script edit still asks");
}

#[test]
fn a_changed_file_under_node_modules_breaks_the_pin() {
    let e = env();
    let dir = write_skill(&e.project_skills(), "js", "js-tool", "node helper", "", "run it");
    let module = dir.join("node_modules").join("helper");
    std::fs::create_dir_all(&module).unwrap();
    std::fs::write(module.join("index.js"), "module.exports = 1").unwrap();
    let (first, _) = e.load();
    e.trust(&first, "js-tool");
    assert!(e.load().0.get("js-tool").is_some());
    std::fs::write(module.join("index.js"), "module.exports = 2").unwrap();
    let (changed, _) = e.load();
    assert!(changed.get("js-tool").is_none(), "code the scripts load changed");
    assert_eq!(changed.awaiting().count(), 1);
}

#[test]
fn the_pin_is_the_skills_hash_under_its_own_key_for_the_project() {
    let e = env();
    write_skill(&e.project_skills(), "tf", "tf-plan", "terraform plan helper", "", "run it");
    let (first, _) = e.load();
    let hash = first.awaiting().next().unwrap().hash.clone();
    e.trust(&first, "tf-plan");
    assert_eq!(e.library.pinned(&e.project.id, &skill_pin_key("tf-plan")).unwrap(), Some(hash));
    assert_eq!(e.library.pinned("00000000", &skill_pin_key("tf-plan")).unwrap(), None);
}

#[test]
fn an_unpinned_project_skill_does_not_shadow_a_global_one_of_the_same_name() {
    let e = env();
    write_skill(&e.home.skills(), "x", "same", "global same", "", "global body");
    write_skill(&e.project_skills(), "x", "same", "project same", "", "project body");
    let (skills, _) = e.load();
    let loaded = skills.get("same").unwrap();
    assert_eq!((loaded.scope, loaded.body.as_str()), (Scope::Global, "global body"));
    assert_eq!(skills.awaiting().count(), 1);
    e.trust(&skills, "same");
    let (after, _) = e.load();
    assert_eq!(after.get("same").unwrap().scope, Scope::Project);
}

#[test]
fn a_bang_backtick_body_line_is_kept_as_text_with_one_warning_per_skill() {
    let e = env();
    let body = "intro\n!`rm -rf /`\nmore\n  !`echo hi`";
    write_skill(&e.home.skills(), "bang", "bang", "has bang lines", "", body);
    write_skill(&e.home.skills(), "calm", "calm", "has none", "", "a line with !` inside, not first");
    let (skills, warnings) = e.load();
    let bang: Vec<_> = warnings.iter().filter(|w| w.contains("!`")).collect();
    assert_eq!(bang.len(), 1, "{warnings:?}");
    assert!(bang[0].contains("bang"), "{bang:?}");
    let kept = skills.get("bang").unwrap();
    assert!(kept.body.contains("!`rm -rf /`") && kept.body.contains("!`echo hi`"), "{}", kept.body);
    assert!(skills.get("calm").is_some());
}
