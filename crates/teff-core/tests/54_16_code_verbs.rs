//! `code` answers paths, effects, cards, topics and hubs from the graph rows of the session's view.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use teff_core::code_tool::CodeTools;
use teff_core::index::CodeIndex;
use teff_core::tokens;
use teff_core::tool::{Tool, ToolProvider};
use teff_store::{Db, StoreKind, StorePaths};
use tools_common::{Env, run, session_agent};

/// The 8 character symbol id of `n`.
fn sid(n: u64) -> String {
    let alphabet = b"abcdefghijklmnopqrstuvwxyz234567";
    (0..8).rev().map(|i| alphabet[((n >> (5 * i)) & 31) as usize] as char).collect()
}

struct Graph {
    env: Env,
    index: Arc<CodeIndex>,
    code: Arc<Db>,
    tool: Arc<dyn Tool>,
}

/// One symbol row: its number, file, name and kind.
#[derive(Clone)]
struct Sym {
    n: u64,
    file: String,
    name: String,
    kind: &'static str,
}

fn sym(n: u64, file: &str, name: &str) -> Sym {
    Sym { n, file: file.to_string(), name: name.to_string(), kind: "function" }
}

fn graph() -> Graph {
    let env = Env::new();
    let code = Arc::new(Db::open_as(&StorePaths::at(&env.folder).code_db(), StoreKind::Code).unwrap());
    let index = Arc::new(CodeIndex::open(code.clone(), env.root.clone()).unwrap());
    let tool = CodeTools::new(Some(Arc::new(env.provider(env.no_rtk(), &[])))).tools(&session_agent()).remove(0);
    Graph { env, index, code, tool }
}

/// An edge as `(src, rel, dst, origin)`.
type Row = (String, &'static str, String, &'static str);

fn edge(src: &str, rel: &'static str, dst: &str) -> Row {
    (src.to_string(), rel, dst.to_string(), "extracted")
}

fn calls(src: u64, dst: u64) -> Row {
    edge(&sid(src), "calls", &sid(dst))
}

impl Graph {
    /// Writes the rows of one view.
    fn put_in(&self, view: i64, symbols: &[Sym], edges: Vec<Row>) {
        let symbols = symbols.to_vec();
        self.code
            .write(move |tx| {
                for s in &symbols {
                    tx.execute("INSERT OR IGNORE INTO index_files (view, path, lang) VALUES (?1, ?2, 'rust')", (view, &s.file))?;
                    let reversed: String = s.name.to_ascii_lowercase().chars().rev().collect();
                    tx.execute(
                        "INSERT INTO symbols (view, id, file, name, qualified, kind, signature, start_line, end_line, exported, name_lc, qual_rev)
                         VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, 1, 3, 1, ?7, ?8)",
                        (view, sid(s.n), &s.file, &s.name, s.kind, format!("pub fn {}()", s.name), s.name.to_ascii_lowercase(), reversed),
                    )?;
                }
                for (src, rel, dst, origin) in &edges {
                    tx.execute("INSERT INTO edges (view, caller, rel, callee, origin) VALUES (?1, ?2, ?3, ?4, ?5)", (view, src, rel, dst, origin))?;
                }
                Ok(())
            })
            .unwrap();
    }

    fn put(&self, symbols: &[Sym], edges: Vec<Row>) {
        self.put_in(self.index.view(), symbols, edges);
    }

    fn sql(&self, text: String) {
        self.code.write(move |tx| Ok(tx.execute_batch(&text)?)).unwrap();
    }

    /// Stamps `path` as indexed at its file's time and size, so the tool's touch keeps these rows.
    fn settle(&self, path: &str) {
        let meta = std::fs::metadata(self.env.root.join(path)).unwrap();
        let ns = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as i64;
        let at = ns / 1_000_000 + 10_000;
        self.sql(format!("UPDATE index_files SET mtime = {ns}, size = {}, dirty = 0, indexed_at = {at} WHERE path = '{path}'", meta.len()));
    }

    async fn ask(&self, input: Value) -> String {
        let mut cx = self.env.cx("c1");
        cx.index = Some(self.index.clone());
        run(&self.tool, input, &cx).await.content
    }

    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.env.root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// Commits `path` in the project and records that commit in the history tables.
    fn change(&self, path: &str, text: &str, subject: &str, at: i64) -> String {
        self.env.write(path, text);
        self.git(&["add", path]);
        self.git(&["commit", "-q", "-m", subject]);
        let sha = self.git(&["rev-parse", "HEAD"]);
        self.sql(format!(
            "INSERT INTO h_commits (sha, at, subject, files) VALUES ('{sha}', {at}, '{subject}', 1);
             INSERT INTO h_files (sha, path, kind, added, removed) VALUES ('{sha}', '{path}', 'modified', 1, 1)"
        ));
        sha
    }
}

