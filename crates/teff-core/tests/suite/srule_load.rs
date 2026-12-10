use teff_core::srule::{RuleSet, embedded, load_dir};

fn document(rule: &str) -> String {
    format!(
        "id = 'validate'\nlanguage = 'python'\nseverity = 'error'\nmessage = 'Review'\n[rule]\n{rule}\n"
    )
}

fn rejects(source: &str, id: &str, cause: &str) {
    let issue = RuleSet::from_str(source).unwrap_err();
    assert_eq!(issue.rule_id.as_deref(), Some(id), "{issue}");
    assert!(issue.error.contains(cause), "{issue}");
}

#[test]
fn unknown_keys_are_rejected_at_every_level() {
    rejects(
        &document("kind = 'call'\nunknown = true"),
        "validate",
        "unknown",
    );
    rejects(
        &document("kind = 'call'")
            .replace("message = 'Review'", "message = 'Review'\nextra = true"),
        "validate",
        "extra",
    );
    rejects(
        &document("kind = 'call'\n[rule.has]\nkind = 'string'\nextra = true"),
        "validate",
        "extra",
    );
}

#[test]
fn empty_all_and_any_are_rejected() {
    for key in ["all", "any"] {
        rejects(&document(&format!("{key} = []")), "validate", "empty");
    }
}

#[test]
fn not_cannot_be_a_list() {
    rejects(
        &document("kind = 'call'\nnot = [{kind = 'string'}]"),
        "validate",
        "invalid type",
    );
}

#[test]
fn regex_is_compiled_with_a_size_limit() {
    rejects(&document("regex = '['"), "validate", "regex");
    rejects(&document("regex = 'a{1000000}'"), "validate", "regex");
}

#[test]
fn patterns_are_validated_in_every_language() {
    rejects(&document("pattern = 'def broken('"), "validate", "python");
    let source = document("pattern = '''def f():\n    pass'''")
        .replace("language = 'python'", "language = ['python', 'javascript']");
    rejects(&source, "validate", "javascript");
}

#[test]
fn message_and_fix_cannot_reference_unbound_metavariables() {
    for key in ["message", "fix"] {
        let source = document("pattern = 'eval($X)'");
        let source = if key == "message" {
            source.replace("message = 'Review'", "message = '$MISSING'")
        } else {
            source.replace("[rule]", "fix = '$$$MISSING'\n[rule]")
        };
        rejects(&source, "validate", "MISSING");
    }
    rejects(
        &document("kind = 'call'\nnot = {pattern = 'eval($X)'}")
            .replace("message = 'Review'", "message = '$X'"),
        "validate",
        "positive patterns",
    );
}

#[test]
fn constraints_cannot_name_an_unbound_metavariable() {
    rejects(
        &document("pattern = 'eval($X)'\n[constraints.MISSING]\nkind = 'identifier'"),
        "validate",
        "constraint metavariable MISSING",
    );
}

#[test]
fn severity_is_lowercase_and_known() {
    for severity in ["fatal", "Error"] {
        rejects(
            &document("kind = 'call'")
                .replace("severity = 'error'", &format!("severity = '{severity}'")),
            "validate",
            "unknown variant",
        );
    }
}

#[test]
fn duplicate_ids_are_rejected() {
    let single = document("kind = 'call'");
    let source = format!(
        "[[rules]]\n{}\n[[rules]]\n{}",
        single.replace("[rule]", "[rules.rule]"),
        single.replace("[rule]", "[rules.rule]")
    );
    rejects(&source, "validate", "duplicate id");
}

#[test]
fn ids_are_nonempty_and_restricted() {
    for id in ["", "Bad_ID", "space id", "é"] {
        rejects(
            &document("kind = 'call'").replace("id = 'validate'", &format!("id = '{id}'")),
            id,
            "[a-z0-9-]",
        );
    }
}

#[test]
fn a_rule_needs_a_positive_atom() {
    for rule in [
        "not = {kind = 'call'}",
        "inside = {kind = 'function_definition'}",
        "has = {kind = 'string'}",
        "all = [{not = {kind = 'call'}}]",
    ] {
        rejects(&document(rule), "validate", "positive atom");
    }
}

#[test]
fn language_and_stop_by_are_validated() {
    rejects(
        &document("kind = 'call'").replace("language = 'python'", "language = 'shell'"),
        "validate",
        "language",
    );
    rejects(
        &document("kind = 'call'\nhas = {kind = 'string', stop_by = 'forever'}"),
        "validate",
        "stop_by",
    );
}

#[test]
fn fixtures_load_bad_toml_and_yaml_are_reported() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/srule");
    let (rules, issues) = load_dir(&dir);
    assert_eq!(rules.ids(), ["unsafe-eval", "unsafe-exec"]);
    assert_eq!(issues.len(), 2);
    assert!(
        issues
            .iter()
            .any(|i| i.path.ends_with("skipped.yaml") && i.error.contains("TOML"))
    );
    assert!(
        issues
            .iter()
            .any(|i| i.path.ends_with("bad.toml") && i.rule_id.as_deref() == Some("bad-rule"))
    );
}

#[test]
fn embedded_test_pack_loads() {
    let pack = embedded(&[("test-pack", include_str!("../fixtures/srule/pack.toml"))]);
    assert_eq!(pack.ids(), ["unsafe-eval", "unsafe-exec"]);
}

#[test]
#[should_panic(expected = "broken-pack")]
fn invalid_embedded_rule_panics() {
    embedded(&[("broken-pack", include_str!("../fixtures/srule/bad.toml"))]);
}
