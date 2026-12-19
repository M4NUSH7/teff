//! Beyond calls: imports, type uses, implementations, tests and packages, each marked extracted or inferred.

use teff_core::index::parse_cache::{EXTRACTOR_VERSION, Extraction};
use teff_core::index::{Edge, EdgeKind, EdgeOrigin, Lang, edges_in};

/// Whether some edge of `rel` goes from `src` to `dst`.
fn has(edges: &[Edge], src: &str, rel: EdgeKind, dst: &str) -> bool {
    edges.iter().any(|e| e.src == src && e.rel == rel && e.dst == dst)
}

fn origin(edges: &[Edge], src: &str, rel: EdgeKind, dst: &str) -> Option<EdgeOrigin> {
    edges.iter().find(|e| e.src == src && e.rel == rel && e.dst == dst).map(|e| e.origin)
}

#[track_caller]
fn expect(edges: &[Edge], src: &str, rel: EdgeKind, dst: &str) {
    assert!(has(edges, src, rel, dst), "no {} edge {src} -> {dst} in {edges:#?}", rel.as_str());
}

#[test]
fn imports_are_edges() {
    let edges = edges_in(&[
        ("src/lib.rs", "mod auth;\nuse crate::auth::login;\nuse serde::Serialize;\n"),
        ("src/auth.rs", "pub fn login() {}\n"),
        ("web/app.ts", "import { helper } from \"./util\";\nimport React from \"react\";\n"),
        ("web/view.tsx", "import { helper } from \"./util\";\nimport { useState } from \"react\";\n"),
        ("web/util.ts", "export function helper() {}\n"),
        ("js/a.js", "import { b } from \"./b.js\";\nimport x from \"lodash\";\n"),
        ("js/b.js", "export function b() {}\n"),
        ("py/main.py", "from .tools import run\nimport numpy\n"),
        ("py/tools.py", "def run():\n    pass\n"),
        ("main.go", "package main\nimport (\n\t\"example.com/app/store\"\n\t\"github.com/pkg/errors\"\n)\n"),
        ("store/store.go", "package store\nfunc Open() {}\n"),
    ]);
    let imports = EdgeKind::Imports;
    expect(&edges, "f:src/lib.rs", imports, "f:src/auth.rs");
    expect(&edges, "f:src/lib.rs", imports, "pkg:serde");
    expect(&edges, "f:web/app.ts", imports, "f:web/util.ts");
    expect(&edges, "f:web/app.ts", imports, "pkg:react");
    expect(&edges, "f:web/view.tsx", imports, "f:web/util.ts");
    expect(&edges, "f:js/a.js", imports, "f:js/b.js");
    expect(&edges, "f:js/a.js", imports, "pkg:lodash");
    expect(&edges, "f:py/main.py", imports, "f:py/tools.py");
    expect(&edges, "f:py/main.py", imports, "pkg:numpy");
    expect(&edges, "f:main.go", imports, "f:store/store.go");
    expect(&edges, "f:main.go", imports, "pkg:github.com/pkg/errors");
}

#[test]
fn type_uses_and_implementations() {
    let edges = edges_in(&[
        ("src/types.rs", "pub struct Config;\npub trait Load {\n    fn load(&self);\n}\nimpl Load for Config {\n    fn load(&self) {}\n}\npub fn read(c: Config) {}\n"),
        ("web/shape.ts", "export interface Shape {}\nexport class Circle implements Shape {}\nexport function draw(s: Shape) {}\n"),
        ("py/model.py", "class Base:\n    pass\n\n\nclass Child(Base):\n    pass\n\n\ndef use(x: Base):\n    pass\n"),
        ("store/store.go", "package store\ntype Store struct{}\nfunc Open(s Store) {}\n"),
    ]);
    expect(&edges, "src/types.rs#Config", EdgeKind::Implements, "src/types.rs#Load");
    expect(&edges, "src/types.rs#read", EdgeKind::UsesType, "src/types.rs#Config");
    expect(&edges, "web/shape.ts#Circle", EdgeKind::Implements, "web/shape.ts#Shape");
    expect(&edges, "web/shape.ts#draw", EdgeKind::UsesType, "web/shape.ts#Shape");
    expect(&edges, "py/model.py#Child", EdgeKind::Implements, "py/model.py#Base");
    expect(&edges, "py/model.py#use", EdgeKind::UsesType, "py/model.py#Base");
    expect(&edges, "store/store.go#Open", EdgeKind::UsesType, "store/store.go#Store");
}

