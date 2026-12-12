//! Markdown files indexed as one row per section, with frontmatter keys (47-02b).

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::memory::recall::{RecallIndex, sources};
use teff_store::Db;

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

    /// The lines `teff memory reindex` reports.
    fn index(&self, full: bool) -> Vec<String> {
        let index = RecallIndex::new(self.db.clone(), self.settings.config.memory.recall.weights);
        sources::reindex_all(&index, self.root.path(), &self.settings, full).unwrap().lines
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

    fn ids(&self, file: &str) -> Vec<String> {
        self.rows(file).into_iter().map(|r| r.0).collect()
    }
}

#[test]
fn splits_at_headings_with_slug_ids() {
    let r = rig();
    r.write("f.md", "# A\nalpha body\n## B c\nbeta body\n");
    r.index(true);
    assert_eq!(r.ids("f.md"), ["md:f.md#a", "md:f.md#b-c"]);
    let rows = r.rows("f.md");
    assert!(rows[0].1.contains("alpha body") && !rows[0].1.contains("beta body"), "{:?}", rows[0].1);
    assert!(rows[1].1.contains("beta body") && !rows[1].1.contains("alpha body"), "{:?}", rows[1].1);
}

#[test]
fn ignores_headings_inside_code_fences() {
    let r = rig();
    r.write("f.md", "# A\n```\n# x\n```\ntail\n");
    r.index(true);
    assert_eq!(r.ids("f.md"), ["md:f.md#a"]);
    assert!(r.rows("f.md")[0].1.contains("# x"));
}

#[test]
fn duplicate_headings_get_numeric_suffixes() {
    let r = rig();
    r.write("f.md", "# x\none\n# x\ntwo\n# x\nthree\n");
    r.index(true);
    assert_eq!(r.ids("f.md"), ["md:f.md#x", "md:f.md#x-2", "md:f.md#x-3"]);
}

#[test]
fn preamble_keeps_the_whole_file_id() {
    let r = rig();
    r.write("f.md", "intro text\n# A\nbody\n");
    r.write("g.md", "\n\n# A\nbody\n");
    r.index(true);
    assert_eq!(r.ids("f.md"), ["md:f.md", "md:f.md#a"]);
    assert_eq!(r.ids("g.md"), ["md:g.md#a"], "a blank preamble gives no whole-file row");
}

#[test]
fn frontmatter_fields_become_meta_tokens() {
    let r = rig();
    r.write("f.md", "---\nowner: core team\nstatus: superseded\n---\n# A\none\n# B\ntwo\n");
    r.index(true);
    let rows = r.rows("f.md");
    assert!(rows.len() >= 2, "{rows:?}");
    for (id, _, meta, _) in &rows {
        assert!(meta.contains("fm.owner:core_team"), "{id}: {meta}");
        assert!(meta.contains("status:superseded"), "{id}: {meta}");
    }
}

#[test]
fn superseded_phrase_marks_only_its_section() {
    let r = rig();
    r.write("f.md", "# A\nSuperseded by [x](x.md)\n# B\nsibling\n");
    r.index(true);
    let rows = r.rows("f.md");
    let end = |id: &str| rows.iter().find(|r| r.0 == id).unwrap_or_else(|| panic!("no row {id}: {rows:?}")).3;
    assert!(end("md:f.md#a").is_some());
    assert!(end("md:f.md#b").is_none());
}

#[test]
fn removed_section_row_is_deleted_on_reindex() {
    let r = rig();
    r.write("f.md", "# A\none\n# B\ntwo\n");
    r.index(true);
    assert_eq!(r.ids("f.md"), ["md:f.md#a", "md:f.md#b"]);
    r.write("f.md", "# A\none changed\n");
    r.index(false);
    assert_eq!(r.ids("f.md"), ["md:f.md#a"]);
}

#[test]
fn section_body_is_capped_at_8000() {
    let r = rig();
    r.write("f.md", &format!("# A\n{}\n", "x".repeat(20_000)));
    r.index(true);
    assert_eq!(r.rows("f.md")[0].1.chars().count(), 8_000);
}

#[test]
fn unchanged_file_writes_zero_rows() {
    let r = rig();
    r.write("f.md", "# A\none\n# B\ntwo\n");
    let first = r.index(true);
    assert!(first.contains(&"markdown: 2 rows".to_string()), "{first:?}");
    let second = r.index(false);
    assert!(second.contains(&"markdown: 0 rows".to_string()), "{second:?}");
}
