use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::memory::check::run_checks;
use teff_core::memory::dig::{Ladder, Step};
use teff_core::memory::recall::{Filters, Query, RecallIndex, sources};
use teff_store::Db;

fn git(root: &Path, args: &[&str]) -> String {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let output = runtime.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(5),
            tokio::process::Command::new("git")
                .args(args)
                .current_dir(root)
                .env("GIT_TERMINAL_PROMPT", "0")
                .kill_on_drop(true)
                .output(),
        )
        .await
        .unwrap()
        .unwrap()
    });
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn fixture() -> (tempfile::TempDir, Arc<Db>, Settings) {
    let root = tempfile::tempdir().unwrap();
    for args in [
        vec!["init", "--quiet"],
        vec!["config", "--local", "user.name", "Fixture"],
        vec!["config", "--local", "user.email", "fixture@example.test"],
        vec!["config", "--local", "core.autocrlf", "false"],
        vec!["config", "--local", "commit.gpgsign", "false"],
        vec!["config", "--local", "core.hooksPath", "/dev/null"],
    ] {
        git(root.path(), &args);
    }
    let db = Arc::new(Db::open(&root.path().join("teff.db")).unwrap());
    (root, db, settings())
}

fn settings() -> Settings {
    Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    }
}

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

fn commit(root: &Path, paths: &[&str], subject: &str) -> String {
    let mut args = vec!["add", "--"];
    args.extend(paths);
    git(root, &args);
    git(root, &["commit", "--quiet", "-m", subject]);
    git(root, &["rev-parse", "HEAD"]).trim().to_string()
}

fn find(index: &RecallIndex, word: &str) -> Vec<String> {
    index
        .query(&Query {
            words: vec![word.into()],
            limit: 100,
            content_only: false,
            ..Query::default()
        })
        .unwrap()
        .into_iter()
        .map(|hit| hit.id)
        .collect()
}

#[test]
fn standard_preset_indexes_the_configured_adr_folder() {
    let (root, db, mut settings) = fixture();
    let preset = teff_core::config::schema::presets::load("standard").unwrap();
    settings.config = serde_json::from_value(serde_json::to_value(preset.config).unwrap()).unwrap();
    settings.workflow.waves.adr_dir = "architecture/decisions".into();
    write(
        root.path(),
        "architecture/decisions/0019-search.md",
        "# Copper rationale\n",
    );
    let index = RecallIndex::new(db, settings.config.memory.recall.weights);
    sources::reindex_all(&index, root.path(), &settings, true).unwrap();
    let found = find(&index, "rationale");
    assert!(found.contains(&"md:architecture/decisions/0019-search.md#copper-rationale".to_string()), "{found:?}");
    assert!(found.contains(&"adr:0019".to_string()), "{found:?}");
}

