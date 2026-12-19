//! One header line for every record the model sees: `id | kind | date | summary | links`.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::code_tool::CodeTools;
use teff_core::index::CodeIndex;
use teff_core::links::{self, Link, Origin, Relation};
use teff_core::memory::ask::{Packet, PacketItem};
use teff_core::memory::ids::mem_display;
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::tools::MemoryTools;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Trust, VerifyState};
use teff_core::protocol::ToolStatus;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};
use teff_core::tool::{Tool, ToolProvider};
use teff_store::{Db, StorePaths};
use tools_common::{Env, run, session_agent};

/// 2025-11-07.
const T0: i64 = 1_762_500_000_000;
const MEM: &str = "0191abcdef0123456789abcdefa1b2c3";
const SOURCE: &str = "// [SOT:store_locate] where the store is found\npub fn locate() -> u32 {\n    7\n}\n";

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
        .args(args)
        .env("GIT_AUTHOR_DATE", "2023-11-14T12:00:00Z")
        .env("GIT_COMMITTER_DATE", "2023-11-14T12:00:00Z")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct World {
    env: Env,
    index: Arc<CodeIndex>,
    code: Arc<Db>,
    memory: Arc<dyn Tool>,
    code_tool: Arc<dyn Tool>,
}

fn world() -> World {
    let env = Env::new();
    env.write("src/lib.rs", SOURCE);
    git(&env.root, &["init", "-q", "-b", "main"]);
    git(&env.root, &["add", "-A"]);
    git(&env.root, &["commit", "-q", "-m", "add the locator"]);
    let code = env.code_db();
    let index = Arc::new(CodeIndex::open(code.clone(), env.root.clone()).unwrap());
    index.set_typed_ids(true);
    index.rebuild().unwrap();
    index.attach_memory(env.db.clone());
    let memory = MemoryTools::new(env.db.clone(), env.root.clone(), env.settings.clone()).tools(&session_agent()).remove(0);
    let code_tool = CodeTools::new(None).tools(&session_agent()).remove(0);
    World { env, index, code, memory, code_tool }
}

impl World {
    async fn call(&self, tool: &Arc<dyn Tool>, input: Value) -> String {
        let mut cx = self.env.cx("c1");
        cx.index = Some(self.index.clone());
        let out = run(tool, input.clone(), &cx).await;
        assert_eq!(out.status, ToolStatus::Ok, "{input}: {}", out.content);
        out.content
    }

    async fn open(&self, id: &str) -> String {
        self.call(&self.memory, json!({"op": "open", "id": id})).await
    }

    fn memory(&self, raw: &str, text: &str) -> String {
        let mut new = NewMemory::new(text, MemoryType::Decision);
        new.id = Some(raw.into());
        new.created_at = Some(T0);
        MemoryStore::new(self.env.db.clone()).insert(&new).unwrap();
        RecallIndex::new(self.env.db.clone(), Default::default()).reindex(false).unwrap();
        format!("mem:{raw}")
    }

    fn recall(&self, id: &str, kind: RecallKind, text: &str) {
        let row = RecallRow {
            id: id.into(),
            kind,
            at: T0,
            line: text.into(),
            body: text.into(),
            keys: Keys::default(),
            trust: Trust::Harness,
            verify: VerifyState::Unchecked,
            source_ref: id.into(),
            valid_from: Some(T0),
            valid_to: None,
        };
        RecallIndex::new(self.env.db.clone(), Default::default()).upsert(&row).unwrap();
    }

    fn link(&self, from: &str, rel: Relation, to: &str, origin: Origin) {
        let evidence = match origin {
            Origin::Recorded => Vec::new(),
            Origin::Inferred(_) => vec!["turn:s1:1".to_string()],
        };
        let link = Link { from: from.into(), rel, to: to.into(), origin, evidence, at: T0 };
        self.env.db.write(move |tx| links::add(tx, &link)).unwrap();
    }

