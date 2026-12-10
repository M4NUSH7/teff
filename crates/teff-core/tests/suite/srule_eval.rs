use teff_core::{
    index::Lang,
    srule::{Finding, RuleSet, Severity, embedded, eval_rule, scan_source},
    structural::Tree,
};

const PYTHON: &str = include_str!("../fixtures/srule/python.py");

fn rules(expression: &str) -> RuleSet {
    RuleSet::from_str(&format!("id = 'example'\nlanguage = 'python'\nseverity = 'error'\nmessage = 'Review'\n[rule]\n{expression}")).unwrap()
}

fn scan(expression: &str, source: &str) -> Vec<Finding> {
    scan_source(&rules(expression), "sample.py", source, Lang::Python)
}

fn lines(expression: &str) -> Vec<u32> {
    scan(expression, PYTHON)
        .iter()
        .map(|finding| finding.line)
        .collect()
}

#[test]
fn all_any_not_kind_and_regex_evaluate_on_python() {
    assert_eq!(
        lines(r#"all = [{pattern = "eval($X)"}, {regex = '^eval\(user\)$'}]"#),
        [1]
    );
    assert_eq!(
        lines(r#"any = [{pattern = "eval($X)"}, {pattern = "exec($X)"}]"#),
        [1, 2, 3, 8, 10]
    );
    assert_eq!(
        lines(
            r#"pattern = "eval($X)"
not = {pattern = 'eval("safe")'}"#
        ),
        [1, 8, 10]
    );
    assert_eq!(lines("kind = 'call'"), [1, 2, 3, 4, 5, 8, 10, 13, 14]);
    assert_eq!(lines(r#"regex = '^exec\(user\)$'"#), [2]);
}

#[test]
fn any_uses_first_successful_alternative_and_not_never_binds() {
    let findings = scan(
        r#"any = [{pattern = "eval($X)"}, {pattern = "eval($Y)"}]"#,
        "eval(user)",
    );
    assert_eq!(findings.len(), 1);
    assert_eq!(
        findings[0].captures.get("X").map(String::as_str),
        Some("user")
    );
    assert!(!findings[0].captures.contains_key("Y"));
    let findings = scan(
        r#"pattern = "eval($X)"
not = {all = [{pattern = 'eval($Y)'}, {regex = 'never'}]}"#,
        "eval(user)",
    );
    assert_eq!(findings.len(), 1);
    assert!(!findings[0].captures.contains_key("Y"));
}

#[test]
fn has_finds_descendants_but_neighbor_stops_at_direct_children() {
    assert_eq!(
        lines("kind = 'call'\nhas = {kind = 'string'}"),
        [3, 4, 5, 13]
    );
    assert!(lines("kind = 'call'\nhas = {kind = 'string', stop_by = 'neighbor'}").is_empty());
    assert_eq!(
        lines("kind = 'call'\nhas = {kind = 'argument_list', stop_by = 'neighbor'}"),
        [1, 2, 3, 4, 5, 8, 10, 13, 14]
    );
}

#[test]
fn inside_captures_a_function_name_then_applies_its_constraint() {
    let expression = r#"pattern = 'eval($X)'
[rule.inside]
pattern = '''def $NAME($$$ARGS):
    $$$BODY'''
[constraints.NAME]
regex = '^dangerous$'"#;
    let found = scan(expression, PYTHON);
    assert_eq!(found.iter().map(|f| f.line).collect::<Vec<_>>(), [8]);
    assert_eq!(found[0].captures["NAME"], "dangerous");
    assert_eq!(found[0].captures["X"], "value");
}

#[test]
fn inside_neighbor_cannot_reach_a_grandparent() {
    assert_eq!(
        lines("pattern = 'eval($X)'\ninside = {kind = 'function_definition'}"),
        [8, 10]
    );
    assert!(
        lines(
            "pattern = 'eval($X)'\ninside = {kind = 'function_definition', stop_by = 'neighbor'}"
        )
        .is_empty()
    );
    assert_eq!(
        lines(
            "pattern = 'eval($X)'\ninside = {kind = 'expression_statement', stop_by = 'neighbor'}"
        ),
        [1, 3, 8, 10]
    );
}

#[test]
fn argument_constraint_rejects_lists_and_accepts_binary_operators() {
    assert_eq!(
        lines(
            r#"pattern = 'subprocess.run($CMD)'
[constraints.CMD]
any = [{kind = 'binary_operator'}, {kind = 'interpolation'}]"#
        ),
        [5]
    );
}

#[test]
fn sequence_constraints_require_every_element_and_accept_empty_sequences() {
    let expression = r#"pattern = 'send($$$ARGS)'
[constraints.ARGS]
kind = 'string'"#;
    let found = scan(
        expression,
        "send(\"first\", \"second\")\nsend(1, \"second\")\nsend()\n",
    );
    assert_eq!(found.iter().map(|f| f.line).collect::<Vec<_>>(), [1, 3]);
    assert_eq!(found[0].captures["ARGS"], "\"first\", \"second\"");
    assert_eq!(found[1].captures["ARGS"], "");
}

#[test]
fn all_patterns_share_captures_and_conflicts_reject() {
    let found = scan(
        r#"all = [{pattern = '$A = $A + 1'}, {pattern = '$B = $A + 1'}]"#,
        PYTHON,
    );
    assert_eq!(found.iter().map(|f| f.line).collect::<Vec<_>>(), [11]);
    assert_eq!(found[0].captures["A"], "x");
    assert_eq!(found[0].captures["B"], "x");
    assert!(
        scan(
            r#"all = [{pattern = 'f($A, $_)'}, {pattern = 'f($_, $A)'}]"#,
            "f(x, y)"
        )
        .is_empty()
    );
    assert_eq!(
        scan(
            r#"all = [{pattern = 'f($A, $_)'}, {pattern = 'f($_, $A)'}]"#,
            "f(x, x)"
        )
        .len(),
        1
    );
}

#[test]
fn relations_merge_captures_without_overwriting_existing_values() {
    let expression = "pattern = 'f($X)'\ninside = {pattern = 'g($X)'}";
    assert!(scan(expression, "g(f(x))").is_empty());
    let found = scan("pattern = 'g($X)'\nhas = {pattern = 'f($Y)'}", "g(f(x))");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].captures["X"], "f(x)");
    assert_eq!(found[0].captures["Y"], "x");
}

#[test]
fn findings_expand_templates_preserve_severity_positions_and_sort_order() {
    let pack = embedded(&[("test", include_str!("../fixtures/srule/pack.toml"))]);
    let found = scan_source(&pack, "fixture.py", PYTHON, Lang::Python);
    assert_eq!(
        found
            .iter()
            .map(|f| (f.line, f.rule_id.as_str()))
            .collect::<Vec<_>>(),
        [
            (1, "unsafe-eval"),
            (2, "unsafe-exec"),
            (3, "unsafe-eval"),
            (8, "unsafe-eval"),
            (10, "unsafe-eval")
        ]
    );
    assert_eq!(found[0].severity, Severity::Warning);
    assert_eq!(found[1].severity, Severity::Info);
    assert_eq!(found[0].message, "Review user");
    assert_eq!(found[0].fix.as_deref(), Some("safe(user)"));
    assert_eq!((found[3].line, found[3].end_line, found[3].col), (8, 8, 9));
    assert_eq!(found[3].path, "fixture.py");
    assert_eq!(found[3].text, "eval(value)");
    let same_line = pack.overlay(rules("pattern = 'eval($X)'"));
    let found = scan_source(&same_line, "fixture.py", "eval(user)", Lang::Python);
    assert_eq!(
        found.iter().map(|f| f.rule_id.as_str()).collect::<Vec<_>>(),
        ["example", "unsafe-eval"]
    );
}

#[test]
fn findings_cut_text_at_two_hundred_unicode_characters_and_drop_duplicates() {
    let source = format!("eval(\"{}\")", "é".repeat(250));
    let found = scan("pattern = 'eval($X)'", &source);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].text.chars().count(), 200);
    assert_eq!(found[0].text, source.chars().take(200).collect::<String>());
    assert_eq!(scan(r#"regex = '^eval\(user\)$'"#, "eval(user)").len(), 1);
}

#[test]
fn multiline_matches_keep_their_end_line() {
    let found = scan("pattern = 'eval($X)'", "eval(\n    user\n)\n");
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].line, found[0].end_line, found[0].col), (1, 3, 1));
}

