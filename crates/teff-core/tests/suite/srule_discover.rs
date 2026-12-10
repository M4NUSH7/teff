use teff_core::srule::{RuleSet, discover, embedded, load_dir};

fn rule(id: &str, message: &str) -> String {
    format!(
        "id = '{id}'\nlanguage = 'python'\nseverity = 'info'\nmessage = '{message}'\n[rule]\nkind = 'call'\n"
    )
}

#[test]
fn discover_overlays_home_then_trusted_project_and_preserves_load_issues() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("project");
    let home = temp.path().join("home");
    let home_rules = home.join("rules");
    let project_rules = project.join(".teff/rules");
    std::fs::create_dir_all(&home_rules).unwrap();
    std::fs::create_dir_all(&project_rules).unwrap();
    std::fs::write(home_rules.join("override.toml"), rule("shared", "home")).unwrap();
    std::fs::write(home_rules.join("home.toml"), rule("home-only", "home")).unwrap();
    std::fs::write(
        home_rules.join("bad.toml"),
        include_str!("../fixtures/srule/bad.toml"),
    )
    .unwrap();
    std::fs::write(
        project_rules.join("override.toml"),
        rule("shared", "project"),
    )
    .unwrap();
    std::fs::write(
        project_rules.join("project.toml"),
        rule("project-only", "project"),
    )
    .unwrap();
    std::fs::write(project_rules.join("skipped.yml"), "id: skipped").unwrap();
    let base = || {
        embedded(&[
            ("base", &rule("shared", "base")),
            ("kept", &rule("base-only", "base")),
        ])
    };
    let (rules, issues) = discover(&project, &home, true, base());
    assert_eq!(
        rules.ids(),
        ["base-only", "home-only", "project-only", "shared"]
    );
    assert_eq!(rules.get("shared").unwrap().message, "project");
    assert_eq!(issues.len(), 2);
    assert!(issues.iter().any(|issue| issue.path.ends_with("bad.toml")));
    assert!(
        issues
            .iter()
            .any(|issue| issue.path.ends_with("skipped.yml"))
    );
    let (rules, issues) = discover(&project, &home, false, base());
    assert_eq!(rules.ids(), ["base-only", "home-only", "shared"]);
    assert_eq!(rules.get("shared").unwrap().message, "home");
    assert_eq!(issues.len(), 1);
}

#[test]
fn overlay_without_and_language_selection_are_deterministic() {
    let base = RuleSet::from_str(&rule("replace", "base")).unwrap();
    let higher = RuleSet::from_str(&rule("replace", "higher"))
        .unwrap()
        .overlay(RuleSet::from_str(&rule("added", "added")).unwrap());
    let rules = base.overlay(higher);
    assert_eq!(rules.ids(), ["added", "replace"]);
    assert_eq!(rules.get("replace").unwrap().message, "higher");
    assert_eq!(rules.for_lang(teff_core::index::Lang::Python).count(), 2);
    assert_eq!(rules.for_lang(teff_core::index::Lang::Rust).count(), 0);
    let rules = rules.without(&["replace".into(), "absent".into()]);
    assert_eq!(rules.ids(), ["added"]);
    assert!(rules.get("replace").is_none());
}

#[test]
fn missing_directories_are_empty_and_duplicate_ids_are_reported() {
    let temp = tempfile::tempdir().unwrap();
    let (rules, issues) = load_dir(&temp.path().join("missing"));
    assert!(rules.ids().is_empty());
    assert!(issues.is_empty());
    std::fs::write(temp.path().join("a.toml"), rule("duplicate", "first")).unwrap();
    std::fs::write(temp.path().join("b.toml"), rule("duplicate", "second")).unwrap();
    let (rules, issues) = load_dir(temp.path());
    assert_eq!(rules.ids(), ["duplicate"]);
    assert_eq!(rules.get("duplicate").unwrap().message, "first");
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].rule_id.as_deref(), Some("duplicate"));
    assert!(issues[0].path.ends_with("b.toml"));
}
