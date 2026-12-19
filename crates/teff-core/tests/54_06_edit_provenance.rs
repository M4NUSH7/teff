//! Every change teff makes is recorded as it happens, and a commit finds its changes by content.

#[path = "suite/loop_common/mod.rs"]
mod loop_common;
#[path = "suite/subagents_kit.rs"]
mod kit;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use loop_common::{Env, finish, run_turn, started};
use serde_json::json;
use teff_core::protocol::Role;
use teff_core::provenance::{Edit, Entry, match_commit, of_blob, of_file, record};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};
use teff_provider::StreamEvent;
use teff_store::Db;

const CONFIG: &str = "[plan]\nenforce=false\n[permissions]\nmode='manual'\nask=[]\nallow=['spawn(*)','read(*)','search(*)','write(*)','edit(*)']\n";

fn git(root: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// What `git hash-object` says of `bytes`.
fn hash(root: &Path, bytes: &str) -> String {
    let scratch = root.join(".hash");
    std::fs::write(&scratch, bytes).unwrap();
    let id = git(root, &["hash-object", "--no-filters", ".hash"]);
    std::fs::remove_file(scratch).unwrap();
    id
}

/// A project that is a git repository, with the settings written.
fn project() -> Env {
    let env = Env::new();
    git(&env.root, &["init", "-q"]);
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), CONFIG).unwrap();
    env
}

/// A store with one session and one prompt row, for the calls made by hand.
fn store(env: &Env) -> Db {
    let db = Db::open(&env.tmp.path().join("memory.teffdb")).unwrap();
    db.write(|tx| {
        Ok(tx.execute_batch(
            "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', 'auto', 'efficient', 1, 1);
             INSERT INTO decisions (id, session_id, turn, input, created_at, updated_at) VALUES ('d1', 's1', 1, 'change it', 1, 1)",
        )?)
    })
    .unwrap();
    db
}

fn edit<'a>(path: &'a str, before: Option<&'a str>, after: &'a str, call_id: &'a str) -> Edit<'a> {
    Edit {
        path,
        before: before.map(str::as_bytes),
        after: after.as_bytes(),
        session: "s1",
        turn: 1,
        call_id,
        decision: Some("d1"),
        memories: &[],
        reads: &[],
    }
}

/// (from, relation, to) of every link with origin `recorded`.
fn recorded(db: &Db) -> Vec<(String, String, String)> {
    db.flush().unwrap();
    db.read(|c| {
        let mut statement = c.prepare("SELECT from_id, rel, to_id FROM links WHERE origin = 'recorded'")?;
        Ok(statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<Vec<_>>>()?)
    })
    .unwrap()
}

fn has(links: &[(String, String, String)], from: &str, rel: &str, to: &str) -> bool {
    links.iter().any(|(f, r, t)| f == from && r == rel && t.ends_with(to))
}

fn call(id: &str, tool: &str, input: serde_json::Value) -> Vec<StreamEvent> {
    tool_reply("", &[(id, tool, input)])
}

/// Runs one turn over `script` and returns the orchestrator's session id.
async fn session(env: &Env, script: Vec<Vec<StreamEvent>>) -> String {
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(script), Approvals::DenyAll, |_| {});
    let (id, _) = started(&mut front).await;
    run_turn(&mut front, "change the file").await;
    finish(front, handle).await;
    id.0
}