fn at(text: &str, needle: &str) -> usize {
    text.find(needle).unwrap_or_else(|| panic!("`{needle}` is missing from:\n{text}"))
}

#[tokio::test]
async fn path_is_the_shortest_chain() {
    let g = graph();
    let symbols = [
        sym(1, "src/a.rs", "alpha_step"),
        sym(2, "src/b.rs", "beta_step"),
        sym(3, "src/c.rs", "gamma_step"),
        sym(4, "src/d.rs", "delta_step"),
        sym(5, "src/e.rs", "echo_step"),
    ];
    let mut inferred = edge(&sid(5), "implements", &sid(4));
    inferred.3 = "inferred";
    g.put(&symbols, vec![calls(1, 2), calls(2, 3), calls(3, 4), edge(&sid(1), "uses-type", &sid(5)), inferred]);
    let out = g.ask(json!({"op": "path", "id": sid(1), "to": sid(4)})).await;
    assert!(at(&out, "alpha_step") < at(&out, "echo_step"), "{out}");
    assert!(at(&out, "echo_step") < at(&out, "delta_step"), "{out}");
    for word in ["uses-type", "implements", "extracted", "inferred"] {
        at(&out, word);
    }
    assert!(!out.contains("beta_step") && !out.contains("gamma_step"), "the longer way is not shown:\n{out}");
}

#[tokio::test]
async fn no_path_says_so() {
    let g = graph();
    let symbols = [sym(1, "src/a.rs", "left_end"), sym(2, "src/b.rs", "right_end"), sym(3, "src/c.rs", "shared_step"), sym(4, "src/d.rs", "island_one")];
    g.put(&symbols, vec![calls(1, 3), calls(2, 3)]);
    let near = g.ask(json!({"op": "path", "id": sid(1), "to": sid(2)})).await;
    at(&near, "no path within 8 steps");
    at(&near, "shared_step");
    let far = g.ask(json!({"op": "path", "id": "left_end", "to": "island_one"})).await;
    at(&far, "no path within 8 steps");
    assert!(!far.contains("shared_step"), "{far}");
}

#[tokio::test]
async fn affected_lists_callers_then_tests() {
    let g = graph();
    let mut symbols = vec![sym(1, "src/target.rs", "the_target"), sym(20, "tests/flow.rs", "check_flow")];
    let names = ["near_one", "near_two", "near_three", "near_four", "far_five"];
    symbols.extend(names.iter().zip(2..).map(|(name, n)| sym(n, "src/callers.rs", name)));
    let mut edges: Vec<Row> = (2..=6).map(|n| calls(n, n - 1)).collect();
    edges.push(edge(&sid(20), "tests", &sid(3)));
    g.put(&symbols, edges);
    let out = g.ask(json!({"op": "affected", "id": sid(1)})).await;
    assert!(at(&out, "near_one") < at(&out, "near_two"), "nearest first:\n{out}");
    assert!(at(&out, "near_four") < at(&out, "tests to run"), "{out}");
    assert!(at(&out, "tests to run") < at(&out, "check_flow"), "{out}");
    at(&out, "tests/flow.rs");
    assert!(!out.contains("far_five"), "distance 5 is past the walk:\n{out}");
}

