//! `search`: ignore rules, limits, the cap, filters and shapers.

use crate::tools_common;

use std::sync::{Arc, Mutex};

use serde_json::json;
use teff_core::protocol::ToolStatus;
use teff_core::tool::{Method, ToolCx, ToolProvider};
use teff_core::tools::{Hit, SearchFilter, SearchShaper};
use tools_common::*;

fn project(env: &Env) {
    env.write("src/a.rs", "fn alpha() {}\nfn Beta() {}\n// alpha again\n");
    env.write("src/b.txt", "alpha in text\n");
    env.write("docs/c.md", "alpha doc\n");
    env.write("secret.log", "alpha ignored\n");
    env.write(".gitignore", "*.log\n");
    env.write("node_modules/x/index.js", "alpha vendored\n");
}

#[tokio::test]
async fn tools_search_follows_the_index_ignore_rules() {
    let env = Env::new();
    project(&env);
    let search = tool(&session_tools(&env), "search");
    let out = run(&search, json!({"pattern": "alpha"}), &env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert_eq!(
        out.content,
        "docs/c.md:1: alpha doc\nsrc/a.rs:1: fn alpha() {}\nsrc/a.rs:3: // alpha again\nsrc/b.txt:1: alpha in text"
    );
}

#[tokio::test]
async fn tools_search_path_and_glob_limit_the_files() {
    let env = Env::new();
    project(&env);
    let search = tool(&session_tools(&env), "search");

    let by_path = run(&search, json!({"pattern": "alpha", "path": "src"}), &env.cx("c1")).await;
    assert_eq!(
        by_path.content,
        "src/a.rs:1: fn alpha() {}\nsrc/a.rs:3: // alpha again\nsrc/b.txt:1: alpha in text"
    );
    let by_glob = run(&search, json!({"pattern": "alpha", "glob": "*.md"}), &env.cx("c2")).await;
    assert_eq!(by_glob.content, "docs/c.md:1: alpha doc");
    let both = run(&search, json!({"pattern": "alpha", "path": "src", "glob": "*.txt"}), &env.cx("c3")).await;
    assert_eq!(both.content, "src/b.txt:1: alpha in text");
    let file = run(&search, json!({"pattern": "alpha", "path": "src/b.txt"}), &env.cx("c4")).await;
    assert_eq!(file.content, "src/b.txt:1: alpha in text");
    let none = run(&search, json!({"pattern": "zzz"}), &env.cx("c5")).await;
    assert_eq!(none.content, "no matches");
}

#[tokio::test]
async fn tools_search_hits_are_cut_to_the_agent_read_globs() {
    use teff_core::agents::{Access, Network};
    let env = Env::new();
    project(&env);
    env.write("src/secret/keys.rs", "alpha key\n");
    let search = tool(&session_tools(&env), "search");
    let with = |call: &str, read: &[&str]| {
        let mut cx = env.cx(call);
        let a = Access { tools: vec!["*".into()], read: read.iter().map(|s| s.to_string()).collect(), write: vec!["**".into()], exec: vec!["*".into()], network: Network::Hosts(vec!["*".into()]), mcp: Vec::new() };
        cx.access = Some(Arc::new(a));
        cx
    };
    let flat = run(&search, json!({"pattern": "alpha", "path": "src"}), &with("c1", &["src/*"])).await;
    assert_eq!(flat.content, "src/a.rs:1: fn alpha() {}\nsrc/a.rs:3: // alpha again\nsrc/b.txt:1: alpha in text", "src/secret/keys.rs is not under src/*");
    let rs = run(&search, json!({"pattern": "alpha"}), &with("c2", &["**/*.rs"])).await;
    assert_eq!(rs.content, "src/a.rs:1: fn alpha() {}\nsrc/a.rs:3: // alpha again\nsrc/secret/keys.rs:1: alpha key");
}

#[tokio::test]
async fn tools_search_literal_and_ignore_case() {
    let env = Env::new();
    env.write("a.txt", "price (usd)\nPRICE x\nprice+\n");
    let search = tool(&session_tools(&env), "search");

    // As a regex `(usd)` matches "usd"; as plain text it needs the parentheses.
    let re = run(&search, json!({"pattern": "(usd)"}), &env.cx("c1")).await;
    assert_eq!(re.content, "a.txt:1: price (usd)");
    let lit = run(&search, json!({"pattern": "price+", "literal": true}), &env.cx("c2")).await;
    assert_eq!(lit.content, "a.txt:3: price+");
    let case = run(&search, json!({"pattern": "price", "ignore_case": true}), &env.cx("c3")).await;
    assert_eq!(case.content.lines().count(), 3);
    let exact = run(&search, json!({"pattern": "price"}), &env.cx("c4")).await;
    assert_eq!(exact.content.lines().count(), 2);
    let bad = run(&search, json!({"pattern": "(unclosed"}), &env.cx("c5")).await;
    assert_eq!(bad.status, ToolStatus::Failed);
}

#[tokio::test]
async fn tools_search_caps_hits_and_says_how_many_are_hidden() {
    let env = Env::new();
    env.write("many.txt", &"hit\n".repeat(30));
    let search = tool(&session_tools(&env), "search");
    let out = run(&search, json!({"pattern": "hit", "max": 10}), &env.cx("c1")).await;
    let body: Vec<&str> = out.content.lines().collect();
    assert_eq!(body.len(), 11);
    assert_eq!(body[9], "many.txt:10: hit");
    assert_eq!(body[10], "[20 more hits not shown]");

    // The default is 100 and the ceiling 500.
    env.write("huge.txt", &"hit\n".repeat(600));
    let def = run(&search, json!({"pattern": "hit", "path": "huge.txt"}), &env.cx("c2")).await;
    assert!(def.content.ends_with("[500 more hits not shown]"), "{}", def.content.lines().last().unwrap());
    let top = run(&search, json!({"pattern": "hit", "path": "huge.txt", "max": 9999}), &env.cx("c3")).await;
    assert!(top.content.ends_with("[100 more hits not shown]"));
}

#[tokio::test]
async fn tools_search_cuts_long_lines_and_skips_binary_files() {
    let env = Env::new();
    env.write("long.txt", &format!("needle {}\n", "x".repeat(500)));
    std::fs::write(env.root.join("bin.dat"), b"needle\0binary").unwrap();
    let search = tool(&session_tools(&env), "search");
    let out = run(&search, json!({"pattern": "needle"}), &env.cx("c1")).await;
    assert_eq!(out.content.lines().count(), 1);
    let line = out.content.lines().next().unwrap();
    assert!(line.starts_with("long.txt:1: needle xxx"));
    assert_eq!(line.chars().count(), "long.txt:1: ".len() + 300 + 1, "300 characters and a cut mark");
}

struct SotFilter;

impl SearchFilter for SotFilter {
    #[allow(clippy::type_complexity)]
    fn take(&self, pattern: &str) -> Option<(String, Arc<dyn Fn(&str) -> bool + Send + Sync>)> {
        let rest = pattern.strip_prefix("sot:")?;
        let (category, query) = rest.split_once(' ').unwrap_or((rest, "."));
        let dir = format!("{}/", category.to_lowercase());
        Some((query.to_string(), Arc::new(move |path: &str| path.starts_with(&dir))))
    }
}

#[tokio::test]
async fn tools_search_filter_takes_its_prefix() {
    let env = Env::new();
    project(&env);
    let provider = env.provider(env.no_rtk(), &[]);
    provider.search_filter(Arc::new(SotFilter));
    let search = tool(&provider.tools(&session_agent()), "search");

    let out = run(&search, json!({"pattern": "sot:SRC alpha"}), &env.cx("c1")).await;
    assert_eq!(
        out.content,
        "src/a.rs:1: fn alpha() {}\nsrc/a.rs:3: // alpha again\nsrc/b.txt:1: alpha in text"
    );
    // A pattern that is not the filter's is searched as written.
    let plain = run(&search, json!({"pattern": "alpha doc"}), &env.cx("c2")).await;
    assert_eq!(plain.content, "docs/c.md:1: alpha doc");
}

#[derive(Default)]
struct Collapse {
    seen: Mutex<Vec<(usize, u32)>>,
    result: Mutex<Option<String>>,
}

impl SearchShaper for Collapse {
    fn shape(&self, hits: &[Hit], nth: u32, _cx: &ToolCx) -> Option<String> {
        self.seen.lock().unwrap().push((hits.len(), nth));
        self.result.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn tools_search_shaper_gets_the_hits_and_the_repeat_count() {
    let env = Env::new();
    env.write("many.txt", &"some fairly long line of text to hit\n".repeat(40));
    let provider = env.provider(env.no_rtk(), &[]);
    let shaper = Arc::new(Collapse::default());
    *shaper.result.lock().unwrap() = Some("many.txt: 40 hits".into());
    provider.search_shaper(shaper.clone());
    let search = tool(&provider.tools(&session_agent()), "search");
    let input = json!({"pattern": "hit", "max": 40});

    let first = run(&search, input.clone(), &env.cx("c1")).await;
    assert_eq!(first.content, "many.txt: 40 hits");
    let c = first.compression.unwrap();
    assert_eq!(c.method, Method::Collapsed);
    assert!(c.bytes_before > c.bytes_after * 2);
    assert_eq!(c.bytes_after as usize, first.content.len());
    run(&search, input, &env.cx("c2")).await;
    // A different input starts its own count.
    run(&search, json!({"pattern": "hit", "max": 39}), &env.cx("c3")).await;
    assert_eq!(*shaper.seen.lock().unwrap(), [(40, 1), (40, 2), (39, 1)]);
}

#[tokio::test]
async fn tools_search_shaper_must_save_half_and_may_not_panic() {
    let env = Env::new();
    env.write("a.txt", "needle\nneedle\n");
    let provider = env.provider(env.no_rtk(), &[]);
    let shaper = Arc::new(Collapse::default());
    // The rendered text is 30 bytes; 20 is more than half.
    *shaper.result.lock().unwrap() = Some("x".repeat(20));
    provider.search_shaper(shaper);
    let search = tool(&provider.tools(&session_agent()), "search");
    let out = run(&search, json!({"pattern": "needle"}), &env.cx("c1")).await;
    assert_eq!(out.content, "a.txt:1: needle\na.txt:2: needle");
    assert!(out.compression.is_none());

    struct Panics;
    impl SearchShaper for Panics {
        fn shape(&self, _: &[Hit], _: u32, _: &ToolCx) -> Option<String> {
            panic!("shaper bug")
        }
    }
    provider.search_shaper(Arc::new(Panics));
    let search = tool(&provider.tools(&session_agent()), "search");
    let out = run(&search, json!({"pattern": "needle"}), &env.cx("c2")).await;
    assert_eq!(out.content, "a.txt:1: needle\na.txt:2: needle");
}

#[test]
fn tools_search_action_is_one_search_of_the_root() {
    let env = Env::new();
    let search = tool(&session_tools(&env), "search");
    let a = search.actions(&json!({"pattern": "x"}), &env.cx("c1")).unwrap();
    assert_eq!((a.len(), a[0].kind), (1, teff_core::tool::ActionKind::Search));
    assert_eq!(a[0].paths, std::slice::from_ref(&env.root));
    let a = search.actions(&json!({"pattern": "x", "path": "src"}), &env.cx("c1")).unwrap();
    assert_eq!(a[0].paths, [env.root.join("src")]);
    assert!(search.actions(&json!({"pattern": ""}), &env.cx("c1")).is_err());
}
