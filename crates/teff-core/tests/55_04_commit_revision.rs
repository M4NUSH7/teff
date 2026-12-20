//! Frozen tests of revisions: `code diff` and `code history` take what git resolves to a commit.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::process::Command;
use std::sync::Arc;

use serde_json::{Value, json};
use teff_core::code_tool::CodeTools;
use teff_core::index::CodeIndex;
use teff_core::tool::{Tool, ToolProvider};
use teff_store::{Db, StoreKind, StorePaths};
use tools_common::{Env, run, session_agent};

/// The first commit time; the second is a day after.
const FIRST_AT: i64 = 1_699_963_200_000;
const DAY_MS: i64 = 86_400_000;

struct World {
    env: Env,
    index: Arc<CodeIndex>,
    code: Arc<Db>,
    tool: Arc<dyn Tool>,
    first: String,
    second: String,
}

/// Two commits of `a.txt` with their history rows; `None` when git is not on the path.
fn world() -> Option<World> {
    if let Err(e) = Command::new("git").arg("--version").output() {
        eprintln!("skip: git cannot run here: {e}");
        return None;
    }
    let env = Env::new();
    let code = Arc::new(Db::open_as(&StorePaths::at(&env.folder).code_db(), StoreKind::Code).unwrap());
    let index = Arc::new(CodeIndex::open(code.clone(), env.root.clone()).unwrap());
    index.attach_memory(env.db.clone());
    let tool = CodeTools::new(Some(Arc::new(env.provider(env.no_rtk(), &[])))).tools(&session_agent()).remove(0);
    let mut w = World { env, index, code, tool, first: String::new(), second: String::new() };
    w.git(&["init", "-q", "-b", "main"]);
    w.git(&["config", "core.autocrlf", "false"]);
    w.sql("INSERT OR REPLACE INTO h_state (key, value) VALUES ('complete', '1')".to_string());
    w.env.write("a.txt", "one\n");
    w.first = w.commit("add the list", "added", 1, 0, FIRST_AT);
    w.env.write("a.txt", "two\n");
    w.second = w.commit("change the list", "modified", 1, 1, FIRST_AT + DAY_MS);
    Some(w)
}

impl World {
    fn git(&self, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.env.root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "core.autocrlf=false", "-c", "commit.gpgsign=false"])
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
    fn commit(&self, subject: &str, kind: &str, added: i64, removed: i64, at: i64) -> String {
        self.git(&["add", "a.txt"]);
        self.git(&["commit", "-q", "-m", subject]);
        let sha = self.git(&["rev-parse", "HEAD"]);
        let parents = self.git(&["log", "-1", "--format=%P", &sha]);
        let old_blob = if parents.is_empty() { "NULL".to_string() } else { format!("'{}'", self.git(&["rev-parse", &format!("{sha}^:a.txt")])) };
        let new_blob = self.git(&["rev-parse", &format!("{sha}:a.txt")]);
        self.sql(format!(
            "INSERT INTO h_commits (sha, parents, at, subject, files) VALUES ('{sha}', '{parents}', {at}, '{subject}', 1);
             INSERT INTO h_files (sha, path, kind, old_path, old_blob, new_blob, added, removed)
             VALUES ('{sha}', 'a.txt', '{kind}', NULL, {old_blob}, '{new_blob}', {added}, {removed});"
        ));
        sha
    }

    async fn ask(&self, input: Value) -> String {
        let mut cx = self.env.cx("c1");
        cx.index = Some(self.index.clone());
        run(&self.tool, input, &cx).await.content
    }

    async fn diff(&self, commit: &str) -> String {
        self.ask(json!({"op": "diff", "path": "a.txt", "commit": commit})).await
    }

    async fn history_before(&self, before: &str) -> String {
        self.ask(json!({"op": "history", "path": "a.txt", "before": before})).await
    }
}

fn short(sha: &str) -> &str {
    &sha[..8]
}

/// Whether `out` has a change row of `sha`.
fn has_row(out: &str, sha: &str) -> bool {
    out.lines().any(|l| l.contains(short(sha)) && l.contains(" | "))
}

#[tokio::test]
async fn diff_takes_a_revision() {
    let Some(w) = world() else { return };
    for commit in ["HEAD", short(&w.second)] {
        let out = w.diff(commit).await;
        assert!(out.contains("-one") && out.contains("+two"), "{commit}:\n{out}");
    }
    let parent = w.diff("HEAD~1").await;
    assert!(parent.contains(&format!("commit {} has no parent", short(&w.first))), "HEAD~1 is the first commit:\n{parent}");
    for bad in ["nope", "-x"] {
        let out = w.diff(bad).await;
        assert!(out.contains(&format!("not a commit id: {bad}")), "{bad}:\n{out}");
    }
}

#[tokio::test]
async fn history_before_takes_a_revision() {
    let Some(w) = world() else { return };
    for before in ["HEAD", short(&w.second)] {
        let out = w.history_before(before).await;
        assert!(has_row(&out, &w.first) && !has_row(&out, &w.second), "before {before}:\n{out}");
    }
    let out = w.history_before("HEAD~1").await;
    assert!(out.contains("2 changes") && !has_row(&out, &w.first) && !has_row(&out, &w.second), "nothing is older:\n{out}");
    for bad in ["nope", "-x"] {
        let out = w.history_before(bad).await;
        assert!(out.contains(&format!("not a commit id: {bad}")), "{bad}:\n{out}");
    }
}
