//! The outline read shaper and the collapsing search shaper, through the built-in tools.

use crate::tools_common;

use std::sync::Arc;

use serde_json::json;
use teff_core::code_tool::{Collapse, Outline, collapse, outline};
use teff_core::index::CodeIndex;
use teff_core::protocol::ToolStatus;
use teff_core::tool::{Method, Tool, ToolCx, ToolOutput, ToolProvider};
use teff_core::tools::Hit;
use tools_common::*;

/// `n` functions of eight lines each (seven of code, one blank), `prefix` in their names.
fn functions(prefix: &str, n: usize) -> String {
    (0..n)
        .map(|i| {
            format!(
                "pub fn {prefix}_{i}(a: u32) -> u32 {{
    let value_b = a.wrapping_add({i}); // add
    let value_c = value_b.wrapping_mul(2); // double
    let value_d = value_c.wrapping_sub(1); // trim
    let value_e = value_d.wrapping_add(a); // mix
    let value_f = value_e / 3; // shrink
    value_f
}}

"
            )
        })
        .collect()
}

/// `functions` followed by `extra` comment lines.
fn padded(prefix: &str, n: usize, extra: usize) -> String {
    functions(prefix, n)
        + &"// pad
"
        .repeat(extra)
}

struct Setup {
    env: Env,
    index: Arc<CodeIndex>,
    read: Arc<dyn Tool>,
    search: Arc<dyn Tool>,
}

/// A project with the shapers installed on the built-in tools the way `install` does.
fn setup(files: &[(&str, String)]) -> Setup {
    let env = Env::new();
    for (path, content) in files {
        env.write(path, content);
    }
    let index = Arc::new(CodeIndex::open(env.db.clone(), env.root.clone()).unwrap());
    index.rebuild().unwrap();
    let provider = env.provider(env.no_rtk(), &[]);
    provider.read_shaper(Arc::new(Outline));
    provider.search_shaper(Arc::new(Collapse));
    let tools = provider.tools(&session_agent());
    Setup {
        env,
        index,
        read: tool(&tools, "read"),
        search: tool(&tools, "search"),
    }
}

impl Setup {
    fn cx(&self, call: &str) -> ToolCx {
        let mut cx = self.env.cx(call);
        cx.index = Some(self.index.clone());
        cx
    }

    async fn read(&self, call: &str, input: serde_json::Value) -> ToolOutput {
        run(&self.read, input, &self.cx(call)).await
    }

    async fn search(&self, call: &str, input: serde_json::Value) -> ToolOutput {
        run(&self.search, input, &self.cx(call)).await
    }
}

fn method(out: &ToolOutput) -> Option<Method> {
    out.compression.as_ref().map(|c| c.method)
}

// ----------------------------------------------------------------------------- outline

#[tokio::test]
async fn outline_then_full_then_pointer_through_the_read_tool() {
    let s = setup(&[("src/big.rs", functions("step", 30))]);
    let first = s.read("c1", json!({"path": "src/big.rs"})).await;
    assert_eq!(first.status, ToolStatus::Ok);
    assert_eq!(method(&first), Some(Method::Outline));
    let mut lines = first.content.lines();
    assert_eq!(
        lines.next().unwrap(),
        "[outline of src/big.rs, 270 lines; read again for the full text, or code show <id>]"
    );
    let second_symbol = s.index.find("step_1", 1).unwrap().remove(0);
    assert_eq!(
        lines.nth(1).unwrap(),
        format!(
            "{}  *  pub fn step_1(a: u32) -> u32  10-17",
            second_symbol.id.0
        ),
        "symbols in line order: id, export mark, signature, range"
    );
    assert_eq!(
        first.content.lines().count(),
        31,
        "a header and a line per symbol"
    );

    let second = s.read("c2", json!({"path": "src/big.rs"})).await;
    assert_eq!(method(&second), None, "the second read is the full text");
    assert!(
        second.content.starts_with("1\tpub fn step_0"),
        "{}",
        second.content
    );
    assert!(second.content.contains("269\t}"));

    let third = s.read("c3", json!({"path": "src/big.rs"})).await;
    assert_eq!(method(&third), Some(Method::Pointer));
    assert!(
        third.content.starts_with("[unchanged since call"),
        "{}",
        third.content
    );
}

