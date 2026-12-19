//! `code history` and `code diff`: every change of a thing, newest first, with its lines, symbols and reason.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::code_tool::CodeTools;
use teff_core::index::CodeIndex;
use teff_core::provenance::{self, Edit};
use teff_core::tokens;
use teff_core::tool::{Tool, ToolProvider};
use teff_store::{Db, StoreKind, StorePaths};
use tools_common::{Env, run, session_agent};

/// The first commit time; each later one is a day after.
const FIRST_AT: i64 = 1_699_963_200_000;
const DAY_MS: i64 = 86_400_000;

/// One `h_files` row the test writes.
struct Change<'a> {
    path: &'a str,
    kind: &'a str,
    old_path: Option<&'a str>,
    added: i64,
    removed: i64,
}

fn added(path: &str, lines: i64) -> Change<'_> {
    Change { path, kind: "added", old_path: None, added: lines, removed: 0 }
}

fn modified(path: &str, added: i64, removed: i64) -> Change<'_> {
    Change { path, kind: "modified", old_path: None, added, removed }
}

struct World {
    env: Env,
    index: Arc<CodeIndex>,
    code: Arc<Db>,
    tool: Arc<dyn Tool>,
    commits: std::cell::Cell<i64>,
}

fn world() -> World {
    let env = Env::new();
    let code = Arc::new(Db::open_as(&StorePaths::at(&env.folder).code_db(), StoreKind::Code).unwrap());
    let index = Arc::new(CodeIndex::open(code.clone(), env.root.clone()).unwrap());
    index.attach_memory(env.db.clone());
    let tool = CodeTools::new(Some(Arc::new(env.provider(env.no_rtk(), &[])))).tools(&session_agent()).remove(0);
    let w = World { env, index, code, tool, commits: std::cell::Cell::new(0) };
    w.git(&["init", "-q", "-b", "main"]);
    w.git(&["config", "core.autocrlf", "false"]);
    w.sql("INSERT OR REPLACE INTO h_state (key, value) VALUES ('complete', '1')".to_string());
    w
}

impl World {
    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.env.root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
    }

    fn sql(&self, text: String) {
        self.code.write(move |tx| Ok(tx.execute_batch(&text)?)).unwrap();
    }

    /// Commits the working tree and writes the history rows the scan would.
    fn commit(&self, subject: &str, changes: &[Change<'_>]) -> String {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", subject]);
        let sha = self.git(&["rev-parse", "HEAD"]);
        self.record(&sha, subject, changes);
        sha
    }

    fn record(&self, sha: &str, subject: &str, changes: &[Change<'_>]) {
        let n = self.commits.replace(self.commits.get() + 1);
        let parents = self.git(&["log", "-1", "--format=%P", sha]);
        let at = FIRST_AT + n * DAY_MS;
        let mut sql = format!(
            "INSERT INTO h_commits (sha, parents, at, subject, files) VALUES ('{sha}', '{parents}', {at}, '{subject}', {});",
            changes.len()
        );
        for c in changes {
            let blob = |rev: String| {
                let out = Command::new("git").arg("-C").arg(&self.env.root).args(["rev-parse", "--verify", "-q", &rev]).output().unwrap();
                if out.status.success() { format!("'{}'", String::from_utf8_lossy(&out.stdout).trim()) } else { "NULL".to_string() }
            };
            let before = c.old_path.unwrap_or(c.path);
            let old_path = c.old_path.map_or_else(|| "NULL".to_string(), |p| format!("'{p}'"));
            sql.push_str(&format!(
                "INSERT INTO h_files (sha, path, kind, old_path, old_blob, new_blob, added, removed) VALUES ('{sha}', '{}', '{}', {old_path}, {}, {}, {}, {});",
                c.path,
                c.kind,
                blob(format!("{sha}^:{before}")),
                blob(format!("{sha}:{}", c.path)),
                c.added,
                c.removed
            ));
        }
        self.sql(sql);
    }

    fn symbols(&self, sha: &str, rows: &[(&str, &str, &str)]) {
        for (path, name, change) in rows {
            self.sql(format!(
                "INSERT INTO h_symbols (sha, path, qualified, kind, change) VALUES ('{sha}', '{path}', '{name}', 'function', '{change}')"
            ));
        }
    }

    async fn ask(&self, input: Value) -> String {
        let mut cx = self.env.cx("c1");
        cx.index = Some(self.index.clone());
        run(&self.tool, input, &cx).await.content
    }
}

fn short(sha: &str) -> &str {
    &sha[..8]
}

/// The row of one commit: the line naming it that has the header's cells.
fn row<'a>(out: &'a str, sha: &str) -> &'a str {
    out.lines()
        .find(|l| l.contains(short(sha)) && l.contains(" | "))
        .unwrap_or_else(|| panic!("no row for {} in:\n{out}", short(sha)))
}

