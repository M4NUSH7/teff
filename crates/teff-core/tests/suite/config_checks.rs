//! `propose_checks` for each manifest kind and for none (plan section 6).
//!
//! The manifests are written into temporary folders: a `Cargo.toml` inside a fixture folder
//! would be picked up by cargo itself.

use std::fs;
use std::path::Path;

use teff_core::config::{Checks, propose_checks};

fn dir_with(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        fs::write(dir.path().join(name), text).unwrap();
    }
    dir
}

fn checks(dir: &Path) -> (Option<String>, Option<String>, Option<String>) {
    let c = propose_checks(dir);
    (c.typecheck, c.test, c.lint)
}

fn some(a: &str, b: &str, c: &str) -> (Option<String>, Option<String>, Option<String>) {
    (Some(a.into()), Some(b.into()), Some(c.into()))
}

#[test]
fn cargo_toml() {
    let d = dir_with(&[("Cargo.toml", "[package]\nname = \"x\"\n")]);
    assert_eq!(
        checks(d.path()),
        some("cargo check", "cargo test --no-fail-fast", "cargo clippy -- -D warnings")
    );
}

#[test]
fn package_json_proposes_only_the_scripts_that_exist() {
    let d = dir_with(&[(
        "package.json",
        r#"{"name":"x","scripts":{"test":"jest","lint":"eslint .","build":"tsc"}}"#,
    )]);
    assert_eq!(
        checks(d.path()),
        (
            None,
            Some("npm run test".into()),
            Some("npm run lint".into())
        )
    );

    let d = dir_with(&[(
        "package.json",
        r#"{"scripts":{"typecheck":"tsc --noEmit","test":"vitest","lint":"eslint ."}}"#,
    )]);
    assert_eq!(
        checks(d.path()),
        some("npm run typecheck", "npm run test", "npm run lint")
    );

    let d = dir_with(&[("package.json", r#"{"name":"x"}"#)]);
    assert_eq!(propose_checks(d.path()), Checks::default());

    let d = dir_with(&[("package.json", "not json")]);
    assert_eq!(propose_checks(d.path()), Checks::default());
}

#[test]
fn pyproject_pytest_table_or_tests_folder_and_ruff_table() {
    let d = dir_with(&[(
        "pyproject.toml",
        "[tool.pytest.ini_options]\naddopts = \"-q\"\n\n[tool.ruff]\nline-length = 100\n",
    )]);
    assert_eq!(
        checks(d.path()),
        (None, Some("pytest".into()), Some("ruff check".into()))
    );

    let d = dir_with(&[("pyproject.toml", "[project]\nname = \"x\"\n")]);
    fs::create_dir(d.path().join("tests")).unwrap();
    assert_eq!(checks(d.path()), (None, Some("pytest".into()), None));

    let d = dir_with(&[("pyproject.toml", "[tool.ruff.lint]\nselect = [\"E\"]\n")]);
    assert_eq!(checks(d.path()), (None, None, Some("ruff check".into())));

    let d = dir_with(&[("pyproject.toml", "[project]\nname = \"x\"\n")]);
    assert_eq!(propose_checks(d.path()), Checks::default());
}

#[test]
fn go_mod() {
    let d = dir_with(&[("go.mod", "module example.com/x\n")]);
    assert_eq!(
        checks(d.path()),
        some("go build ./...", "go test ./...", "go vet ./...")
    );
}

#[test]
fn no_manifest_proposes_nothing() {
    let d = dir_with(&[("README.md", "hello\n")]);
    assert_eq!(propose_checks(d.path()), Checks::default());
}

#[test]
fn several_manifests_the_first_in_the_documented_order_wins() {
    let all = [
        ("Cargo.toml", "[package]\nname = \"x\"\n"),
        ("package.json", r#"{"scripts":{"test":"jest"}}"#),
        ("pyproject.toml", "[tool.ruff]\n"),
        ("go.mod", "module x\n"),
    ];
    let d = dir_with(&all);
    assert_eq!(checks(d.path()).1.as_deref(), Some("cargo test --no-fail-fast"));
    let d = dir_with(&all[1..]);
    assert_eq!(checks(d.path()).1.as_deref(), Some("npm run test"));
    let d = dir_with(&all[2..]);
    assert_eq!(checks(d.path()).2.as_deref(), Some("ruff check"));
    let d = dir_with(&all[3..]);
    assert_eq!(checks(d.path()).1.as_deref(), Some("go test ./..."));
}
