use teff_core::{
    index::Lang,
    structural::{Captures, Pattern, StructError, Tree, expand, find_all, match_at},
};

#[test]
fn repeated_bindings_and_anonymous_variables() {
    let tree = Tree::parse("x == x; x == y;", Lang::JavaScript).unwrap();
    let same = find_all(
        &Pattern::parse("$A == $A", Lang::JavaScript).unwrap(),
        &tree,
        0,
    );
    assert_eq!(
        same.iter().map(|m| m.node.text()).collect::<Vec<_>>(),
        ["x == x"]
    );
    let anonymous = find_all(
        &Pattern::parse("$_ == $_", Lang::JavaScript).unwrap(),
        &tree,
        0,
    );
    assert_eq!(anonymous.len(), 2);
    assert!(anonymous.iter().all(|m| m.captures.names().is_empty()));
}

#[test]
fn sequences_match_empty_one_many_prefixes_and_suffixes() {
    let tree = Tree::parse(
        "f(); f(one); f(one, two, three); f(one, two, last);",
        Lang::JavaScript,
    )
    .unwrap();
    let all = find_all(
        &Pattern::parse("f($$$X)", Lang::JavaScript).unwrap(),
        &tree,
        0,
    );
    assert_eq!(
        all.iter()
            .map(|m| m.captures.multi("X").unwrap().len())
            .collect::<Vec<_>>(),
        [0, 1, 3, 3]
    );
    let prefix = find_all(
        &Pattern::parse("f($A, $$$R)", Lang::JavaScript).unwrap(),
        &tree,
        0,
    );
    assert_eq!(prefix.len(), 3);
    assert!(prefix[0].captures.multi("R").unwrap().is_empty());
    let suffix = find_all(
        &Pattern::parse("f($$$X, last)", Lang::JavaScript).unwrap(),
        &tree,
        0,
    );
    assert_eq!(suffix.len(), 1);
    assert_eq!(
        suffix[0]
            .captures
            .multi("X")
            .unwrap()
            .iter()
            .map(|cap| cap.node.text())
            .collect::<Vec<_>>(),
        ["one", "two"]
    );
    for pattern in ["f($$$)", "f($$$_)"] {
        let anonymous = find_all(
            &Pattern::parse(pattern, Lang::JavaScript).unwrap(),
            &tree,
            0,
        );
        assert_eq!(anonymous.len(), 4);
        assert!(anonymous.iter().all(|m| m.captures.names().is_empty()));
    }
}

#[test]
fn nested_matches_are_preorder_and_sequences_backtrack_through_later_bindings() {
    let tree = Tree::parse("g(g(1)); f(a, last, b, last);", Lang::JavaScript).unwrap();
    let nested = find_all(
        &Pattern::parse("g($X)", Lang::JavaScript).unwrap(),
        &tree,
        0,
    );
    assert_eq!(
        nested.iter().map(|m| m.node.text()).collect::<Vec<_>>(),
        ["g(g(1))", "g(1)"]
    );
    let suffix = find_all(
        &Pattern::parse("f($$$X, last)", Lang::JavaScript).unwrap(),
        &tree,
        0,
    );
    assert_eq!(expand("$$$X", &suffix[0].captures).unwrap(), "a, last, b");
    let tree = Tree::parse("f(a, b) == b; f(a, b) == c;", Lang::JavaScript).unwrap();
    let repeated = find_all(
        &Pattern::parse("f($$$REST, $X) == $X", Lang::JavaScript).unwrap(),
        &tree,
        0,
    );
    assert_eq!(repeated.len(), 1);
    assert_eq!(repeated[0].captures.single("X").unwrap().node.text(), "b");
}

#[test]
fn templates_preserve_separators_and_report_unknown_names() {
    let tree = Tree::parse(
        "invoke(first, /* original */\n second); invoke();",
        Lang::JavaScript,
    )
    .unwrap();
    let matches = find_all(
        &Pattern::parse("$F($$$A)", Lang::JavaScript).unwrap(),
        &tree,
        0,
    );
    assert_eq!(matches.len(), 2);
    assert_eq!(
        expand("$F($$$A)", &matches[0].captures).unwrap(),
        matches[0].node.text()
    );
    assert_eq!(
        expand("$F($$$A)", &matches[1].captures).unwrap(),
        "invoke()"
    );
    assert_eq!(
        expand("$$ $$F $$$A", &matches[0].captures).unwrap(),
        "$ $F first, /* original */\n second"
    );
    assert_eq!(
        expand("$UNKNOWN", &matches[0].captures),
        Err(StructError::UnknownMetavar("UNKNOWN".to_owned()))
    );
    assert_eq!(
        expand("$$$UNKNOWN", &matches[0].captures),
        Err(StructError::UnknownMetavar("UNKNOWN".to_owned()))
    );
    assert_eq!(
        expand("α $x ${value}", &Captures::default()).unwrap(),
        "α $x ${value}"
    );
}