#[tokio::test]
async fn file_history_newest_first() {
    let w = world();
    w.env.write("a.txt", "one\ntwo\n");
    let first = w.commit("add the list", &[added("a.txt", 2)]);
    let mut shas = vec![first.clone()];
    for (n, text) in ["one\n2\n", "1\n2\n", "1\n2\n3\n"].iter().enumerate() {
        w.env.write("a.txt", text);
        shas.push(w.commit(&format!("step {n}"), &[modified("a.txt", 2, 1)]));
    }
    let out = w.ask(json!({"op": "history", "path": "a.txt"})).await;
    let head = out.lines().next().unwrap_or_default();
    for part in ["added 2023-11-14", &format!("commit:{}", short(&first)), "last changed 2023-11-17", "4 changes"] {
        assert!(head.contains(part), "`{part}` in the first line: {head}");
    }
    let at: Vec<usize> = shas.iter().map(|s| out.find(row(&out, s)).unwrap()).collect();
    assert!(at.windows(2).all(|p| p[0] > p[1]), "newest first:\n{out}");
    assert!(row(&out, &first).contains("added") && row(&out, &first).contains("+2 -0"), "{out}");
    assert!(row(&out, &shas[3]).contains("modified") && row(&out, &shas[3]).contains("+2 -1"), "{out}");
}

#[tokio::test]
async fn a_rename_is_followed() {
    let w = world();
    w.env.write("old.txt", "one\ntwo\nthree\nfour\n");
    let first = w.commit("add", &[added("old.txt", 4)]);
    w.env.write("old.txt", "one\ntwo\nthree\n4\n");
    let second = w.commit("edit old", &[modified("old.txt", 1, 1)]);
    w.git(&["mv", "old.txt", "new.txt"]);
    let third = w.commit("rename", &[Change { path: "new.txt", kind: "renamed", old_path: Some("old.txt"), added: 0, removed: 0 }]);
    w.env.write("new.txt", "1\ntwo\nthree\n4\n");
    let fourth = w.commit("edit new", &[modified("new.txt", 1, 1)]);
    let out = w.ask(json!({"op": "history", "path": "new.txt"})).await;
    for sha in [&first, &second, &third, &fourth] {
        row(&out, sha);
    }
    assert!(out.contains("renamed from") && out.contains("old.txt"), "{out}");
}

#[tokio::test]
async fn symbol_history() {
    let w = world();
    w.env.write("a.rs", "pub fn target() {}\n");
    let first = w.commit("add target", &[added("a.rs", 1)]);
    w.symbols(&first, &[("a.rs", "target", "added")]);
    w.env.write("a.rs", "pub fn target() {}\npub fn other() {}\n");
    let second = w.commit("add other", &[modified("a.rs", 1, 0)]);
    w.symbols(&second, &[("a.rs", "other", "added")]);
    w.env.write("a.rs", "pub fn other() {}\n");
    w.env.write("b.rs", "pub fn target() {}\n");
    let third = w.commit("move target", &[modified("a.rs", 0, 1), added("b.rs", 1)]);
    w.symbols(&third, &[("a.rs", "target", "removed"), ("b.rs", "target", "added")]);
    w.env.write("b.rs", "pub fn target() {\n    let _ = 1;\n}\n");
    let fourth = w.commit("change target", &[modified("b.rs", 3, 1)]);
    w.symbols(&fourth, &[("b.rs", "target", "changed")]);
    w.index.ensure().unwrap();
    let out = w.ask(json!({"op": "history", "id": "target"})).await;
    for sha in [&first, &third, &fourth] {
        row(&out, sha);
    }
    assert!(!out.contains(short(&second)), "a change of another symbol:\n{out}");
    assert!(out.contains("a.rs") && out.contains("b.rs"), "the move is shown:\n{out}");
}

