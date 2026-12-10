use serde::Deserialize;
use std::{collections::BTreeMap, path::Path};
use teff_core::{
    index::Lang,
    structural::{Pattern, StructError, Tree, find_all},
};

#[derive(Deserialize)]
struct Cases {
    case: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    pattern: String,
    lang: Lang,
    file: String,
    lines: Vec<u32>,
    #[serde(default)]
    captures: BTreeMap<String, String>,
    #[serde(default)]
    multi: BTreeMap<String, Vec<String>>,
}

#[test]
fn six_languages_have_four_fixture_cases_each() {
    let cases: Cases = toml::from_str(include_str!("../fixtures/structural/cases.toml")).unwrap();
    assert_eq!(cases.case.len(), 24);
    for lang in [
        Lang::Rust,
        Lang::TypeScript,
        Lang::Tsx,
        Lang::JavaScript,
        Lang::Python,
        Lang::Go,
    ] {
        assert_eq!(
            cases.case.iter().filter(|case| case.lang == lang).count(),
            4
        );
    }
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/structural");
    for case in cases.case {
        let source = std::fs::read_to_string(fixtures.join(&case.file)).unwrap();
        let tree = Tree::parse(&source, case.lang).unwrap();
        let pattern = Pattern::parse(&case.pattern, case.lang).unwrap();
        let matches = find_all(&pattern, &tree, 0);
        assert_eq!(
            matches
                .iter()
                .map(|m| m.node.start_line())
                .collect::<Vec<_>>(),
            case.lines,
            "{}: {}",
            case.file,
            case.pattern
        );
        for found in matches {
            let mut expected_names = case
                .captures
                .keys()
                .chain(case.multi.keys())
                .cloned()
                .collect::<Vec<_>>();
            expected_names.sort();
            assert_eq!(found.captures.names(), expected_names);
            for (name, text) in &case.captures {
                assert_eq!(
                    found.captures.single(name).unwrap().node.text(),
                    text,
                    "{}: {name}",
                    case.file
                );
            }
            for (name, texts) in &case.multi {
                assert_eq!(
                    found
                        .captures
                        .multi(name)
                        .unwrap()
                        .iter()
                        .map(|cap| cap.node.text())
                        .collect::<Vec<_>>(),
                    texts.iter().map(String::as_str).collect::<Vec<_>>()
                );
            }
        }
    }
}

#[test]
fn kinds_leaf_text_and_anonymous_operators_are_exact() {
    let tree = Tree::parse(
        "foo(); bar(1); foo(2); a + b; a - b; 'a'; 'b';",
        Lang::JavaScript,
    )
    .unwrap();
    let calls = find_all(
        &Pattern::parse("foo($X)", Lang::JavaScript).unwrap(),
        &tree,
        0,
    );
    assert_eq!(
        calls.iter().map(|m| m.node.text()).collect::<Vec<_>>(),
        ["foo(2)"]
    );
    assert_eq!(
        find_all(&Pattern::parse("'a'", Lang::JavaScript).unwrap(), &tree, 0).len(),
        1
    );
    assert_eq!(
        find_all(
            &Pattern::parse("$A + $B", Lang::JavaScript).unwrap(),
            &tree,
            0
        )
        .len(),
        1
    );
    let tree = Tree::parse("fn f() { unsafe { work(); } { work(); } }", Lang::Rust).unwrap();
    assert_eq!(
        find_all(
            &Pattern::parse("unsafe { work(); }", Lang::Rust).unwrap(),
            &tree,
            0
        )
        .len(),
        1
    );
}

#[test]
fn formatting_comments_and_trailing_separators_are_ignored() {
    let source = "foo(\n  first, /* gap */\n  second,\n);\nfoo(first, second);";
    let tree = Tree::parse(source, Lang::JavaScript).unwrap();
    let matches = find_all(
        &Pattern::parse("foo($A, $B)", Lang::JavaScript).unwrap(),
        &tree,
        0,
    );
    assert_eq!(
        matches
            .iter()
            .map(|m| m.node.start_line())
            .collect::<Vec<_>>(),
        [1, 5]
    );
    assert!(
        matches
            .iter()
            .all(|m| m.captures.single("B").unwrap().node.text() == "second")
    );
}

#[test]
fn invalid_empty_lowercase_literal_and_sequence_patterns() {
    assert!(
        matches!(Pattern::parse("fn {", Lang::Rust), Err(StructError::BadPattern(message)) if message.starts_with("does not parse as rust: "))
    );
    assert!(matches!(
        Pattern::parse(" \n\t", Lang::Rust),
        Err(StructError::PatternEmpty)
    ));
    let pattern = Pattern::parse("$x", Lang::JavaScript).unwrap();
    assert!(pattern.metavars().is_empty());
    let tree = Tree::parse("const result = $x; const other = x;", Lang::JavaScript).unwrap();
    assert_eq!(find_all(&pattern, &tree, 0).len(), 1);
    for source in ["\"$X\"", "\"__TEFF_S_X__\"", "`value ${x}`"] {
        let pattern = Pattern::parse(source, Lang::JavaScript).unwrap();
        assert!(pattern.metavars().is_empty());
        let tree = Tree::parse(&format!("const result = {source};"), Lang::JavaScript).unwrap();
        let matches = find_all(&pattern, &tree, 0);
        assert_eq!(matches.len(), 1);
        assert!(matches[0].captures.names().is_empty());
    }
    assert!(
        matches!(Pattern::parse("f($$$A, $$$B)", Lang::JavaScript), Err(StructError::BadPattern(message)) if message == "two sequence metavariables in one list")
    );
    assert!(Pattern::parse("f(g($$$A), $$$B)", Lang::JavaScript).is_ok());
    let pattern = Pattern::parse("foo($_, $A, $$$REST)", Lang::JavaScript).unwrap();
    assert_eq!(pattern.metavars(), ["A", "REST"]);
}

#[test]
fn node_references_preserve_coordinates_and_tree_identity() {
    let source = "// first\n  foo(α, beta);\n";
    let tree = Tree::parse(source, Lang::JavaScript).unwrap();
    assert_eq!(tree.lang(), Lang::JavaScript);
    assert_eq!(tree.source(), source);
    let pattern = Pattern::parse("foo($A, $B)", Lang::JavaScript).unwrap();
    assert_eq!(pattern.lang(), tree.lang());
    assert_eq!(pattern.root_kind(), "call_expression");
    let found = find_all(&pattern, &tree, 0).remove(0);
    assert_eq!(
        (
            found.node.start_line(),
            found.node.end_line(),
            found.node.start_col()
        ),
        (2, 2, 3)
    );
    assert_eq!(&source[found.node.byte_range()], "foo(α, beta)");
    assert!(found.node.is_named());
    let parent = found.node.parent().unwrap();
    assert!(
        parent
            .named_children()
            .iter()
            .any(|child| child.id() == found.node.id())
    );
    let arguments = found.node.named_children().into_iter().find(|c| c.kind() == "arguments").unwrap();
    assert!(arguments.children().len() > arguments.named_children().len());
    let again = find_all(&pattern, &tree, 1).remove(0);
    assert_eq!(again.node.id(), found.node.id());
}
