//! No test file of the crate keeps a temporary folder or forgets a guard that would remove it.

use std::path::{Path, PathBuf};

fn test_sources() -> Vec<(String, String)> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("read dir").flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut files = Vec::new();
    walk(&root, &mut files);
    files
        .into_iter()
        .filter(|p| p.file_name().is_some_and(|n| n != "40_05_tests_remove_temp_folders.rs"))
        .map(|p| (p.display().to_string(), std::fs::read_to_string(&p).expect("read test file")))
        .collect()
}

fn lines_with(needle: &str) -> Vec<String> {
    let mut hits = Vec::new();
    for (file, text) in test_sources() {
        for (i, line) in text.lines().enumerate() {
            if line.contains(needle) {
                hits.push(format!("{file}:{}", i + 1));
            }
        }
    }
    hits
}

#[test]
fn no_test_file_calls_keep_on_a_temp_folder() {
    let hits = lines_with(&[".ke", "ep()"].concat());
    assert!(hits.is_empty(), "a temporary folder is kept: {hits:?}");
}

#[test]
fn no_test_file_calls_into_path_on_a_temp_folder() {
    let hits = lines_with(&[".into_", "path()"].concat());
    assert!(hits.is_empty(), "a temporary folder is kept: {hits:?}");
}

#[test]
fn no_test_file_forgets_a_guard() {
    let mut hits = lines_with(&["mem::for", "get("].concat());
    hits.extend(lines_with(&["Manually", "Drop"].concat()));
    assert!(hits.is_empty(), "a guard is forgotten: {hits:?}");
}