#[tokio::test]
async fn the_reason_and_its_origin() {
    let w = world();
    w.env
        .db
        .write(|tx| {
            tx.execute_batch(
                "INSERT INTO decisions (id, session_id, turn, input, created_at, updated_at)
                 SELECT 'd1', id, 2, 'use a backoff', 1, 1 FROM sessions",
            )?;
            Ok(())
        })
        .unwrap();
    let session = format!("session-{}", w.env.root.display());
    w.env.write("a.txt", "retry with backoff\n");
    let edit = Edit {
        path: "a.txt",
        before: None,
        after: b"retry with backoff\n",
        session: &session,
        turn: 2,
        call_id: "c1",
        decision: Some("d1"),
        memories: &[],
        reads: &[],
    };
    provenance::record(&w.env.db, &w.env.root, &edit).unwrap();
    let own = w.commit("first subject", &[added("a.txt", 1)]);
    w.env.write("a.txt", "retry less\n");
    let guessed = w.commit("second subject", &[modified("a.txt", 1, 1)]);
    w.env.write("a.txt", "retry twice\n");
    let plain = w.commit("third subject", &[modified("a.txt", 1, 1)]);
    let sha = guessed.clone();
    w.env
        .db
        .write(move |tx| {
            tx.execute(
                "INSERT INTO reasons (commit_sha, reason, cites, origin, created_at)
                 VALUES (?1, 'because the retry was too eager', '[\"mem:abc12345\"]', 'inferred:model-x', 1)",
                [&sha],
            )?;
            Ok(())
        })
        .unwrap();
    let out = w.ask(json!({"op": "history", "path": "a.txt"})).await;
    let recorded = row(&out, &own);
    assert!(recorded.contains("made-by") || recorded.contains("decided-by"), "the recorded links: {recorded}");
    assert!(!recorded.contains("inferred"), "{recorded}");
    let inferred = row(&out, &guessed);
    for part in ["because the retry was too eager", "mem:abc12345", "inferred"] {
        assert!(inferred.contains(part), "`{part}` in: {inferred}");
    }
    let subject = row(&out, &plain);
    assert!(subject.contains("third subject") && !subject.contains("inferred") && !subject.contains("made-by"), "{subject}");
}