    /// The commit of the fixture, recorded as the session's own.
    fn commit(&self) -> String {
        let sha = git(&self.env.root, &["rev-parse", "HEAD"]);
        let row = sha.clone();
        self.env
            .db
            .write(move |tx| {
                tx.execute(
                    "INSERT OR IGNORE INTO commits (sha, subject, paths, at) VALUES (?1, 'add the locator', 'src/lib.rs', 1699963200000)",
                    [&row],
                )?;
                Ok(())
            })
            .unwrap();
        sha
    }

    fn tag(&self) {
        let view = self.index.view();
        self.code
            .write(move |tx| {
                tx.execute("INSERT OR IGNORE INTO tags (view, path, line, tag) VALUES (?1, 'src/lib.rs', 1, 'store_locate')", [view])?;
                Ok(())
            })
            .unwrap();
    }

    fn symbol(&self) -> String {
        format!("sym:{}", self.index.find("locate", 1).unwrap()[0].id.0)
    }
}

/// The five cells of a header line, or nothing for any other line.
fn cells(line: &str) -> Option<[String; 5]> {
    let parts: Vec<&str> = line.split(" | ").collect();
    let date = |s: &str| s == "-" || (s.len() == 10 && chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok());
    if parts.len() != 5 || !parts[0].contains(':') || parts[1].is_empty() || !date(parts[2]) || parts[3].is_empty() || parts[4].is_empty() {
        return None;
    }
    Some(std::array::from_fn(|i| parts[i].to_string()))
}

fn first(out: &str) -> [String; 5] {
    let line = out.lines().next().unwrap_or_default();
    cells(line).unwrap_or_else(|| panic!("the first line is not a header line: {out}"))
}

#[tokio::test]
async fn one_shape_everywhere() {
    let w = world();
    let mem = w.memory(MEM, "Use argon2 for password hashing");
    w.recall("dec:d1", RecallKind::Decision, "keep the store inside the project");
    w.recall("turn:s1:1", RecallKind::Summary, "moved the store");
    let sha = w.commit();
    w.tag();
    let symbol = w.symbol();
    let commit = format!("commit:{}", &sha[..8]);

    let shown = mem_display(MEM, T0);
    let memory_head = first(&w.open(&mem).await);
    assert_eq!((memory_head[0].as_str(), memory_head[2].as_str()), (shown.as_str(), "2025-11-07"), "{memory_head:?}");
    for (typed, expected) in [
        ("dec:d1", "dec:d1"),
        ("turn:s1:1", "turn:s1:1"),
        (commit.as_str(), commit.as_str()),
        (symbol.as_str(), symbol.as_str()),
        ("f:src/lib.rs", "f:src/lib.rs"),
        ("tag:store_locate", "tag:store_locate"),
    ] {
        assert_eq!(first(&w.open(typed).await)[0], expected, "{typed}");
    }
    assert_eq!(first(&w.open(&commit).await)[2], "2023-11-14");

    let found = w.call(&w.code_tool, json!({"op": "find", "query": "locate"})).await;
    let row = found.lines().filter_map(cells).find(|c| c[0] == symbol).unwrap_or_else(|| panic!("no header row: {found}"));
    assert_eq!(row[1], "symbol", "{row:?}");
    assert!(row[3].contains("fn locate"), "the signature is the summary: {row:?}");
    assert!(row[4].starts_with("f:src/lib.rs:2-4"), "the file is the first link: {row:?}");
    let source = w.call(&w.code_tool, json!({"op": "show", "query": symbol, "id": symbol})).await;
    assert_eq!(first(&source)[0], symbol, "{source}");
    assert!(source.contains("2\tpub fn locate() -> u32 {"), "the numbered source stays under it: {source}");

    let item = PacketItem {
        id: shown.clone(),
        date: "2025-11-07".into(),
        kind: "decision".into(),
        cite: shown.clone(),
        lines: vec!["Use argon2 for password hashing".into()],
        ..Default::default()
    };
    let packet = Packet { items: vec![item], ..Default::default() }.render(1500);
    let head = packet.lines().filter_map(cells).find(|c| c[0] == shown).unwrap_or_else(|| panic!("no header row: {packet}"));
    assert_eq!((head[1].as_str(), head[2].as_str()), ("decision", "2025-11-07"), "{head:?}");
    assert!(!packet.contains("| cite: "), "the old row is gone: {packet}");
    assert!(packet.contains("\n> Use argon2 for password hashing"), "the quote stays: {packet}");

    let short = w.memory("0191abcdef0123456789abcdefd4e5f6", "Use tabs");
    w.link(&short, Relation::Cites, "f:a.rs", Origin::Recorded);
    w.link(&short, Relation::MadeBy, "turn:s1:1", Origin::Recorded);
    let out = w.open(&short).await;
    let line = out.lines().next().unwrap_or_default();
    let display = mem_display("0191abcdef0123456789abcdefd4e5f6", T0);
    let old = format!("{display} | 2025-11-07 | decision | cite: {display}");
    assert!(first(&out)[4].contains(' '), "two links are shown: {line}");
    assert!(line.len() <= old.len() + 20, "a header costs no more than the old row and 20 characters: {line}");
}