#[tokio::test]
async fn a_ranged_read_is_never_an_outline() {
    let s = setup(&[("src/big.rs", functions("step", 30))]);
    let out = s
        .read(
            "c1",
            json!({"path": "src/big.rs", "start_line": 1, "end_line": 3}),
        )
        .await;
    assert_eq!(method(&out), None);
    assert_eq!(
        out.content,
        "1\tpub fn step_0(a: u32) -> u32 {\n2\t    let value_b = a.wrapping_add(0); // add\n3\t    let value_c = value_b.wrapping_mul(2); // double"
    );
}

#[tokio::test]
async fn outline_needs_an_indexed_file_of_200_lines() {
    let s = setup(&[
        ("src/short.rs", padded("step", 21, 9)),
        ("src/edge.rs", padded("edge", 21, 10)),
        ("data.txt", "plain text line\n".repeat(300)),
    ]);
    assert_eq!(
        std::fs::read_to_string(s.env.root.join("src/short.rs"))
            .unwrap()
            .lines()
            .count(),
        198
    );
    let short = s.read("c1", json!({"path": "src/short.rs"})).await;
    assert_eq!(method(&short), None, "198 lines are read whole");
    let edge = s.read("c2", json!({"path": "src/edge.rs"})).await;
    assert_eq!(
        std::fs::read_to_string(s.env.root.join("src/edge.rs"))
            .unwrap()
            .lines()
            .count(),
        199
    );
    assert_eq!(method(&edge), None, "199 lines are read whole");
    let text = s.read("c3", json!({"path": "data.txt"})).await;
    assert_eq!(
        method(&text),
        None,
        "a file the index does not know is read whole"
    );
    assert!(text.content.starts_with("1\tplain text line"));
}

#[tokio::test]
async fn outline_starts_at_exactly_200_lines() {
    let body = padded("step", 21, 11);
    assert_eq!(body.lines().count(), 200);
    let s = setup(&[("src/exact.rs", body)]);
    let out = s.read("c1", json!({"path": "src/exact.rs"})).await;
    assert_eq!(method(&out), Some(Method::Outline));
    assert!(
        out.content
            .starts_with("[outline of src/exact.rs, 200 lines;")
    );
}

#[tokio::test]
async fn outline_that_is_not_half_the_file_leaves_the_full_content() {
    // One-line functions: each outline line is longer than the source line it stands for.
    let dense: String = (0..220).map(|i| format!("fn f{i}() {{}}\n")).collect();
    let s = setup(&[("src/dense.rs", dense)]);
    assert_eq!(s.index.file_symbols("src/dense.rs").unwrap().len(), 220);
    let out = s.read("c1", json!({"path": "src/dense.rs"})).await;
    assert_eq!(method(&out), None);
    assert!(out.content.starts_with("1\tfn f0() {}"), "{}", out.content);
}

#[tokio::test]
async fn a_file_without_symbols_is_not_outlined() {
    let s = setup(&[("src/consts.rs", "// only a comment\n".repeat(250))]);
    assert!(s.index.is_indexed("src/consts.rs").unwrap());
    let out = s.read("c1", json!({"path": "src/consts.rs"})).await;
    assert_eq!(method(&out), None);
}

#[tokio::test]
async fn without_an_index_read_and_search_are_unchanged() {
    let s = setup(&[("src/big.rs", functions("step", 30))]);
    let bare = |call: &str| s.env.cx(call);
    let read = run(&s.read, json!({"path": "src/big.rs"}), &bare("c1")).await;
    assert_eq!(method(&read), None);
    assert!(read.content.starts_with("1\tpub fn step_0"));
    let search = run(&s.search, json!({"pattern": "let value_b"}), &bare("c2")).await;
    assert_eq!(method(&search), None);
    assert!(
        search.content.starts_with("src/big.rs:2:     let value_b"),
        "{}",
        search.content
    );
}

#[test]
fn outline_text_is_pure_and_in_line_order() {
    let env = Env::new();
    env.write("src/a.rs", "pub fn first() {}\nfn second() {}\n");
    let index = CodeIndex::open(env.db.clone(), env.root.clone()).unwrap();
    index.rebuild().unwrap();
    let mut symbols = index.file_symbols("src/a.rs").unwrap();
    symbols.reverse();
    let text = outline("src/a.rs", 412, &symbols);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[0],
        "[outline of src/a.rs, 412 lines; read again for the full text, or code show <id>]"
    );
    let id = |name: &str| index.find(name, 1).unwrap().remove(0).id.0;
    assert_eq!(lines[1], format!("{}  *  pub fn first()  1-1", id("first")));
    assert_eq!(
        lines[2],
        format!("{}     fn second()  2-2", id("second")),
        "an unexported symbol has a blank mark"
    );
    assert_eq!(lines.len(), 3);
}

