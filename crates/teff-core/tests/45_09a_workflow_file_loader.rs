//! Workflow files: lookup order, `extends`, problems with file, line, key and what is accepted, layering and trust.

#[path = "suite/config_common/mod.rs"]
mod config_common;

use std::fs;
use std::path::{Path, PathBuf};

use config_common::Env;
use teff_core::config::schema::presets;
use teff_core::config::workflow_file::{FileOrigin, FileProblem, chain, merged, names, parse};

struct Roots {
    _tmp: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}

impl Roots {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let (home, project) = (tmp.path().join("home"), tmp.path().join("project"));
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&project).unwrap();
        Roots { _tmp: tmp, home, project }
    }

    fn global(&self, name: &str, text: &str) -> PathBuf {
        let path = self.home.join("workflows").join(format!("{name}.toml"));
        put(&path, text)
    }

    fn local(&self, name: &str, text: &str) -> PathBuf {
        let path = self.project.join(".teff").join("workflows").join(format!("{name}.toml"));
        put(&path, text)
    }
}

fn put(path: &Path, text: &str) -> PathBuf {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
    path.to_path_buf()
}

fn problems_of(text: &str) -> Vec<FileProblem> {
    match parse("mine", FileOrigin::Project, Path::new("mine.toml"), text) {
        Ok(file) => panic!("the file parsed but should not: {file:?}"),
        Err(problems) => problems,
    }
}

fn chain_problems(roots: &Roots, name: &str) -> String {
    match chain(name, &roots.home, &roots.project) {
        Ok(files) => panic!("{name} resolved but should not: {files:?}"),
        Err(problems) => problems.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"),
    }
}

#[test]
fn a_file_in_the_project_folder_is_found_before_global_and_shipped() {
    let roots = Roots::new();
    let body = |when: &str| format!("[review]\nwhen = \"{when}\"\n");
    let global = roots.global("standard", &body("per_wave"));
    let local = roots.local("standard", &body("per_plan"));
    let files = chain("standard", &roots.home, &roots.project).unwrap();
    assert_eq!(files.len(), 1);
    assert_eq!((files[0].origin, files[0].path.as_path()), (FileOrigin::Project, local.as_path()));
    assert_eq!(files[0].workflow["review"]["when"].as_str(), Some("per_plan"));
    fs::remove_file(&local).unwrap();
    let files = chain("standard", &roots.home, &roots.project).unwrap();
    assert_eq!((files[0].origin, files[0].path.as_path()), (FileOrigin::Global, global.as_path()));
    assert_eq!(files[0].workflow["review"]["when"].as_str(), Some("per_wave"));
    fs::remove_file(&global).unwrap();
    let files = chain("standard", &roots.home, &roots.project).unwrap();
    assert_eq!(files.last().map(|f| f.origin), Some(FileOrigin::Shipped));
    assert_eq!(files.last().map(|f| f.name.as_str()), Some("standard"));
}

#[test]
fn extends_merges_base_first_and_a_child_replaces_arrays() {
    let roots = Roots::new();
    roots.global("base-one", "[policy]\ndefault_enforce = \"warn\"\n[review]\nwhen = \"per_task\"\ndiff_ignore = [\"a/**\", \"b/**\"]\n");
    roots.local("child-one", "extends = \"base-one\"\n[policy]\ndefault_enforce = \"block\"\n[review]\ndiff_ignore = [\"c/**\"]\n");
    let files = chain("child-one", &roots.home, &roots.project).unwrap();
    let order: Vec<&str> = files.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(order, ["base-one", "child-one"]);
    assert_eq!(files[1].extends.as_deref(), Some("base-one"));
    let preset = merged(&files);
    assert_eq!(preset.name, "child-one");
    assert_eq!(preset.workflow["policy"]["default_enforce"].as_str(), Some("block"));
    assert_eq!(preset.workflow["review"]["when"].as_str(), Some("per_task"));
    let ignore: Vec<&str> = preset.workflow["review"]["diff_ignore"].as_array().unwrap().iter().filter_map(|v| v.as_str()).collect();
    assert_eq!(ignore, ["c/**"]);
}

#[test]
fn an_unknown_key_names_file_line_key_and_neighbours() {
    let problems = problems_of("[review]\nwhen = \"per_task\"\nwehn = \"per_wave\"\n");
    assert_eq!(problems.len(), 1, "{problems:?}");
    let problem = &problems[0];
    assert_eq!(problem.file, Path::new("mine.toml"));
    assert_eq!(problem.line, 3);
    assert!(problem.key.ends_with("review.wehn"), "{}", problem.key);
    assert!(problem.accepted.starts_with("known keys here:"), "{}", problem.accepted);
    assert!(problem.accepted.contains("when"), "{}", problem.accepted);
    let text = problem.to_string();
    assert!(text.starts_with("mine.toml:3: "), "{text}");
    assert!(text.contains("; accepted known keys here:"), "{text}");
}

