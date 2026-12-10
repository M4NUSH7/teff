//! Only the engine boundary and `/override` write the user-input log (phase 13 unit 03).

use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "target" || n == ".git") {
                continue;
            }
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn log_writers_are_called_from_the_engine_and_the_overrides_module_only() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut files = Vec::new();
    rust_files(&crates, &mut files);
    assert!(files.len() > 50, "the scan found {} files", files.len());
    let (mut engine_prompt, mut engine_text) = (0, 0);
    let mut stray = Vec::new();
    for file in files {
        let name = file.to_string_lossy().replace('\\', "/");
        let allowed = name.contains("/teff-core/src/overrides/") || name.contains("/tests/");
        let is_engine = name.ends_with("/teff-core/src/engine.rs");
        let source = std::fs::read_to_string(&file).unwrap();
        for (n, line) in source.lines().enumerate() {
            for (call, engine) in [("record_prompt(", &mut engine_prompt), ("record_override_text(", &mut engine_text)] {
                if !line.contains(call) || line.contains(&format!("fn {call}")) {
                    continue;
                }
                if is_engine {
                    *engine += 1;
                } else if !allowed {
                    stray.push(format!("{name}:{}", n + 1));
                }
            }
        }
    }
    assert!(stray.is_empty(), "log writers called outside the engine and overrides: {stray:?}");
    assert!(engine_prompt <= 1 && engine_text <= 1, "engine hits: {engine_prompt}, {engine_text}");
}

#[test]
fn log_writers_are_not_public() {
    let source = include_str!("../../src/overrides/log.rs");
    for name in ["record_prompt", "record_override_text"] {
        assert!(source.contains(&format!("pub(crate) fn {name}(")), "{name} must be pub(crate)");
        assert!(!source.contains(&format!("pub fn {name}(")), "{name} must not be pub");
    }
}
