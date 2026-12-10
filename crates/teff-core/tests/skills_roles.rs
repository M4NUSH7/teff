//! Role definitions: the five built-ins, file overrides with the project winning, the ignored
//! `model` key, malformed files, and preloads that name enabled skills only.

#[path = "skills_support.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;

use support::*;
use teff_core::protocol::Role;
use teff_core::skills::{RoleDefs, Skills};
use teff_core::subagents::RolePrompts;
use teff_store::TeffHome;

const ALL: [Role; 5] = [Role::Orchestrator, Role::Implementor, Role::Worker, Role::Reviewer, Role::Utility];

fn home(tmp: &tempfile::TempDir) -> TeffHome {
    TeffHome::at(tmp.path().join("teff-home"))
}

#[test]
fn all_five_roles_have_a_built_in_definition() {
    let tmp = tempfile::tempdir().unwrap();
    let (roles, warnings) = RoleDefs::load(&home(&tmp), &tmp.path().join("proj"));
    assert!(warnings.is_empty(), "{warnings:?}");
    for role in ALL {
        let def = roles.get(role);
        assert_eq!(def.role, role);
        assert_eq!(def.source, Path::new("built-in"));
        assert!(!def.prompt.is_empty() && !def.description.is_empty() && def.preload.is_empty(), "{role:?}");
    }
    for role in [Role::Worker, Role::Implementor] {
        assert!(roles.get(role).prompt.contains("at most 100 words"), "{role:?}");
    }
    let reviewer = &roles.get(Role::Reviewer).prompt;
    assert!(reviewer.contains("approved yes or no") && reviewer.contains("file:line") && reviewer.contains("severity"));
    assert!(roles.get(Role::Orchestrator).prompt.contains("spawn"));
}

#[test]
fn a_global_file_overrides_the_built_in_and_the_project_file_overrides_that() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    std::fs::create_dir_all(home.agents()).unwrap();
    std::fs::copy(fixtures().join("roles/global/reviewer.md"), home.agents().join("reviewer.md")).unwrap();
    let (roles, warnings) = RoleDefs::load(&home, &root);
    assert!(warnings.is_empty(), "{warnings:?}");
    let reviewer = roles.get(Role::Reviewer);
    assert_eq!(reviewer.prompt, "Global reviewer prompt. Return approved yes or no.");
    assert_eq!(reviewer.description, "Global reviewer with a preload.");
    assert_eq!(reviewer.preload, ["docker-compose", "terraform-plan", "missing-skill"]);
    assert_eq!(reviewer.source, home.agents().join("reviewer.md"));

    copy_dir(&fixtures().join("roles/project"), &root.join(".teff").join("agents"));
    let (roles, _) = RoleDefs::load(&home, &root);
    let reviewer = roles.get(Role::Reviewer);
    assert_eq!((reviewer.prompt.as_str(), reviewer.description.as_str()), ("Project reviewer prompt.", "Project reviewer."));
    assert_eq!(reviewer.preload, ["git-rebase", "git-rebase-gone"]);
    assert_eq!(reviewer.source, root.join(".teff").join("agents").join("reviewer.md"));
}

#[test]
fn a_model_key_is_ignored_with_a_warning_and_a_bad_file_leaves_the_layer_below() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    copy_dir(&fixtures().join("roles/project"), &root.join(".teff").join("agents"));
    let (roles, warnings) = RoleDefs::load(&home, &root);
    assert_eq!(roles.get(Role::Utility).prompt, "Utility prompt from the project.");
    assert!(warnings.iter().any(|w| w.contains("utility.md") && w.contains("`model` is ignored")), "{warnings:?}");
    // No frontmatter, and a `role` key for another role: both skipped, the built-ins stay.
    assert_eq!(roles.get(Role::Worker).source, Path::new("built-in"));
    assert_eq!(roles.get(Role::Implementor).source, Path::new("built-in"));
    assert!(warnings.iter().any(|w| w.contains("worker.md") && w.contains("skipped")), "{warnings:?}");
    assert!(warnings.iter().any(|w| w.contains("implementor.md") && w.contains("skipped")), "{warnings:?}");
    assert_eq!(warnings.len(), 3, "{warnings:?}");
}

#[test]
fn preload_bodies_name_enabled_skills_only() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    install_valid(&home);
    std::fs::create_dir_all(home.agents()).unwrap();
    std::fs::copy(fixtures().join("roles/global/reviewer.md"), home.agents().join("reviewer.md")).unwrap();
    let (roles, _) = RoleDefs::load(&home, &root);
    let (all, _) = Skills::load(&home, &root, &[]);
    let docker = all.get("docker-compose").unwrap().body.clone();
    let tf = all.get("terraform-plan").unwrap().body.clone();
    assert_eq!(
        roles.preload_bodies(Role::Reviewer, &all),
        [("docker-compose".to_string(), docker.clone()), ("terraform-plan".to_string(), tf)],
        "the missing skill is left out"
    );
    let (some, _) = Skills::load(&home, &root, &["terraform-plan".to_string()]);
    assert_eq!(roles.preload_bodies(Role::Reviewer, &some), [("docker-compose".to_string(), docker)]);
    assert!(roles.preload_bodies(Role::Worker, &all).is_empty());
}

#[test]
fn the_role_prompts_the_subagents_read_are_the_definitions() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, root) = (home(&tmp), tmp.path().join("proj"));
    install_valid(&home);
    std::fs::create_dir_all(home.agents()).unwrap();
    std::fs::copy(fixtures().join("roles/global/reviewer.md"), home.agents().join("reviewer.md")).unwrap();
    let (skills, _) = Skills::load(&home, &root, &[]);
    let (bare, _) = RoleDefs::load(&home, &root);
    assert!(RolePrompts::preload(&bare, Role::Reviewer).is_empty(), "no skills attached");
    let roles = Arc::new(bare.with_skills(Arc::new(skills)));
    for role in ALL {
        assert_eq!(RolePrompts::prompt(roles.as_ref(), role), Some(roles.get(role).prompt.clone()));
    }
    let names: Vec<String> = RolePrompts::preload(roles.as_ref(), Role::Reviewer).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, ["docker-compose", "terraform-plan"]);
}