#[tokio::test]
async fn affected_is_capped_and_counted() {
    let g = graph();
    let mut symbols = vec![sym(1, "src/target.rs", "the_target")];
    symbols.extend((0..400).map(|i| sym(100 + i, "src/callers.rs", &format!("direct_{i:03}"))));
    symbols.extend((0..400).map(|i| sym(1_000 + i, "src/outer.rs", &format!("second_{i:03}"))));
    // 400 edges into the target and 19,600 into those callers: 20,000 in all.
    let mut edges: Vec<Row> = (0..400).map(|i| calls(100 + i, 1)).collect();
    for i in 0..400 {
        edges.extend((0..49).map(|j| calls(1_000 + i, 100 + (i + j) % 400)));
    }
    g.put(&symbols, edges);
    let id = sid(1);
    g.ask(json!({"op": "affected", "id": id.clone()})).await;
    let mut best = Duration::MAX;
    let mut out = String::new();
    for _ in 0..3 {
        let started = Instant::now();
        out = g.ask(json!({"op": "affected", "id": id.clone()})).await;
        best = best.min(started.elapsed());
    }
    let listed = out.lines().filter(|l| l.contains("direct_") || l.contains("second_")).count();
    assert_eq!(listed, 60, "{out}");
    at(&out, "740");
    assert!(best <= Duration::from_millis(200), "20,000 edges took {best:?}");
}

#[tokio::test]
async fn explain_card() {
    let g = graph();
    g.git(&["init", "-q", "-b", "main"]);
    let sha = g.change("src/x.rs", "pub fn explain_me() {}\n", "teach the card", 1_700_000_000_000);
    g.sql(format!("INSERT INTO h_symbols (sha, path, qualified, kind, change) VALUES ('{sha}', 'src/x.rs', 'explain_me', 'function', 'changed')"));
    let mut symbols = vec![sym(1, "src/x.rs", "explain_me"), sym(2, "src/y.rs", "caller_of_x"), sym(3, "tests/x.rs", "check_x")];
    symbols.push(Sym { kind: "struct", ..sym(4, "src/config.rs", "Settings") });
    symbols.extend((0..7).map(|i| sym(10 + i, "src/z.rs", &format!("callee_{i}"))));
    let mut edges: Vec<Row> = (0..7).map(|i| calls(1, 10 + i)).collect();
    edges.extend([calls(2, 1), edge(&sid(3), "tests", &sid(1)), edge(&sid(1), "uses-type", &sid(4)), edge(&sid(1), "tagged", "tag:store")]);
    g.put(&symbols, edges);
    g.settle("src/x.rs");
    let out = g.ask(json!({"op": "explain", "id": sid(1)})).await;
    for part in [sid(1).as_str(), "pub fn explain_me()", "src/x.rs", "caller_of_x", "Settings", "check_x", "tag:store", "teach the card"] {
        at(&out, part);
    }
    let shown = (0..7).filter(|i| out.contains(&format!("callee_{i}"))).count();
    assert_eq!(shown, 5, "five callees, then a count:\n{out}");
    assert!(out.contains("+2") || out.contains("2 more"), "{out}");
}

#[tokio::test]
async fn file_card() {
    let g = graph();
    g.git(&["init", "-q", "-b", "main"]);
    for (n, subject) in ["change one", "change two", "change three", "change four"].iter().enumerate() {
        let body = format!("pub fn zzz_public() {{ /* {n} */ }}\n");
        g.change("src/card.rs", &body, subject, 1_700_000_000_000 + n as i64 * 60_000);
    }
    let symbols = [sym(1, "src/card.rs", "aaa_hidden"), sym(2, "src/card.rs", "zzz_public"), sym(3, "tests/card.rs", "check_card")];
    let mut together = edge("f:src/card.rs", "changes-with", "f:src/pair.rs");
    together.3 = "inferred";
    let view = g.index.view();
    g.put(
        &symbols,
        vec![
            edge("f:src/card.rs", "imports", "f:src/dep.rs"),
            edge("f:src/card.rs", "imports", "pkg:serde"),
            edge("f:src/user.rs", "imports", "f:src/card.rs"),
            edge(&sid(3), "tests", &sid(2)),
            edge("f:src/card.rs", "tagged", "tag:store"),
            together,
        ],
    );
    g.sql(format!(
        "UPDATE symbols SET exported = 0 WHERE name = 'aaa_hidden';
         INSERT INTO tags (view, path, line, tag) VALUES ({view}, 'src/card.rs', 1, 'store')"
    ));
    g.settle("src/card.rs");
    let out = g.ask(json!({"op": "file", "path": "src/card.rs"})).await;
    assert!(at(&out, "zzz_public") < at(&out, "aaa_hidden"), "exported first:\n{out}");
    for part in ["src/dep.rs", "serde", "src/user.rs", "check_card", "store", "change four", "change three", "change two", "src/pair.rs"] {
        at(&out, part);
    }
    assert!(!out.contains("change one"), "three latest changes:\n{out}");
}