#[test]
fn markdown_globs_index_descriptions_headings_dates_and_superseded_links() {
    let (root, db, mut settings) = fixture();
    write(root.path(), "TEFF.md", "# Workspace handbook\nintro");
    write(
        root.path(),
        "docs/decisions/0019-index.md",
        "---\ndescription: 'Copper recall index'\nmodified: 2020-01-01\n---\n# Other heading\nSuperseded by [0020](0020-search.md)\n",
    );
    write(root.path(), "records/entry.md", "# Handoff ledger\nbody");
    write(root.path(), "private/hidden.md", "# Hidden needle\n");
    commit(
        root.path(),
        &["TEFF.md", "docs", "records", "private"],
        "docs: add decisions",
    );
    settings
        .config
        .memory
        .sources
        .markdown
        .push("records/**/*.md".into());
    let index = RecallIndex::new(db.clone(), settings.config.memory.recall.weights);
    let report = sources::reindex_all(&index, root.path(), &settings, true).unwrap();
    assert!(report.lines.contains(&"markdown: 3 rows".into()));
    let copper = find(&index, "Copper");
    assert!(copper.contains(&"md:docs/decisions/0019-index.md#other-heading".to_string()), "{copper:?}");
    assert!(copper.contains(&"adr:0019".to_string()), "{copper:?}");
    assert_eq!(find(&index, "ledger"), ["md:records/entry.md#handoff-ledger"]);
    assert!(!find(&index, "Hidden").contains(&"md:private/hidden.md".to_string()));
    db.flush().unwrap();
    let (line, at, meta, end): (String, i64, String, Option<i64>) = db.read(|c| {
        Ok(c.query_row("SELECT line, at, keys_meta, valid_to FROM recall_rows WHERE id = 'md:docs/decisions/0019-index.md#other-heading'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?)
    }).unwrap();
    assert_eq!(line, "Other heading");
    assert!(meta.contains("fm.description:Copper_recall_index"));
    let modified = std::fs::metadata(root.path().join("docs/decisions/0019-index.md"))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    assert_eq!(at, modified);
    assert!(meta.contains("superseded:0020-search.md"));
    assert_eq!(end, Some(at));
    let report = run_checks(&db, root.path()).unwrap();
    let stale = report
        .lines
        .iter()
        .find(|line| line.name == "markdown_summary_stale")
        .unwrap();
    assert_eq!(stale.ids, ["md:docs/decisions/0019-index.md"]);
}

#[test]
fn git_incremental_rows_include_external_commits_paths_and_late_lineage() {
    let (root, db, settings) = fixture();
    write(root.path(), "src/lib.rs", "pub fn copper() {}\n");
    let first = commit(root.path(), &["src"], "feat: copper search");
    let index = RecallIndex::new(db.clone(), settings.config.memory.recall.weights);
    let report = sources::reindex_all(&index, root.path(), &settings, false).unwrap();
    assert!(report.lines.contains(&"git: 1 rows".into()));
    let id = format!("commit:{}", &first[..8]);
    assert_eq!(find(&index, "copper"), std::slice::from_ref(&id));
    let hits = index
        .query(&Query {
            filters: Filters {
                path: Some("src/lib.rs".into()),
                ..Filters::default()
            },
            limit: 10,
            ..Query::default()
        })
        .unwrap();
    assert_eq!(hits[0].id, id);
    let sha = first.clone();
    db.write(move |tx| {
        tx.execute_batch("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('agent-session', 'builder', 'build', 'text', 1, 1)")?;
        tx.execute("INSERT INTO commits (sha, subject, run_id, session_id, paths, at) VALUES (?1, 'feat: copper search', 'r7', 'agent-session', '[\"src/lib.rs\"]', 1)", [sha])?;
        Ok(())
    }).unwrap();
    let report = sources::reindex_all(&index, root.path(), &settings, false).unwrap();
    assert!(report.lines.contains(&"git: 0 rows".into()));
    let hits = index
        .query(&Query {
            filters: Filters {
                run: Some("r7".into()),
                ..Filters::default()
            },
            ..Query::default()
        })
        .unwrap();
    assert_eq!(hits[0].id, id);
    db.flush().unwrap();
    let meta: String = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT keys_meta FROM recall_rows WHERE id = ?1",
                [&id],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(meta.contains("agent:agent-session"));
    assert!(meta.contains("role:builder"));
    write(
        root.path(),
        "src/lib.rs",
        "pub fn copper() {}\npub fn zinc() {}\n",
    );
    let second = commit(root.path(), &["src"], "feat: zinc search");
    let report = sources::reindex_all(&index, root.path(), &settings, false).unwrap();
    assert!(report.lines.contains(&"git: 1 rows".into()));
    assert_eq!(find(&index, "zinc"), [format!("commit:{}", &second[..8])]);
    sources::reindex_all(&index, root.path(), &settings, true).unwrap();
    assert_eq!(find(&index, "copper"), [id]);
    assert_eq!(find(&index, "zinc"), [format!("commit:{}", &second[..8])]);
}

#[test]
fn markdown_incremental_updates_removed_files_and_full_rebuilds_every_store() {
    let (root, db, settings) = fixture();
    write(root.path(), "docs/notes.md", "# Copper guide\nold body\n");
    commit(root.path(), &["docs"], "docs: add guide");
    db.write(|tx| {
        tx.execute_batch("INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s', 'main', 'build', 'text', 1, 1);
            INSERT INTO decisions (id, session_id, turn, input, understanding, created_at, updated_at) VALUES ('d', 's', 1, 'request', 'Saturn decision', 1, 1);
            INSERT INTO memories (id, content, type, sources, created_at, updated_at) VALUES ('m', 'Jupiter memory', 'fact', '[\"dec:d\"]', 1, 1);
            INSERT INTO turn_summaries (session_id, turn, status, summary, model, created_at) VALUES ('s', 1, 'INFO', 'Neptune turn', 'utility', 1)")?;
        Ok(())
    }).unwrap();
    let index = RecallIndex::new(db.clone(), settings.config.memory.recall.weights);
    sources::reindex_all(&index, root.path(), &settings, true).unwrap();
    let report = sources::reindex_all(&index, root.path(), &settings, false).unwrap();
    assert!(report.lines.contains(&"markdown: 0 rows".into()));
    write(
        root.path(),
        "docs/notes.md",
        "---\ndescription: Silver guide\n---\n# New heading\nnew body\n",
    );
    sources::reindex_all(&index, root.path(), &settings, false).unwrap();
    assert_eq!(find(&index, "Silver"), ["md:docs/notes.md#new-heading"]);
    std::fs::remove_file(root.path().join("docs/notes.md")).unwrap();
    sources::reindex_all(&index, root.path(), &settings, false).unwrap();
    assert!(find(&index, "Silver").is_empty());
    db.write(|tx| {
        tx.execute("DELETE FROM recall_rows", [])?;
        Ok(())
    })
    .unwrap();
    sources::reindex_all(&index, root.path(), &settings, true).unwrap();
    assert_eq!(find(&index, "Saturn"), ["dec:d"]);
    assert_eq!(find(&index, "Jupiter"), ["mem:m"]);
    assert_eq!(find(&index, "Neptune"), ["turn:s:1"]);
}

#[test]
fn dig_runs_six_steps_in_order_with_bounded_lines_and_filters() {
    let (root, _db, _settings) = fixture();
    let body = format!("pub fn copper() {{\n{}\n}}\n", "    // body\n".repeat(30));
    write(root.path(), "src/lib.rs", &body);
    let first = commit(root.path(), &["src"], "feat: copper function");
    write(root.path(), "src/lib.rs", &body.replace("body", "expanded"));
    commit(root.path(), &["src"], "fix: expand function");
    let ladder = Ladder::new(root.path().into());
    for target in ["src/lib.rs", "copper", "copper:src/lib.rs"] {
        let steps = ladder.run(target, None, Some("copper")).unwrap();
        assert_eq!(
            steps.iter().map(|r| r.step).collect::<Vec<_>>(),
            [
                Step::Grep,
                Step::Pickaxe,
                Step::Regex,
                Step::LineLog,
                Step::Follow,
                Step::Blame
            ]
        );
        assert!(steps.iter().all(|step| step.lines.len() <= 20));
        assert!(steps[0].lines.iter().any(|line| line.contains(&first[..7])));
        if target != "src/lib.rs" {
            assert!(
                steps[1]
                    .lines
                    .iter()
                    .any(|line| line.contains("src/lib.rs"))
            );
        }
        assert!(
            steps[3].lines.iter().any(|line| line.contains("copper")),
            "{:?}",
            steps[3]
        );
        assert!(!steps[4].lines.is_empty());
        assert_eq!(steps[5].lines.len(), 20);
        assert!(!steps[5].lines[0].starts_with("error:"));
    }
    let steps = ladder
        .run("src/lib.rs", Some("2999-01-01"), Some("absent"))
        .unwrap();
    assert!(steps[..3].iter().all(|step| step.lines.is_empty()));
    let missing = ladder.run("unknown_symbol", None, None).unwrap();
    assert!(missing[3].lines[0].starts_with("unavailable:"));
}

#[tokio::test]
async fn session_index_returns_immediately_and_finishes_in_background() {
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "docs/note.md", "# Background copper\n");
    let db = Arc::new(Db::open(&root.path().join("teff.db")).unwrap());
    let settings = Arc::new(settings());
    let started = Instant::now();
    sources::start_index(db.clone(), root.path().into(), settings.clone());
    assert!(started.elapsed() < Duration::from_millis(100));
    let index = RecallIndex::new(db.clone(), settings.config.memory.recall.weights);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if !find(&index, "Background").is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    db.write(|tx| {
        tx.execute("DROP TABLE decisions", [])?;
        Ok(())
    })
    .unwrap();
    sources::start_index(db, root.path().into(), settings);
}

#[test]
fn empty_repo_and_non_git_roots_are_safe_sources() {
    let (root, db, settings) = fixture();
    let index = RecallIndex::new(db, settings.config.memory.recall.weights);
    let report = sources::reindex_all(&index, root.path(), &settings, false).unwrap();
    assert!(report.lines.contains(&"git: 0 rows".into()));
    let plain = tempfile::tempdir().unwrap();
    write(plain.path(), "TEFF.md", "# Plain handbook\n");
    sources::reindex_all(&index, plain.path(), &settings, true).unwrap();
    assert_eq!(find(&index, "handbook"), ["md:TEFF.md#plain-handbook"]);
}

#[test]
fn a_markdown_file_that_cannot_be_read_is_skipped_and_named_while_the_rest_is_indexed() {
    let (root, db, mut settings) = fixture();
    settings.config.memory.sources.markdown.push("records/**/*.md".into());
    write(root.path(), "records/good.md", "# Copper ledger\n");
    std::fs::write(root.path().join("records/notes.md"), [b'#', b' ', b'c', b'a', b'f', 0xE9, b'\n']).unwrap();
    let index = RecallIndex::new(db, settings.config.memory.recall.weights);
    for full in [true, false] {
        let report = sources::reindex_all(&index, root.path(), &settings, full).unwrap();
        let skipped: Vec<_> = report.lines.iter().filter(|l| l.starts_with("markdown: skipped")).collect();
        assert_eq!(skipped.len(), 1, "full {full}: {:?}", report.lines);
        assert!(skipped[0].contains("records/notes.md"), "{skipped:?}");
        assert_eq!(find(&index, "ledger"), ["md:records/good.md#copper-ledger"], "full {full}");
    }
}