#[test]
fn templates_use_original_sequence_separators_and_report_missing_alternative_captures() {
    let rules = RuleSet::from_str(
        r#"id = 'template'
language = 'python'
severity = 'info'
message = 'Arguments $$$A'
fix = 'safe($$$A)'
[rule]
pattern = 'send($$$A)'"#,
    )
    .unwrap();
    let found = scan_source(&rules, "sample.py", "send(first,  second)", Lang::Python);
    assert_eq!(found[0].message, "Arguments first,  second");
    assert_eq!(found[0].fix.as_deref(), Some("safe(first,  second)"));
    assert_eq!(found[0].captures["A"], "first, second");
    let rules = RuleSet::from_str(
        r#"id = 'alternative'
language = 'python'
severity = 'error'
message = '$Y'
fix = 'safe($Y)'
[rule]
any = [{pattern = 'eval($X)'}, {pattern = 'exec($Y)'}]"#,
    )
    .unwrap();
    let found = scan_source(&rules, "sample.py", "eval(input)", Lang::Python);
    assert_eq!(found[0].message, "$Y [template error]");
    assert_eq!(found[0].fix.as_deref(), Some("safe($Y) [template error]"));
}

#[test]
fn multiple_language_rule_finds_javascript_typescript_and_tsx() {
    let rules = RuleSet::from_str(
        r#"id = 'eval'
language = ['javascript', 'typescript', 'tsx']
severity = 'error'
message = 'Review $X'
[rule]
pattern = 'eval($X)'"#,
    )
    .unwrap();
    for (path, source, lang) in [
        (
            "call.js",
            include_str!("../fixtures/srule/call.js"),
            Lang::JavaScript,
        ),
        (
            "call.ts",
            include_str!("../fixtures/srule/call.ts"),
            Lang::TypeScript,
        ),
        (
            "call.tsx",
            include_str!("../fixtures/srule/call.tsx"),
            Lang::Tsx,
        ),
    ] {
        let found = scan_source(&rules, path, source, lang);
        assert_eq!(found.len(), 1, "{path}");
        assert_eq!(found[0].captures["X"], "input");
    }
    assert!(scan_source(&rules, "sample.py", "eval(input)", Lang::Python).is_empty());
    let tree = Tree::parse("eval(input)", Lang::Python).unwrap();
    assert!(eval_rule(rules.get("eval").unwrap(), &tree).is_empty());
}

#[test]
fn scan_returns_empty_when_the_tree_cannot_be_parsed() {
    assert!(scan("kind = 'call'", &"x".repeat(1024 * 1024 + 1)).is_empty());
}

#[test]
fn public_eval_returns_preorder_nested_matches_and_wildcard_roots() {
    let rules = rules("pattern = 'g($X)'");
    let tree = Tree::parse("g(g(1))", Lang::Python).unwrap();
    let found = eval_rule(rules.get("example").unwrap(), &tree);
    assert_eq!(
        found.iter().map(|m| m.node.text()).collect::<Vec<_>>(),
        ["g(g(1))", "g(1)"]
    );
    let wildcard = scan("pattern = '$X'", "g(1)");
    assert!(wildcard.iter().any(|f| f.captures["X"] == "1"));
}

#[test]
fn multi_statement_patterns_retain_the_complete_match_extent() {
    let found = scan(
        "pattern = '''first($X)\nsecond($X)'''",
        "before()\nfirst(value)\nsecond(value)\nafter()\n",
    );
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].line, found[0].end_line), (2, 3));
}