fn read(env: &Env, name: &str) -> String {
    std::fs::read_to_string(env.root.join(name)).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_is_recorded() {
    let env = project();
    let id = session(&env, vec![
        call("w1", "write", json!({"path": "a.txt", "content": "one\n"})),
        call("e1", "edit", json!({"path": "a.txt", "old": "one", "new": "two"})),
        text_reply("done"),
    ])
    .await;
    assert_eq!(read(&env, "a.txt"), "two\n");
    let found = of_file(&env.db(), "a.txt").unwrap();
    assert_eq!(found.len(), 2, "{found:?}");
    let last = &found[0].change;
    assert_eq!(last.blob_before, hash(&env.root, "one\n"));
    assert_eq!(last.blob_after, hash(&env.root, "two\n"));
    assert_eq!((last.session.as_str(), last.call_id.as_str()), (id.as_str(), "e1"));
    assert!(last.turn > 0 && last.at > 0, "{last:?}");
}

#[test]
fn a_new_file_has_no_before() {
    let env = project();
    let db = store(&env);
    record(&db, &env.root, &edit("new.txt", None, "hello\n", "c1")).unwrap();
    let after = hash(&env.root, "hello\n");
    let entry = of_blob(&db, &after).unwrap().expect("the change that made this content");
    assert_eq!((entry.change.blob_before.as_str(), entry.change.path.as_str()), ("", "new.txt"));
    assert_eq!(entry.change.blob_after, after);
}

#[test]
fn links_of_a_change() {
    let env = project();
    let db = store(&env);
    let memories = ["mem:m1".to_owned(), "mem:m2".to_owned()];
    let reads = ["f:src/a.rs".to_owned(), "f:src/b.rs".to_owned()];
    let one = Edit { memories: &memories, reads: &reads, ..edit("a.txt", Some("one\n"), "two\n", "c1") };
    record(&db, &env.root, &one).unwrap();
    let entry = of_file(&db, "a.txt").unwrap().remove(0);
    let (change, links) = (entry.change.id.as_str(), recorded(&db));
    assert!(has(&links, change, "made-by", "turn:s1:1"), "{links:?}");
    assert!(has(&links, change, "decided-by", "d1"), "{links:?}");
    for memory in &memories {
        assert!(has(&links, change, "used-memory", memory), "{memory}: {links:?}");
    }
    for file in &reads {
        assert!(has(&links, "turn:s1:1", "read", file), "{file}: {links:?}");
    }
    assert!(entry.links.iter().any(|l| l.from == change), "the entry carries its links");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_helper_change_names_the_helper_session() {
    let env = project();
    let orchestrator = ScriptedProvider::new(vec![
        kit::spawn_call("s1", vec![kit::writer("worker", "write b.txt", &["b.txt"])]),
        text_reply("done"),
    ]);
    let worker = ScriptedProvider::new(vec![
        call("w1", "write", json!({"path": "b.txt", "content": "from a helper\n"})),
        text_reply(&kit::worker_ret(&["b.txt"], "wrote it")),
    ]);
    let fleet = kit::Fleet::with(vec![
        (Role::Orchestrator, vec![("o", Arc::new(orchestrator) as _)]),
        (Role::Worker, vec![("w", Arc::new(worker) as _)]),
    ]);
    let opened = kit::open(&env.home(), &env.root, fleet, kit::direct_ask(), Approvals::DenyAll, |_| {});
    let (mut front, handle) = (opened.front, opened.handle);
    let (parent, _) = started(&mut front).await;
    run_turn(&mut front, "go").await;
    finish(front, handle).await;
    assert_eq!(read(&env, "b.txt"), "from a helper\n");
    let db = env.db();
    let change = of_file(&db, "b.txt").unwrap().remove(0).change;
    let child = change.session.clone();
    let of_child: String = db
        .read(move |c| Ok(c.query_row("SELECT parent_id FROM sessions WHERE id = ?1", [&child], |r| r.get(0))?))
        .unwrap();
    assert_eq!(of_child, parent.0);
    assert!(change.turn > 0, "{change:?}");
}

#[test]
fn a_commit_finds_its_changes_by_blob() {
    let env = project();
    let db = store(&env);
    record(&db, &env.root, &edit("a.txt", Some("zero\n"), "one\n", "c1")).unwrap();
    record(&db, &env.root, &edit("a.txt", Some("one\n"), "two\n", "c2")).unwrap();
    let sha = "0123456789012345678901234567890123456789";
    let files = [("a.txt".to_owned(), hash(&env.root, "two\n"))];
    assert_eq!(match_commit(&db, sha, &files).unwrap(), 1);
    let found = of_file(&db, "a.txt").unwrap();
    let (second, first): (&Entry, &Entry) = (&found[0], &found[1]);
    let links = recorded(&db);
    let commit = format!("commit:{sha}");
    assert!(has(&links, &second.change.id, "committed-in", &commit), "{links:?}");
    assert!(!links.iter().any(|(f, r, _)| *f == first.change.id && r == "committed-in"), "{links:?}");
    assert_eq!(first.change.blob_after, second.change.blob_before, "the chain holds");
    assert_eq!(match_commit(&db, sha, &files).unwrap(), 0, "a matched change is not matched again");
}

#[test]
fn an_outside_commit_is_matched() {
    let env = project();
    let db = store(&env);
    std::fs::write(env.root.join("a.txt"), "two\n").unwrap();
    record(&db, &env.root, &edit("a.txt", Some("one\n"), "two\n", "c1")).unwrap();
    git(&env.root, &["add", "a.txt"]);
    git(&env.root, &["commit", "-q", "-m", "by hand"]);
    let sha = git(&env.root, &["rev-parse", "HEAD"]);
    let files = [("a.txt".to_owned(), git(&env.root, &["rev-parse", "HEAD:a.txt"]))];
    assert_eq!(match_commit(&db, &sha, &files).unwrap(), 1);
    assert!(recorded(&db).iter().any(|(_, r, to)| r == "committed-in" && *to == format!("commit:{sha}")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recording_never_fails_the_tool() {
    let env = project();
    env.db()
        .write(|tx| {
            Ok(tx.execute_batch("CREATE TRIGGER refuse_changes BEFORE INSERT ON changes BEGIN SELECT RAISE(ABORT, 'store is read only'); END")?)
        })
        .unwrap();
    session(&env, vec![
        call("w1", "write", json!({"path": "a.txt", "content": "one\n"})),
        call("e1", "edit", json!({"path": "a.txt", "old": "one", "new": "two"})),
        text_reply("done"),
    ])
    .await;
    assert_eq!(read(&env, "a.txt"), "two\n", "both edits stand");
    let logged: i64 = env
        .db()
        .read(|c| Ok(c.query_row("SELECT count(*) FROM errors WHERE message LIKE '%store is read only%'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(logged, 1, "one line a session");
}

#[test]
fn of_file_is_newest_first() {
    let env = project();
    let db = store(&env);
    for (before, after, call_id) in [("0\n", "1\n", "c1"), ("1\n", "2\n", "c2"), ("2\n", "3\n", "c3")] {
        record(&db, &env.root, &edit("a.txt", Some(before), after, call_id)).unwrap();
    }
    let calls: Vec<String> = of_file(&db, "a.txt").unwrap().into_iter().map(|e| e.change.call_id).collect();
    assert_eq!(calls, ["c3", "c2", "c1"]);
    assert!(of_file(&db, "other.txt").unwrap().is_empty());
}