#[tokio::test]
async fn links_recorded_first_then_a_count() {
    let w = world();
    let mem = w.memory(MEM, "one memory with seven links");
    for i in 0..5 {
        w.link(&mem, Relation::Cites, &format!("f:guess{i}.rs"), Origin::Inferred("m".into()));
    }
    w.link(&mem, Relation::MadeBy, "turn:s1:1", Origin::Recorded);
    w.link(&mem, Relation::Tagged, "tag:store_locate", Origin::Recorded);
    let head = first(&w.open(&mem).await);
    let links: Vec<&str> = head[4].split(' ').collect();
    assert_eq!(links.len(), 5, "four links and the count: {links:?}");
    assert_eq!(links[4], "+3", "{links:?}");
    let recorded: Vec<&&str> = links[..2].iter().collect();
    assert!(recorded.iter().any(|l| **l == "made-by:turn:s1:1"), "{links:?}");
    assert!(recorded.iter().any(|l| **l == "tagged:tag:store_locate"), "{links:?}");
    assert!(links[2..4].iter().all(|l| l.starts_with("~cites:f:guess")), "{links:?}");
}

#[tokio::test]
async fn inferred_and_stale_are_marked() {
    let w = world();
    let mem = w.memory(MEM, "the locator returns seven");
    let sha = w.commit();
    w.link(&mem, Relation::Explains, &format!("commit:{sha}"), Origin::Inferred("m".into()));
    w.env
        .db
        .write(|tx| {
            tx.execute("UPDATE memories SET stale_since = ?1 WHERE id = ?2", (T0 + 1, MEM))?;
            Ok(())
        })
        .unwrap();
    let head = first(&w.open(&mem).await);
    assert!(head[1].ends_with(" stale"), "{head:?}");
    assert!(head[4].contains(&format!("~explains:commit:{}", &sha[..8])), "{head:?}");
}

#[tokio::test]
async fn open_accepts_any_typed_id() {
    let w = world();
    w.recall("dec:d1", RecallKind::Decision, "keep the store inside the project");
    w.recall("turn:s1:1", RecallKind::Summary, "moved the store");
    let sha = w.commit();
    w.tag();
    let symbol = w.symbol();
    let blob = git(&w.env.root, &["rev-parse", "HEAD:src/lib.rs"]);
    let worker = "agent:scout:1a2b3c4d";
    w.link("turn:s1:1", Relation::Read, &format!("b:{blob}"), Origin::Recorded);
    w.link(worker, Relation::WorksOn, "f:src/lib.rs", Origin::Recorded);

    for (typed, shown) in [
        (format!("commit:{sha}"), format!("commit:{}", &sha[..8])),
        (format!("b:{blob}"), format!("b:{}", &blob[..8])),
        ("f:src/lib.rs".to_string(), "f:src/lib.rs".to_string()),
        (symbol.clone(), symbol.clone()),
        ("tag:store_locate".to_string(), "tag:store_locate".to_string()),
        ("turn:s1:1".to_string(), "turn:s1:1".to_string()),
        ("dec:d1".to_string(), "dec:d1".to_string()),
        (worker.to_string(), worker.to_string()),
    ] {
        let head = first(&w.open(&typed).await);
        assert!(head[0].starts_with(&shown), "{typed}: {head:?}");
    }
    let prefix = w.open(&format!("commit:{}", &sha[..6])).await;
    assert!(first(&prefix)[0].starts_with(&format!("commit:{}", &sha[..8])), "a unique prefix: {prefix}");
    assert!(prefix.contains("add the locator"), "the subject is its text: {prefix}");
}