#[test]
fn seeded_environments_and_merge_enforce_text_consistency() {
    let tree = Tree::parse(
        "use_value(x); use_value(y); use_value( x );",
        Lang::JavaScript,
    )
    .unwrap();
    let pattern = Pattern::parse("use_value($A)", Lang::JavaScript).unwrap();
    let matches = find_all(&pattern, &tree, 0);
    let env = &matches[0].captures;
    assert!(match_at(&pattern, matches[0].node, env).is_some());
    assert!(match_at(&pattern, matches[1].node, env).is_none());
    assert!(env.merge(&matches[1].captures).is_none());
    assert!(env.merge(&matches[2].captures).is_some());
    assert_eq!(env.single("A").unwrap().node.text(), "x");
    let sequence = Pattern::parse("use_value($$$A)", Lang::JavaScript).unwrap();
    let sequences = find_all(&sequence, &tree, 0);
    assert!(
        sequences[0]
            .captures
            .merge(&sequences[1].captures)
            .is_none()
    );
    assert!(
        sequences[0]
            .captures
            .merge(&sequences[2].captures)
            .is_some()
    );
}

#[test]
fn statement_runs_match_in_the_middle_of_blocks_and_cover_the_last_statement() {
    for (lang, source, pattern, expected) in [
        (
            Lang::JavaScript,
            "function work() { before(); let x = first(); use_value(x); after(); }",
            "let $N = first(); use_value($N);",
            "let x = first(); use_value(x);",
        ),
        (
            Lang::Rust,
            "fn work() { before(); let x = first(); use_value(x); after(); }",
            "let $N = first(); use_value($N);",
            "let x = first(); use_value(x);",
        ),
        (
            Lang::Python,
            "def work():\n    before()\n    x = first()\n    use_value(x)\n    after()\n",
            "$N = first()\nuse_value($N)",
            "x = first()\n    use_value(x)",
        ),
        (
            Lang::Go,
            "package p\nfunc work() { before(); x := first(); use_value(x); after() }",
            "$N := first(); use_value($N)",
            "x := first(); use_value(x)",
        ),
    ] {
        let tree = Tree::parse(source, lang).unwrap();
        let pattern = Pattern::parse(pattern, lang).unwrap();
        let matches = find_all(&pattern, &tree, 0);
        assert_eq!(matches.len(), 1, "{}", lang.as_str());
        let found = &matches[0];
        assert_eq!(
            &source[found.node.byte_range().start..found.end_byte],
            expected,
            "{}",
            lang.as_str()
        );
        assert_eq!(found.captures.single("N").unwrap().node.text(), "x");
        assert!(match_at(&pattern, found.node, &Captures::default()).is_some());
    }
    let source = "let x = first(); unrelated(); use_value(x);";
    let tree = Tree::parse(source, Lang::JavaScript).unwrap();
    let pattern = Pattern::parse("let $N = first(); use_value($N);", Lang::JavaScript).unwrap();
    assert!(find_all(&pattern, &tree, 0).is_empty());
}

#[test]
fn malformed_subtrees_do_not_match_but_healthy_siblings_do() {
    let source = "function broken( {\nfoo(1);\n}\nfoo(2);";
    let tree = Tree::parse(source, Lang::JavaScript).unwrap();
    let wildcard = Pattern::parse("$X", Lang::JavaScript).unwrap();
    let matches = find_all(&wildcard, &tree, 0);
    assert!(
        matches
            .iter()
            .all(|m| !m.node.text().contains("function broken"))
    );
    let tree = Tree::parse("foo(1, ); foo(2);", Lang::Rust).unwrap();
    let call = Pattern::parse("foo($X)", Lang::Rust).unwrap();
    for found in find_all(&call, &tree, 0) {
        assert!(
            !found
                .node
                .children()
                .iter()
                .any(|child| child.kind() == "ERROR")
        );
    }
    let tree = Tree::parse("foo(1 + ); foo(2);", Lang::JavaScript).unwrap();
    let call = Pattern::parse("foo($X)", Lang::JavaScript).unwrap();
    let matches = find_all(&call, &tree, 0);
    assert_eq!(
        matches.iter().map(|m| m.node.text()).collect::<Vec<_>>(),
        ["foo(2)"]
    );
}
