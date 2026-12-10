use std::fs;
use std::path::{Path, PathBuf};

use teff_core::bench_live::{LiveTask, load_tasks};

const EXISTING: [&str; 8] = ["read-heavy", "search-heavy", "failing-test", "shell-heavy", "refactor", "docs", "multi-file", "question"];
const NEW: [&str; 4] = ["long-output", "many-steps", "fix-cycle", "final-answer"];

fn live() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../benchmarks/live")
}

fn tasks() -> Vec<LiveTask> {
    load_tasks(&live().join("tasks")).unwrap()
}

fn new_tasks() -> Vec<LiveTask> {
    let all = tasks();
    NEW.iter().map(|name| all.iter().find(|t| t.name == *name).unwrap_or_else(|| panic!("missing task {name}")).clone()).collect()
}

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        out.push(path.clone());
        if entry.file_type().unwrap().is_dir() {
            files_under(&path, out);
        }
    }
}

// [SOT:bench:tasks] Pins the four efficiency tasks: names, order after the existing eight, fixtures and check files.
#[test]
fn the_four_efficiency_tasks_follow_the_existing_eight_in_order() {
    let names: Vec<String> = tasks().into_iter().map(|t| t.name).collect();
    assert!(names.len() >= 12);
    let mut unique = names.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), names.len());
    let expected: Vec<&str> = EXISTING.iter().chain(NEW.iter()).copied().collect();
    assert_eq!(names.iter().map(String::as_str).take(12).collect::<Vec<_>>(), expected);
}

#[test]
fn each_new_task_has_a_project_a_check_and_a_short_prompt() {
    for task in new_tasks() {
        let project = live().join("projects").join(&task.project);
        assert!(project.is_dir(), "{}: no project folder", task.name);
        assert!(project.join("check.py").is_file(), "{}: no check.py", task.name);
        assert_eq!(task.check, "python check.py", "{}", task.name);
        let prompt = task.prompt.trim();
        assert!(!prompt.is_empty() && task.prompt.chars().count() <= 600, "{}: prompt length", task.name);
    }
}

#[test]
fn the_four_projects_hold_the_files_their_tasks_rely_on() {
    let projects = live().join("projects");
    let inventory = projects.join("inventory");
    assert!(inventory.join("SPEC.md").is_file() && inventory.join("check.py").is_file());
    assert!(!inventory.join("inventory.py").exists());
    let edits = projects.join("edits");
    let changes = fs::read_to_string(edits.join("CHANGES.md")).unwrap();
    let lines: Vec<&str> = changes.lines().collect();
    assert_eq!(lines.len(), 8);
    for (i, line) in lines.iter().enumerate() {
        assert!(line.starts_with(&format!("{}. ", i + 1)), "CHANGES.md line {}", i + 1);
        assert!(edits.join(format!("m{}.py", i + 1)).is_file());
    }
    for (project, files) in [("cascade", ["stages.py", "check.py"]), ("answer", ["rates.py", "check.py"])] {
        for file in files {
            assert!(projects.join(project).join(file).is_file(), "{project}/{file}");
        }
    }
}

#[test]
fn the_four_projects_are_small_plain_and_free_of_secrets() {
    for task in new_tasks() {
        let mut found = Vec::new();
        files_under(&live().join("projects").join(&task.project), &mut found);
        assert!(!found.is_empty());
        for path in found {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let meta = fs::symlink_metadata(&path).unwrap();
            assert!(!meta.file_type().is_symlink(), "symbolic link: {}", path.display());
            assert!(!name.starts_with(".env"), "env file: {}", path.display());
            assert!(name != ".git", "git folder: {}", path.display());
            if meta.is_file() {
                assert!(meta.len() <= 8000, "{} is {} bytes", path.display(), meta.len());
            }
        }
    }
}

#[test]
fn the_hello_task_and_the_first_eight_names_are_unchanged() {
    let all = tasks();
    assert!(all.iter().any(|t| t.project == "hello"));
    let first: Vec<&str> = all.iter().take(8).map(|t| t.name.as_str()).collect();
    assert_eq!(first, EXISTING);
}
