//! Frontmatter supersession reaches every row of a file, section ids never collide, a failure takes its own turn's version (47-24).

#[path = "suite/memory_support.rs"]
mod support;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use serde_json::json;
use support::{open_db, session};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::memory::failures::{FailureFilter, failures_view};
use teff_core::memory::recall::{RecallIndex, sources};
use teff_store::Db;

const NOW: i64 = 1_800_000_000_000;
const DAY: i64 = 86_400_000;

struct Rig {
    root: tempfile::TempDir,
    db: Arc<Db>,
    settings: Settings,
}

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git").args(args).current_dir(root).env("GIT_TERMINAL_PROMPT", "0").output().unwrap();
    assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn rig() -> Rig {
    let root = tempfile::tempdir().unwrap();
    for args in [
        vec!["init", "--quiet"],
        vec!["config", "--local", "user.name", "Fixture"],
        vec!["config", "--local", "user.email", "fixture@example.test"],
        vec!["config", "--local", "core.autocrlf", "false"],
        vec!["config", "--local", "commit.gpgsign", "false"],
    ] {
        git(root.path(), &args);
    }
    let db = Arc::new(Db::open(&root.path().join("teff.db")).unwrap());
    let mut config = Config::default();
    config.memory.sources.markdown = vec!["*.md".into()];
    let settings = Settings { config, workflow: Workflow::default(), instructions: Instructions::default(), trust: TrustState::NotNeeded, warnings: Vec::new() };
    Rig { root, db, settings }
}

impl Rig {
    fn write(&self, path: &str, text: &str) {
        std::fs::write(self.root.path().join(path), text).unwrap();
    }

    fn index(&self) {
        let index = RecallIndex::new(self.db.clone(), self.settings.config.memory.recall.weights);
        sources::reindex_all(&index, self.root.path(), &self.settings, true).unwrap();
    }

    /// `(id, body, keys_meta, valid_to)` of the rows of one file, by id.
    fn rows(&self, file: &str) -> Vec<(String, String, String, Option<i64>)> {
        self.db.flush().unwrap();
        let like = format!("md:{file}%");
        self.db
            .read(move |c| {
                let mut stmt = c.prepare("SELECT id, body, keys_meta, valid_to FROM recall_rows WHERE id LIKE ?1 ORDER BY id")?;
                let rows = stmt.query_map([like], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap()
    }
}

#[test]
fn frontmatter_superseded_retires_every_row() {
    let r = rig();
    r.write("old.md", "---\nstatus: Superseded by [new](new.md)\n---\nA preamble line.\n## One\nfirst body\n## Two\nsecond body\n");
    r.index();
    let rows = r.rows("old.md");
    assert_eq!(rows.len(), 3, "{rows:?}");
    for (id, _, meta, valid_to) in rows {
        assert!(valid_to.is_some(), "{id} has no valid_to");
        assert!(meta.split_whitespace().any(|t| t == "status:superseded"), "{id}: {meta}");
        assert!(meta.split_whitespace().any(|t| t == "superseded:new.md"), "{id}: {meta}");
    }
}

#[test]
fn repeated_and_numbered_headings_never_share_an_id() {
    let r = rig();
    r.write("f.md", "## Foo\nbody one\n## Foo\nbody two\n## Foo 2\nbody three\n");
    r.index();
    let rows = r.rows("f.md");
    assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["md:f.md#foo", "md:f.md#foo-2", "md:f.md#foo-2-2"]);
    for (word, row) in ["one", "two", "three"].into_iter().zip(["md:f.md#foo", "md:f.md#foo-2", "md:f.md#foo-2-2"]) {
        let found = rows.iter().find(|r| r.0 == row).unwrap();
        assert!(found.1.contains(&format!("body {word}")), "{row}: {:?}", found.1);
    }
}

#[allow(clippy::too_many_arguments)]
fn fact(db: &Db, id: &str, session: &str, turn: u32, kind: &str, paths: &[&str], error: Option<&str>, detail: Option<&str>, at: i64) {
    let args = (id.to_string(), session.to_string(), turn, kind.to_string(), json!(paths).to_string(), error.map(str::to_string), detail.map(str::to_string), at);
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO turn_facts (id, session_id, turn, seq, kind, tool, paths, error, detail, created_at)
             VALUES (?1, ?2, ?3, (SELECT coalesce(max(seq), 0) + 1 FROM turn_facts WHERE session_id = ?2 AND turn = ?3), ?4, 'edit', ?5, ?6, ?7, ?8)",
            args,
        )?;
        Ok(())
    })
    .unwrap();
}

#[test]
fn failure_takes_the_version_of_its_own_turn() {
    let (_tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    fact(&db, "f1", "s1", 1, "tool", &["src/a.rs"], Some("boom"), None, NOW - 2 * DAY);
    fact(&db, "t1", "s1", 1, "turn", &[], None, Some("{\"version\":\"0.1.0\"}"), NOW - 2 * DAY);
    fact(&db, "t2", "s1", 2, "turn", &[], None, Some("{\"version\":\"0.2.0\"}"), NOW - DAY);
    db.flush().unwrap();
    let ask = |version: &str| {
        let filter = FailureFilter { paths: vec!["src/a.rs".into()], days: 30, version: Some(version.into()), now_ms: NOW };
        failures_view(&db, &filter).unwrap()
    };
    let old = ask("0.1.0");
    assert_eq!(old.len(), 1, "{old:?}");
    assert_eq!(old[0].version.as_deref(), Some("0.1.0"));
    assert!(ask("0.2.0").is_empty());
}