/// `n` commits of `f.txt` in one `git fast-import`, each recorded as the scan would.
fn many(w: &World, n: usize) {
    let mut stream = String::new();
    for i in 0..n {
        let subject = format!("change {i:02}");
        let body = format!("{i}\n");
        stream.push_str(&format!(
            "commit refs/heads/main\ncommitter t <t@example.invalid> {} +0000\ndata {}\n{subject}\nM 100644 inline f.txt\ndata {}\n{body}\n",
            1_700_000_000 + i * 60,
            subject.len(),
            body.len()
        ));
    }
    let mut child = Command::new("git").arg("-C").arg(&w.env.root).args(["fast-import", "--quiet"]).stdin(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(stream.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
    w.git(&["reset", "-q", "--hard"]);
    for (i, sha) in w.git(&["rev-list", "--reverse", "HEAD"]).lines().enumerate() {
        let subject = format!("change {i:02}");
        let change = if i == 0 { added("f.txt", 1) } else { modified("f.txt", 1, 1) };
        w.record(sha, &subject, &[change]);
    }
}

#[tokio::test]
async fn twenty_then_a_count() {
    let w = world();
    many(&w, 45);
    let out = w.ask(json!({"op": "history", "path": "f.txt"})).await;
    let rows = |text: &str| text.lines().filter(|l| l.contains(" | ")).count();
    assert_eq!(rows(&out), 20, "{out}");
    let last = out.lines().last().unwrap_or_default();
    assert!(last.contains("25 older changes") && last.contains("code history") && last.contains("before"), "{last}");
    assert!(tokens::count(&out) < 900, "{} tokens:\n{out}", tokens::count(&out));
    let before = last.split_whitespace().last().unwrap_or_default().to_string();
    let next = w.ask(json!({"op": "history", "path": "f.txt", "before": before})).await;
    assert_eq!(rows(&next), 20, "{next}");
    assert!(next.lines().last().unwrap_or_default().contains("5 older changes"), "{next}");
}

/// Ten lines with line five as given.
fn ten(fifth: &str) -> String {
    (1..=10).map(|n| if n == 5 { format!("{fifth}\n") } else { format!("line {n}\n") }).collect()
}

#[tokio::test]
async fn diff_shows_exact_hunks_and_caches() {
    let w = world();
    w.env.write("a.txt", &ten("BEFORE_LINE"));
    let first = w.commit("add", &[added("a.txt", 10)]);
    w.env.write("a.txt", &ten("CHANGED_LINE"));
    let second = w.commit("edit", &[modified("a.txt", 1, 1)]);
    let out = w.ask(json!({"op": "diff", "path": "a.txt", "commit": format!("commit:{}", short(&second))})).await;
    let git = w.git(&["diff", "--no-color", "--no-ext-diff", "--unified=3", &first, &second, "--", "a.txt"]);
    let hunks: Vec<&str> = git.lines().skip_while(|l| !l.starts_with("@@")).collect();
    assert!(!hunks.is_empty());
    assert!(out.contains(&hunks.join("\n")), "git's hunks:\n{}\ngot:\n{out}", hunks.join("\n"));
    w.sql("UPDATE h_hunks SET text = replace(text, 'CHANGED_LINE', 'CACHED_LINE')".to_string());
    let again = w.ask(json!({"op": "diff", "path": "a.txt", "commit": second.clone()})).await;
    assert!(again.contains("CACHED_LINE"), "the second read comes from the store:\n{again}");
}

#[tokio::test]
async fn a_long_diff_is_cut_with_the_way_on() {
    let w = world();
    w.env.write("a.txt", "seed\n");
    w.commit("seed", &[added("a.txt", 1)]);
    let body: String = (0..400).map(|n| format!("new {n:03}\n")).collect();
    w.env.write("a.txt", &body);
    let sha = w.commit("grow", &[modified("a.txt", 400, 1)]);
    let out = w.ask(json!({"op": "diff", "path": "a.txt", "commit": short(&sha)})).await;
    assert!(out.lines().count() <= 122, "{} lines", out.lines().count());
    assert!(out.contains("more lines: code diff a.txt") && out.contains("from "), "{out}");
    assert!(out.contains("new 000") && !out.contains("new 399"), "{out}");
    let rest = w.ask(json!({"op": "diff", "path": "a.txt", "commit": short(&sha), "from_line": 360})).await;
    assert!(rest.contains("new 399") && !rest.contains("new 000"), "{rest}");
}

#[tokio::test]
async fn uncommitted_diff() {
    let w = world();
    w.env.write("a.txt", &ten("BEFORE_LINE"));
    w.commit("add", &[added("a.txt", 10)]);
    w.env.write("a.txt", &ten("NOT_COMMITTED"));
    w.env.write("b.txt", "other\n");
    let out = w.ask(json!({"op": "diff", "path": "a.txt"})).await;
    assert!(out.contains("-BEFORE_LINE") && out.contains("+NOT_COMMITTED"), "{out}");
    assert!(!out.contains("other"), "one file:\n{out}");
}

#[tokio::test]
async fn not_on_this_branch() {
    let w = world();
    w.env.write("a.txt", "base\n");
    w.commit("base", &[added("a.txt", 1)]);
    w.git(&["switch", "-q", "-c", "topic_branch"]);
    w.env.write("side.txt", "elsewhere\n");
    let side = w.commit("elsewhere", &[added("side.txt", 1)]);
    w.git(&["switch", "-q", "main"]);
    for input in [json!({"op": "history", "path": "side.txt"}), json!({"op": "diff", "path": "side.txt", "commit": short(&side)})] {
        let out = w.ask(input.clone()).await;
        assert!(out.contains("not on this branch") && out.contains("topic_branch"), "{input}:\n{out}");
    }
}
