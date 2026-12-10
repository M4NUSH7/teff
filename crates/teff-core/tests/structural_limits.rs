use std::time::{Duration, Instant};
use teff_core::{
    index::Lang,
    structural::{Pattern, StructError, Tree, find_all},
};

#[test]
fn source_size_and_result_limits() {
    assert!(matches!(
        Tree::parse(&" ".repeat(1_100_000), Lang::JavaScript),
        Err(StructError::TooLarge)
    ));
    assert!(Tree::parse(&" ".repeat(1024 * 1024), Lang::JavaScript).is_ok());
    assert!(matches!(
        Pattern::parse(&" ".repeat(1024 * 1024 + 1), Lang::JavaScript),
        Err(StructError::TooLarge)
    ));
    let tree = Tree::parse(&"f(1);\n".repeat(1100), Lang::JavaScript).unwrap();
    let pattern = Pattern::parse("f($X)", Lang::JavaScript).unwrap();
    assert_eq!(find_all(&pattern, &tree, 3).len(), 3);
    assert_eq!(find_all(&pattern, &tree, 0).len(), 1000);
    assert_eq!(find_all(&pattern, &tree, usize::MAX).len(), 1100);
}

#[test]
fn fifty_thousand_nodes_finish_within_five_seconds() {
    let source = "f(value);\n".repeat(10_000);
    let started = Instant::now();
    let tree = Tree::parse(&source, Lang::JavaScript).unwrap();
    let pattern = Pattern::parse("f($X)", Lang::JavaScript).unwrap();
    assert_eq!(find_all(&pattern, &tree, 20_000).len(), 10_000);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "elapsed: {:?}",
        started.elapsed()
    );
}

#[test]
fn expensive_statement_runs_return_partial_results_with_a_finite_budget() {
    let source = format!("start(); end();\n{}", "start();\n".repeat(30_000));
    let tree = Tree::parse(&source, Lang::JavaScript).unwrap();
    let pattern = Pattern::parse("start(); end();", Lang::JavaScript).unwrap();
    let started = Instant::now();
    let matches = find_all(&pattern, &tree, 100);
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0].node.start_line(), 1);
    assert!(started.elapsed() < Duration::from_secs(5));
}