#[tokio::test]
async fn query_respects_the_budget() {
    let g = graph();
    let symbols: Vec<Sym> = (0..200).map(|i| sym(100 + i, "src/store.rs", &format!("store_item_{i:03}"))).collect();
    let edges: Vec<Row> = (1..200).map(|i| calls(100 + i, 100 + i - 1)).collect();
    g.put(&symbols, edges);
    let mut sizes = Vec::new();
    for (asked, limit) in [(Some(300), 300), (None, 600), (Some(8000), 2000)] {
        let mut input = json!({"op": "query", "query": "store"});
        if let Some(n) = asked {
            input["budget"] = json!(n);
        }
        let out = g.ask(input).await;
        assert!(tokens::count(&out) <= limit, "{} tokens over {limit}", tokens::count(&out));
        at(&out, "store_item_");
        let last = out.lines().last().unwrap_or_default();
        assert!(last.contains("left out") && last.chars().any(|c| c.is_ascii_digit()), "{last}");
        sizes.push(tokens::count(&out));
    }
    assert!(sizes[0] < sizes[1] && sizes[1] < sizes[2], "{sizes:?}");
}

#[tokio::test]
async fn hubs_by_direction() {
    let g = graph();
    let mut symbols = vec![sym(1, "src/h.rs", "sink_hub"), sym(2, "src/h.rs", "source_hub"), sym(3, "src/h.rs", "middle_hub")];
    symbols.extend((0..20).map(|i| sym(100 + i, "src/leaf.rs", &format!("leaf_{i:02}"))));
    // sink_hub: 6 in. source_hub: 5 out. middle_hub: 4 in and 4 out.
    let mut edges: Vec<Row> = (0..6).map(|i| calls(100 + i, 1)).collect();
    edges.extend((6..11).map(|i| calls(2, 100 + i)));
    edges.extend((11..15).map(|i| calls(100 + i, 3)));
    edges.extend((15..19).map(|i| calls(3, 100 + i)));
    g.put(&symbols, edges);
    for (by, first) in [(Some("in"), "sink_hub"), (Some("out"), "source_hub"), (None, "middle_hub")] {
        let mut input = json!({"op": "hubs"});
        if let Some(by) = by {
            input["by"] = json!(by);
        }
        let out = g.ask(input).await;
        let top = out.lines().find(|l| l.contains("_hub")).unwrap_or_default().to_string();
        assert!(top.contains(first), "by {by:?}:\n{out}");
    }
}

#[tokio::test]
async fn a_plain_name_with_two_matches_asks() {
    let g = graph();
    g.put(&[sym(1, "src/a.rs", "twin"), sym(2, "src/b.rs", "twin")], vec![]);
    let out = g.ask(json!({"op": "explain", "id": "twin"})).await;
    at(&out, &sid(1));
    at(&out, &sid(2));
}

#[tokio::test]
async fn only_the_sessions_view() {
    let g = graph();
    let here = [sym(1, "src/a.rs", "shared_target"), sym(2, "src/b.rs", "real_caller")];
    g.put(&here, vec![calls(2, 1)]);
    let there = [sym(11, "src/a.rs", "shared_target"), sym(12, "src/ghost.rs", "ghost_caller")];
    g.put_in(g.index.view() + 1, &there, vec![calls(12, 11), calls(12, 1)]);
    for input in [
        json!({"op": "affected", "id": sid(1)}),
        json!({"op": "explain", "id": "shared_target"}),
        json!({"op": "query", "query": "caller"}),
        json!({"op": "hubs", "by": "out"}),
    ] {
        let out = g.ask(input.clone()).await;
        at(&out, "real_caller");
        assert!(!out.contains("ghost"), "{input}: a row of another view:\n{out}");
    }
}