#[tokio::test]
async fn open_lists_links_as_header_lines() {
    let w = world();
    let mem = w.memory(MEM, "the hub of the links");
    for i in 0..15 {
        let other = w.memory(&format!("0191abcdef0123456789abcdef0000{i:02}"), &format!("neighbour number {i}"));
        w.link(&mem, Relation::Cites, &other, Origin::Recorded);
    }
    let out = w.open(&mem).await;
    let linked: Vec<[String; 5]> = out.lines().skip(1).filter_map(cells).collect();
    assert_eq!(linked.len(), 12, "12 header lines at most: {out}");
    assert!(linked.iter().all(|c| c[0].starts_with("mem:") && c[3].starts_with("neighbour number")), "{out}");
    let last = out.trim_end().lines().last().unwrap_or_default();
    assert!(cells(last).is_none() && last.contains('3'), "then the count of the rest: {out}");
}

#[test]
fn descriptions_are_constant() {
    let empty = Env::new();
    let full = world();
    full.memory(MEM, "a memory in the full store");
    let other = Env::new();
    let defs = |env: &Env| {
        let memory = MemoryTools::new(env.db.clone(), env.root.clone(), env.settings.clone()).tools(&session_agent()).remove(0);
        let code = CodeTools::new(None).tools(&session_agent()).remove(0);
        [memory.def().clone(), code.def().clone()].map(|d| (d.description, d.schema.to_string()))
    };
    let first = defs(&empty);
    assert_eq!(first, defs(&full.env));
    assert_eq!(first, defs(&other));
    for (description, _) in &first {
        let said = description.to_lowercase();
        assert!(said.contains("rows start with an id"), "both say what a row starts with: {description}");
    }
}

/// The system text and tools of the first request of a session in `root`.
async fn prefix(root: &Path) -> (String, String) {
    let script = ScriptedProvider::new(vec![text_reply("done")]);
    let (mut front, handle) = engine_with(root, script.clone(), Approvals::Interactive, |_| {});
    loop_common::started(&mut front).await;
    loop_common::run_turn(&mut front, "go").await;
    loop_common::finish(front, handle).await;
    let request = script.requests().into_iter().next().expect("one request");
    (format!("{:?}", request.system), format!("{:?}", request.tools))
}

#[tokio::test]
async fn nothing_enters_the_request_unasked() {
    let env = loop_common::Env::new();
    std::fs::write(env.root.join("lib.rs"), SOURCE).unwrap();
    let empty = prefix(&env.root).await;
    let paths: StorePaths = env.paths();
    let db = Arc::new(Db::open(&paths.memory_db()).unwrap());
    for i in 0..30 {
        let mut new = NewMemory::new(&format!("stored fact number {i}"), MemoryType::Decision);
        new.created_at = Some(T0);
        MemoryStore::new(db.clone()).insert(&new).unwrap();
    }
    RecallIndex::new(db.clone(), Default::default()).reindex(false).unwrap();
    db.flush().unwrap();
    drop(db);
    let full = prefix(&env.root).await;
    assert_eq!(empty, full, "a full store changes nothing before the first message");
    assert!(!full.0.contains("stored fact number"), "no list of records");
}