#[test]
fn tests_point_at_what_they_exercise() {
    let edges = edges_in(&[
        (
            "src/parse.rs",
            "pub fn parse_header() {}\npub fn other() {}\n#[test]\nfn calls_it() {\n    other();\n}\n#[test]\nfn test_parse_header() {}\n#[tokio::test]\nasync fn drives() {\n    parse_header();\n}\n",
        ),
        ("py/load.py", "def load():\n    pass\n\n\ndef test_load():\n    pass\n\n\nclass TestThing:\n    def test_other(self):\n        load()\n"),
        ("s/store.go", "package s\nfunc Save() {}\n"),
        ("s/store_test.go", "package s\nimport \"testing\"\nfunc TestSave(t *testing.T) {\n\tSave()\n}\n"),
        ("web/sum.ts", "export function add() {}\nexport function sub() {}\n"),
        ("web/sum.test.ts", "import { add, sub } from \"./sum\";\ntest(\"adds\", () => {\n  add();\n});\ndescribe(\"math\", () => {\n  it(\"subtracts\", () => {\n    sub();\n  });\n});\n"),
    ]);
    let tests = EdgeKind::Tests;
    expect(&edges, "src/parse.rs#calls_it", tests, "src/parse.rs#other");
    expect(&edges, "src/parse.rs#test_parse_header", tests, "src/parse.rs#parse_header");
    expect(&edges, "src/parse.rs#drives", tests, "src/parse.rs#parse_header");
    expect(&edges, "py/load.py#test_load", tests, "py/load.py#load");
    expect(&edges, "py/load.py#TestThing.test_other", tests, "py/load.py#load");
    expect(&edges, "s/store_test.go#TestSave", tests, "s/store.go#Save");
    for target in ["web/sum.ts#add", "web/sum.ts#sub"] {
        assert!(
            edges.iter().any(|e| e.rel == tests && e.dst == target && e.src.contains("web/sum.test.ts")),
            "no test block of web/sum.test.ts reaches {target}: {edges:#?}"
        );
    }
}

#[test]
fn extracted_or_inferred() {
    let edges = edges_in(&[
        ("src/auth.rs", "pub fn login() {}\npub fn lonely() {}\n"),
        (
            "src/main.rs",
            "use crate::auth::login;\nfn local() {}\nfn run() {\n    local();\n    login();\n}\nfn far() {\n    crate::auth::login();\n}\nfn guess() {\n    lonely();\n}\n#[test]\nfn test_guess() {}\n",
        ),
    ]);
    let calls = EdgeKind::Calls;
    let extracted = Some(EdgeOrigin::Extracted);
    let inferred = Some(EdgeOrigin::Inferred);
    assert_eq!(origin(&edges, "src/main.rs#run", calls, "src/main.rs#local"), extracted, "the same file");
    assert_eq!(origin(&edges, "src/main.rs#run", calls, "src/auth.rs#login"), extracted, "an explicit import");
    assert_eq!(origin(&edges, "src/main.rs#far", calls, "src/auth.rs#login"), extracted, "a full path");
    assert_eq!(origin(&edges, "src/main.rs#guess", calls, "src/auth.rs#lonely"), inferred, "the only export of that name");
    assert_eq!(origin(&edges, "src/main.rs#test_guess", EdgeKind::Tests, "src/main.rs#guess"), inferred, "linked by name only");
}

#[test]
fn two_candidates_give_no_edge() {
    let edges = edges_in(&[
        ("src/a.rs", "pub fn dup() {}\n"),
        ("src/b.rs", "pub fn dup() {}\n"),
        ("src/d.rs", "pub fn one() {}\n"),
        ("src/c.rs", "fn run() {\n    dup();\n    one();\n}\n"),
    ]);
    assert!(!edges.iter().any(|e| e.rel != EdgeKind::Contains && e.dst.ends_with("#dup")), "two candidates: {edges:#?}");
    assert_eq!(origin(&edges, "src/c.rs#run", EdgeKind::Calls, "src/d.rs#one"), Some(EdgeOrigin::Inferred), "one candidate is taken");
}

#[test]
fn packages_are_named() {
    let edges = edges_in(&[
        ("src/lib.rs", "use std::fmt;\nuse serde::Serialize;\n"),
        ("web/app.ts", "import React from \"react\";\n"),
        ("py/main.py", "import numpy\n"),
        ("main.go", "package main\nimport \"github.com/pkg/errors\"\n"),
    ]);
    let imports = EdgeKind::Imports;
    expect(&edges, "f:src/lib.rs", imports, "pkg:serde");
    expect(&edges, "f:web/app.ts", imports, "pkg:react");
    expect(&edges, "f:py/main.py", imports, "pkg:numpy");
    expect(&edges, "f:main.go", imports, "pkg:github.com/pkg/errors");
    assert!(!edges.iter().any(|e| e.dst == "pkg:std"), "the standard library is no package: {edges:#?}");
}

#[test]
fn body_hash_changes_with_the_body_only() {
    let hashes = |source: &str| Extraction::of(source, Lang::Rust).body_hashes();
    let plain = hashes("pub fn add() -> u32 {\n    1\n}\n");
    assert_eq!(plain.len(), 1);
    assert!(!plain[0].1.is_empty());
    assert_eq!(plain, hashes("// a comment above\npub fn add() -> u32 {\n    1\n}\n"), "a comment above the symbol");
    assert_ne!(plain, hashes("pub fn add() -> u32 {\n    2\n}\n"), "a changed line inside");
}

#[test]
fn old_cached_facts_are_not_reused() {
    let version = std::hint::black_box(EXTRACTOR_VERSION);
    assert!(version >= 2, "the facts carry more now, so the version rises: {version}");
}
