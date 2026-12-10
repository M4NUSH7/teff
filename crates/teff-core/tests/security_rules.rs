use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use teff_core::{
    index::Lang,
    security::rules,
    srule::{RuleSet, Severity, scan_source},
};

fn crate_dir(sub: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(sub)
}

fn expectations() -> toml::Table {
    let text = fs::read_to_string(crate_dir("tests/fixtures/security/expect.toml")).unwrap();
    toml::from_str(&text).unwrap()
}

fn fixture(id: &str, kind: &str) -> (String, String, Lang) {
    let dir = crate_dir("tests/fixtures/security").join(id);
    let path = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{id}: {e}"))
        .map(|entry| entry.unwrap().path())
        .find(|path| path.file_stem().and_then(|s| s.to_str()) == Some(kind))
        .unwrap_or_else(|| panic!("{id}: no {kind} fixture"));
    let name = path.file_name().unwrap().to_string_lossy().into_owned();
    let lang = Lang::from_path(&name).unwrap_or_else(|| panic!("{id}: {name} has no language"));
    (name, fs::read_to_string(&path).unwrap(), lang)
}

fn severity(name: &str) -> Severity {
    match name {
        "error" => Severity::Error,
        "warning" => Severity::Warning,
        other => panic!("unexpected severity {other}"),
    }
}

#[test]
fn every_rule_flags_its_hit_at_the_expected_line_and_skips_its_near_miss() {
    let pack = rules();
    let expect = expectations();
    assert_eq!(pack.ids().len(), 26);
    assert_eq!(
        expect.len(),
        pack.ids().len(),
        "expect.toml lists every rule"
    );
    for id in pack.ids() {
        let want = expect
            .get(id)
            .and_then(|v| v.as_table())
            .unwrap_or_else(|| panic!("{id}: no entry in expect.toml"));
        let line = want["line"].as_integer().unwrap() as u32;
        let wanted = severity(want["severity"].as_str().unwrap());
        assert_eq!(
            pack.get(id).unwrap().severity,
            wanted,
            "{id}: rule severity"
        );
        let (name, source, lang) = fixture(id, "hit");
        let found = scan_source(pack, &name, &source, lang);
        assert!(
            found
                .iter()
                .any(|f| f.rule_id == id && f.line == line && f.severity == wanted),
            "{id}: expected line {line}, got {:?}",
            found
                .iter()
                .map(|f| (&f.rule_id, f.line))
                .collect::<Vec<_>>()
        );
        let (name, source, lang) = fixture(id, "miss");
        let found = scan_source(pack, &name, &source, lang);
        assert!(
            found.iter().all(|f| f.rule_id != id),
            "{id}: near miss flagged at {:?}",
            found
                .iter()
                .filter(|f| f.rule_id == id)
                .map(|f| f.line)
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn every_pack_file_loads_has_a_unique_id_and_names_a_safe_alternative() {
    let dir = crate_dir("rules/security");
    let mut stems = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
        let set = RuleSet::from_str(&fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|e| panic!("{stem}: {e}"));
        let found = set.ids();
        assert_eq!(
            found,
            [stem.as_str()],
            "{stem}: one rule named like its file"
        );
        assert!(ids.insert(stem.clone()), "{stem}: duplicate id");
        let rule = set.get(&stem).unwrap();
        assert!(!rule.message.trim().is_empty(), "{stem}: message");
        assert!(
            rule.note.as_deref().is_some_and(|n| !n.trim().is_empty()),
            "{stem}: note names the safe form"
        );
        stems.insert(stem);
    }
    let pack: BTreeSet<String> = rules().ids().into_iter().map(str::to_owned).collect();
    assert_eq!(pack, stems, "the embedded list matches the rule files");
    assert_eq!(pack.len(), 26);
}

#[test]
fn no_registry_rule_is_referenced_by_the_pack() {
    for entry in fs::read_dir(crate_dir("rules/security")).unwrap() {
        let text = fs::read_to_string(entry.unwrap().path())
            .unwrap()
            .to_lowercase();
        assert!(!text.contains("semgrep.dev") && !text.contains("registry"));
    }
}
