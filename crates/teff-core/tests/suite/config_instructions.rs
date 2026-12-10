//! The instruction file lookup (plan section 2), against fixture folders.

use crate::config_common;

use std::path::PathBuf;

use config_common::{Env, fixture};
use teff_core::config::{find_instructions, write_defaults};

fn name(loaded: &Option<teff_core::config::Loaded>) -> Option<String> {
    loaded
        .as_ref()
        .map(|l| l.path.file_name().unwrap().to_string_lossy().into_owned())
}

fn no_home() -> PathBuf {
    fixture("instructions/empty")
}

#[test]
fn teff_md_beats_agents_md_in_one_directory() {
    let root = fixture("instructions/both");
    let i = find_instructions(&no_home(), &root, &root).unwrap();
    let p = i.project.unwrap();
    assert_eq!(p.path.file_name().unwrap(), "TEFF.md");
    assert!(p.text.contains("teff instructions"), "{}", p.text);
    assert!(i.global.is_none());
}

#[test]
fn exactly_one_project_file_is_loaded() {
    // Both files exist; the other one's text appears nowhere.
    let root = fixture("instructions/both");
    let i = find_instructions(&no_home(), &root, &root).unwrap();
    assert!(!i.project.unwrap().text.contains("agents instructions"));
}

#[test]
fn the_nearest_directory_wins() {
    let root = fixture("instructions/nested");

    // From the root: the root's AGENTS.md.
    let i = find_instructions(&no_home(), &root, &root).unwrap();
    assert_eq!(name(&i.project).as_deref(), Some("AGENTS.md"));

    // From `sub`: its own TEFF.md beats the root's AGENTS.md.
    let sub = root.join("sub");
    let i = find_instructions(&no_home(), &sub, &root).unwrap();
    let p = i.project.unwrap();
    assert_eq!(p.path, sub.join("TEFF.md"));

    // From `sub/deeper`, which has none: walks up to `sub`.
    let deeper = sub.join("deeper");
    let i = find_instructions(&no_home(), &deeper, &root).unwrap();
    assert_eq!(i.project.unwrap().path, sub.join("TEFF.md"));
}

#[test]
fn the_walk_stops_at_the_project_root() {
    // `nested/AGENTS.md` lies above this root and must not be found.
    let root = fixture("instructions/nested").join("sub").join("deeper");
    let i = find_instructions(&no_home(), &root, &root).unwrap();
    assert!(i.project.is_none());

    let root = fixture("instructions/empty");
    let i = find_instructions(&no_home(), &root, &root).unwrap();
    assert!(i.project.is_none());
}

#[test]
fn a_launch_directory_outside_the_project_reads_the_project_root() {
    let root = fixture("instructions/both");
    let elsewhere = fixture("instructions/nested");
    let i = find_instructions(&no_home(), &elsewhere, &root).unwrap();
    assert_eq!(name(&i.project).as_deref(), Some("TEFF.md"));
}

#[test]
fn the_global_file_loads_separately_from_the_project_file() {
    let home = fixture("instructions/global");
    let root = fixture("instructions/nested");
    let i = find_instructions(&home, &root, &root).unwrap();
    let g = i.global.unwrap();
    assert_eq!(g.path, home.join("TEFF.md"));
    assert_eq!(g.text, "global teff instructions\n");
    assert_eq!(name(&i.project).as_deref(), Some("AGENTS.md"));

    // The global lookup is TEFF.md only; a global AGENTS.md is not read.
    let only_agents = fixture("instructions/nested");
    let i = find_instructions(&only_agents, &root, &root).unwrap();
    assert!(i.global.is_none());
}

#[test]
fn file_names_match_exact_case() {
    let env = Env::new();
    env.write_project("teff.md", "lower case\n");
    env.write_project("Agents.md", "mixed case\n");
    env.write_home("teff.md", "lower case\n");
    let i = find_instructions(env.home.root(), env.root(), env.root()).unwrap();
    assert!(i.project.is_none(), "{:?}", i.project);
    assert!(i.global.is_none(), "{:?}", i.global);

    // On a case-insensitive file system writing `TEFF.md` over `teff.md` would keep the old
    // name, so the lower-case file goes first.
    std::fs::remove_file(env.root().join("teff.md")).unwrap();
    env.write_project("TEFF.md", "exact\n");
    let i = find_instructions(env.home.root(), env.root(), env.root()).unwrap();
    assert_eq!(i.project.unwrap().text, "exact\n");
}

#[test]
fn load_puts_the_instructions_in_settings() {
    let env = Env::new();
    env.write_home("TEFF.md", "global\n");
    env.write_project("AGENTS.md", "project\n");
    let (s, _) = env.load();
    assert_eq!(s.instructions.global.unwrap().text, "global\n");
    assert_eq!(s.instructions.project.unwrap().text, "project\n");
}

#[test]
fn load_from_a_subfolder_finds_the_nearest_file() {
    let env = Env::new();
    env.write_project("AGENTS.md", "root\n");
    env.write_project("pkg/TEFF.md", "pkg\n");
    let sub = env.root().join("pkg").join("src");
    std::fs::create_dir_all(&sub).unwrap();
    let (s, _) =
        teff_core::config::load_with_sources(&env.home, &env.project, &env.library, &sub).unwrap();
    assert_eq!(s.instructions.project.unwrap().text, "pkg\n");
}

#[test]
fn the_default_files_do_not_create_an_instruction_file() {
    let env = Env::new();
    write_defaults(&env.home).unwrap();
    let (s, _) = env.load();
    assert!(s.instructions.global.is_none() && s.instructions.project.is_none());
}