#[test]
fn a_refused_value_names_what_is_accepted() {
    let problems = problems_of("[review]\nwhen = \"sometimes\"\n");
    assert_eq!(problems.len(), 1, "{problems:?}");
    let problem = &problems[0];
    assert_eq!(problem.line, 2);
    assert!(problem.key.ends_with("review.when"), "{}", problem.key);
    assert_eq!(problem.found, "\"sometimes\"");
    for accepted in ["per_task", "per_wave", "per_plan", "off"] {
        assert!(problem.accepted.contains(accepted), "{}", problem.accepted);
    }
    assert!(problem.to_string().contains("found \"sometimes\"; accepted "), "{problem}");
}

#[test]
fn a_syntax_error_has_a_line() {
    let problems = problems_of("[review]\nwhen = \"per_task\"\n[policy\n");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].key, "(syntax)");
    assert_eq!(problems[0].accepted, "valid TOML");
    assert!((3..=4).contains(&problems[0].line), "{}", problems[0].line);
}

#[test]
fn an_extends_loop_is_named() {
    let roots = Roots::new();
    roots.global("a", "extends = \"b\"\n");
    roots.global("b", "extends = \"a\"\n");
    let text = chain_problems(&roots, "a");
    assert!(text.contains("extends loop: a -> b -> a"), "{text}");
}

#[test]
fn a_missing_base_lists_the_known_names() {
    let roots = Roots::new();
    roots.local("lonely", "extends = \"nope\"\n");
    let text = chain_problems(&roots, "lonely");
    assert!(text.contains("no workflow `nope`; known: "), "{text}");
    for known in ["standard", "strict", "lonely"] {
        assert!(text.contains(known), "{text}");
    }
    let text = chain_problems(&roots, "also-nope");
    assert!(text.contains("no workflow `also-nope`; known: "), "{text}");
}

#[test]
fn a_preset_key_in_a_file_is_refused() {
    let problems = problems_of("preset = \"standard\"\n[review]\nwhen = \"per_task\"\n");
    assert!(problems.iter().any(|p| p.to_string().contains("a workflow file names its base with extends")), "{problems:?}");
    assert!(problems.iter().any(|p| p.line == 1), "{problems:?}");
}

#[test]
fn hooks_tables_become_config_hooks() {
    let text = "[review]\nwhen = \"per_task\"\n[[hooks]]\nevent = \"turn_end\"\nrun = \"echo done\"\n";
    let file = parse("mine", FileOrigin::Global, Path::new("mine.toml"), text).unwrap_or_else(|p| panic!("{p:?}"));
    assert!(!file.workflow.contains_key("hooks"));
    let hooks = file.config["hooks"].as_array().expect("hooks is an array of tables");
    assert_eq!(hooks.len(), 1);
    assert_eq!(hooks[0]["run"].as_str(), Some("echo done"));
    let preset = merged(&[file]);
    let hooks = preset.config["hooks"].as_array().expect("hooks stays under config");
    assert_eq!((hooks.len(), hooks[0]["event"].as_str()), (1, Some("turn_end")));
}

#[test]
fn layers_use_a_named_file_as_the_preset() {
    let env = Env::new();
    env.global_toml("preset = \"mine\"\n");
    env.write_home("workflows/mine.toml", "[review]\nwhen = \"per_wave\"\ndiff_ignore = [\"x/**\"]\n");
    let (settings, sources) = env.try_load_session(&[]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(settings.workflow.review.when, "per_wave");
    assert_eq!(settings.workflow.review.diff_ignore, ["x/**"]);
    assert_eq!(sources.of("workflow.review.when"), "preset mine");
    env.write_home("workflows/mine.toml", "[review]\nwhen = \"off\"\n");
    let (settings, _) = env.try_load_session(&[]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(settings.workflow.review.when, "off");
}

#[test]
fn an_unapproved_project_file_loses_its_trusted_keys() {
    let env = Env::new();
    env.project_toml("preset = \"mine\"\n");
    env.write_project(".teff/config.toml", "[[hooks]]\nevent = \"turn_end\"\nrun = \"echo project\"\n");
    env.write_project(
        ".teff/workflows/mine.toml",
        "[review]\nwhen = \"per_wave\"\n[checks]\ntest = \"cargo test\"\n[[hooks]]\nevent = \"turn_end\"\nrun = \"echo from-file\"\n",
    );
    let (before, _) = env.try_load_session(&[]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(before.workflow.checks.test, None);
    assert!(!before.config.hooks.iter().any(|h| h.run == "echo from-file"), "{:?}", before.config.hooks);
    assert_eq!(before.workflow.review.when, "per_wave");
    env.approve();
    let (after, _) = env.try_load_session(&[]).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(after.workflow.checks.test.as_deref(), Some("cargo test"));
    assert!(after.config.hooks.iter().any(|h| h.run == "echo from-file"), "{:?}", after.config.hooks);
}

#[test]
fn names_lists_shipped_then_global_then_project() {
    let roots = Roots::new();
    roots.global("gamma", "");
    roots.global("alpha", "");
    roots.local("beta", "");
    roots.local("alpha", "");
    let mut expected: Vec<String> = presets::names().iter().map(|n| n.to_string()).collect();
    expected.extend(["alpha", "gamma", "beta"].map(String::from));
    assert_eq!(names(&roots.home, &roots.project), expected);
}
