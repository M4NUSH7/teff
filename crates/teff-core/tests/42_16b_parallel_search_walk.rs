//! The search tool on several threads gives the results of the sequential walk, in the same order.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::config::{Config, HarnessCell, Instructions, Settings, TrustState, Workflow};
use teff_core::protocol::{CallId, Role, SessionId, ToolStatus};
use teff_core::tool::{AgentInfo, Tool, ToolCx, ToolOutput, ToolProvider};
use teff_core::tools::BuiltinTools;
use teff_store::Db;
use tempfile::TempDir;
use tokio::sync::watch;

/// The size above which the walk skips a file.
const MAX_FILE: usize = 10 * 1024 * 1024;

struct Env {
    _tmp: TempDir,
    root: PathBuf,
    folder: PathBuf,
    home: PathBuf,
    db: Arc<Db>,
    cancel: watch::Sender<bool>,
}

impl Env {
    fn new() -> Env {
        let tmp = tempfile::tempdir().unwrap();
        let base = teff_store::project::canonical(tmp.path()).unwrap();
        let (root, folder, home) = (base.join("proj"), base.join("library").join("proj-x"), base.join("teff-home"));
        for dir in [&root, &folder, &home] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let db = Arc::new(Db::open(&folder.join("teff.db")).unwrap());
        let (cancel, _) = watch::channel(false);
        Env { _tmp: tmp, root, folder, home, db, cancel }
    }

    fn write(&self, rel: &str, content: &[u8]) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn cx(&self, call: &str) -> ToolCx {
        let settings = Settings {
            config: Config::default(),
            workflow: Workflow::default(),
            instructions: Instructions::default(),
            trust: TrustState::NotNeeded,
            warnings: Vec::new(),
        };
        ToolCx {
            session: SessionId("s1".into()),
            turn: 1,
            call: CallId(call.into()),
            role: Role::Orchestrator,
            agent: None,
            root: self.root.clone(),
            folder: self.folder.clone(),
            db: self.db.clone(),
            settings: Arc::new(settings),
            index: None,
            write_set: None,
            cancel: self.cancel.subscribe(),
            harness: HarnessCell::default(),
            access: None,
            jobs: None,
        }
    }

    fn search(&self) -> Arc<dyn Tool> {
        let provider = BuiltinTools::new(self.home.clone(), self.home.join("no-such-rtk"), Vec::new());
        let agent = AgentInfo { role: Role::Orchestrator, depth: 0, writes: true, mcp: Vec::new(), skills: None };
        provider.tools(&agent).into_iter().find(|t| t.def().name == "search").expect("a search tool")
    }

    async fn run(&self, input: Value) -> ToolOutput {
        let tool = self.search();
        let cx = self.cx("c1");
        tool.actions(&input, &cx).expect("actions");
        tool.call(input, &cx).await
    }
}

/// `files` files in 7 folders, each with two lines that match `needle`.
fn tree(env: &Env, files: usize) {
    for i in 0..files {
        let text = format!("alpha {i}\nneedle one {i}\nplain\nneedle two {i}\n");
        env.write(&format!("dir{}/f{i:03}.txt", i % 7), text.as_bytes());
    }
}

/// What the sequential walk gives: the files in path order, each file's matching lines in order.
fn reference(env: &Env) -> Vec<String> {
    let mut files = Vec::new();
    collect(&env.root, &env.root, &mut files);
    files.sort();
    let mut hits = Vec::new();
    for rel in files {
        let bytes = std::fs::read(env.root.join(&rel)).unwrap();
        if bytes.len() > MAX_FILE || bytes.contains(&0) {
            continue;
        }
        for (i, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            if line.contains("needle") {
                hits.push(format!("{rel}:{}: {line}", i + 1));
            }
        }
    }
    hits
}

fn collect(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
        let path = entry.path();
        if path.is_dir() {
            collect(root, &path, out);
        } else {
            out.push(path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
        }
    }
}

#[tokio::test]
async fn parallel_equals_reference_on_a_tree() {
    let env = Env::new();
    tree(&env, 200);
    let want = reference(&env);
    assert_eq!(want.len(), 400);
    let out = env.run(json!({"pattern": "needle", "max": 500})).await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert_eq!(out.content, want.join("\n"));
}

#[tokio::test]
async fn output_order_is_path_then_line() {
    let env = Env::new();
    tree(&env, 200);
    let out = env.run(json!({"pattern": "needle", "max": 500})).await;
    let keys: Vec<(String, u32)> = out
        .content
        .lines()
        .map(|l| {
            let mut parts = l.splitn(3, ':');
            (parts.next().unwrap().to_string(), parts.next().unwrap().parse().unwrap())
        })
        .collect();
    assert_eq!(keys.len(), 400);
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);
}

#[tokio::test]
async fn match_limit_cuts_at_same_match() {
    let env = Env::new();
    tree(&env, 200);
    let want = reference(&env);
    let out = env.run(json!({"pattern": "needle", "max": 10})).await;
    assert_eq!(out.content, format!("{}\n[390 more hits not shown]", want[..10].join("\n")));
}

#[tokio::test]
async fn more_count_matches_reference() {
    let env = Env::new();
    for i in 0..40 {
        env.write(&format!("src/f{i:02}.txt"), format!("needle {i}\n").as_bytes());
    }
    let out = env.run(json!({"pattern": "needle", "max": 5})).await;
    assert_eq!(out.content.lines().count(), 6);
    assert!(out.content.ends_with("[35 more hits not shown]"), "{}", out.content);
    assert!(out.content.starts_with("src/f00.txt:1: needle 0\nsrc/f01.txt:1: needle 1\n"), "{}", out.content);
}

#[tokio::test]
async fn binary_and_oversize_files_are_skipped() {
    let env = Env::new();
    tree(&env, 40);
    env.write("bin/blob.dat", b"needle\0needle\n");
    let mut big = b"needle at the start\n".to_vec();
    big.resize(MAX_FILE + 1024, b'x');
    env.write("big/huge.txt", &big);
    let want = reference(&env);
    assert_eq!(want.len(), 80, "the reference skips both files too");
    let out = env.run(json!({"pattern": "needle", "max": 500})).await;
    assert!(!out.content.contains("blob.dat") && !out.content.contains("huge.txt"), "{}", out.content);
    assert_eq!(out.content, want.join("\n"));
}

#[tokio::test]
async fn cancelled_call_returns_cancelled() {
    let env = Env::new();
    tree(&env, 60);
    env.cancel.send_replace(true);
    let out = env.run(json!({"pattern": "needle"})).await;
    assert_eq!(out.status, ToolStatus::Failed);
    assert!(out.content.contains("cancelled"), "{}", out.content);
}

#[test]
fn the_walk_is_split_across_scoped_threads_in_source() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src/tools/search.rs");
    let text = std::fs::read_to_string(path).unwrap();
    assert!(text.contains("thread::scope"), "Job::run has no std::thread::scope worker split");
    assert!(text.contains("SEARCH_THREADS"), "no SEARCH_THREADS constant");
}