// ----------------------------------------------------------------------------- collapse

fn hit(path: &str, line: u32, text: &str) -> Hit {
    Hit {
        path: path.into(),
        line,
        text: text.into(),
    }
}

#[tokio::test]
async fn collapse_replaces_hits_inside_symbols_with_one_line_each() {
    let s = setup(&[("src/a.rs", functions("alpha", 12))]);
    // Five `let` lines in each of 12 functions.
    let out = s.search("c1", json!({"pattern": "let value"})).await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert_eq!(method(&out), Some(Method::Collapsed), "{}", out.content);
    let lines: Vec<&str> = out.content.lines().collect();
    assert!(lines[0].starts_with("src/a.rs:2  "), "{}", lines[0]);
    assert!(
        lines[0].contains("pub fn alpha_0(a: u32) -> u32  (5 hits)"),
        "{}",
        lines[0]
    );
    let last = *lines.last().unwrap();
    assert_eq!(
        last,
        "[60 hits collapsed to 12 symbols; search again for raw lines]"
    );
}

#[tokio::test]
async fn a_repeated_search_gives_raw_lines() {
    let s = setup(&[("src/a.rs", functions("alpha", 12))]);
    let first = s.search("c1", json!({"pattern": "let value"})).await;
    assert_eq!(method(&first), Some(Method::Collapsed));
    let again = s.search("c2", json!({"pattern": "let value"})).await;
    assert_eq!(method(&again), None);
    assert!(
        again
            .content
            .starts_with("src/a.rs:2:     let value_b = a.wrapping_add(0); // add"),
        "{}",
        again.content
    );
    let other = s
        .search("c3", json!({"pattern": "let value", "max": 500}))
        .await;
    assert_eq!(
        method(&other),
        Some(Method::Collapsed),
        "a different search is a first search"
    );
}

#[tokio::test]
async fn fewer_than_five_hits_stay_raw() {
    let s = setup(&[("src/a.rs", functions("alpha", 12))]);
    let out = s
        .search(
            "c1",
            json!({"pattern": "let value_b = a.wrapping_add\\([0-3]\\)"}),
        )
        .await;
    assert_eq!(out.content.lines().count(), 4);
    assert_eq!(method(&out), None);
}

#[test]
fn collapse_needs_half_the_hits_inside_symbols() {
    let env = Env::new();
    // Lines 1-4 are comments (outside any symbol); the function spans 5-7.
    env.write(
        "src/a.rs",
        "// x\n// x\n// x\n// x\npub fn f() {\n    x();\n}\n",
    );
    let index = CodeIndex::open(env.db.clone(), env.root.clone()).unwrap();
    index.rebuild().unwrap();
    let raw =
        |lines: &[u32]| -> Vec<Hit> { lines.iter().map(|l| hit("src/a.rs", *l, "x")).collect() };

    // 4 outside + 2 inside: under half.
    assert_eq!(collapse(&raw(&[1, 2, 3, 4, 5, 6]), &index), None);
    // 3 outside + 3 inside: exactly half collapses.
    let half = collapse(&raw(&[1, 2, 3, 5, 6, 7]), &index).expect("half is enough");
    let lines: Vec<&str> = half.lines().collect();
    assert!(
        lines[0].starts_with("src/a.rs:5  ") && lines[0].ends_with("pub fn f()  (3 hits)"),
        "{}",
        lines[0]
    );
    assert_eq!(
        &lines[1..4],
        ["src/a.rs:1: x", "src/a.rs:2: x", "src/a.rs:3: x"],
        "outside hits stay raw"
    );
    assert_eq!(
        lines[4],
        "[3 hits collapsed to 1 symbols; search again for raw lines]"
    );
    // Below five hits, nothing collapses.
    assert_eq!(collapse(&raw(&[5, 6, 7, 5]), &index), None);
}

#[tokio::test]
async fn collapse_obeys_the_half_size_rule_through_the_search_tool() {
    // One short hit per symbol: the collapsed form is longer than the raw lines.
    let src: String = (0..10)
        .map(|i| format!("fn g{i}() {{\n    needle();\n}}\n"))
        .collect();
    let s = setup(&[("src/a.rs", src)]);
    let out = s.search("c1", json!({"pattern": "needle"})).await;
    assert_eq!(out.content.lines().count(), 10);
    assert_eq!(method(&out), None, "{}", out.content);
    assert!(out.content.starts_with("src/a.rs:2:     needle();"));
}
