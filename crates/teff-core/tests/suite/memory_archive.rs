use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use teff_core::config::{ArchiveConfig, Config, Instructions, Settings, TrustState, Workflow};
use teff_core::memory::archive::{Archiver, read_entry, start_due, zipper};
use teff_core::memory::VerifyState;
use teff_core::memory::dig::{Ladder, Step};
use teff_core::memory::verify::Verifier;
use teff_core::memory::recall::{Query, RecallIndex};
use teff_core::memory::tools::MemoryTools;
use teff_core::protocol::Event;
use teff_store::Db;

const DAY: u64 = 86_400;

struct Fx {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    library: PathBuf,
    db: Arc<Db>,
}

fn git(root: &Path, args: &[&str]) -> String {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let output = runtime.block_on(async {
        tokio::time::timeout(
            Duration::from_secs(10),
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
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

/// A project root (a git repository when `repo`) and a library folder with its database.
fn fixture(repo: bool) -> Fx {
    let tmp = tempfile::tempdir().unwrap();
    let base = teff_store::project::canonical(tmp.path()).unwrap();
    let (root, library) = (base.join("project"), base.join("library"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(library.join("handoffs")).unwrap();
    if repo {
        for args in [
            vec!["init", "--quiet"],
            vec!["config", "--local", "user.name", "Fixture"],
            vec!["config", "--local", "user.email", "fixture@example.test"],
            vec!["config", "--local", "commit.gpgsign", "false"],
            vec!["config", "--local", "core.autocrlf", "false"],
        ] {
            git(&root, &args);
        }
    }
    let db = Arc::new(Db::open(&library.join("teff.db")).unwrap());
    Fx { _tmp: tmp, root, library, db }
}

fn settings(edit: impl FnOnce(&mut ArchiveConfig)) -> Arc<Settings> {
    let mut settings = Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    };
    edit(&mut settings.config.memory.archive);
    Arc::new(settings)
}

fn archiver(fx: &Fx, edit: impl FnOnce(&mut ArchiveConfig)) -> Archiver {
    Archiver::new(fx.db.clone(), fx.root.clone(), fx.library.clone(), settings(edit))
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn age(path: &Path, days: u64) -> SystemTime {
    let time = SystemTime::now() - Duration::from_secs(days * DAY);
    OpenOptions::new().write(true).open(path).unwrap().set_modified(time).unwrap();
    time
}

fn day(time: SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(time).format("%Y-%m-%d").to_string()
}

fn commit(root: &Path, paths: &[&str], subject: &str) {
    let mut args = vec!["add", "--"];
    args.extend(paths);
    git(root, &args);
    git(root, &["commit", "--quiet", "-m", subject]);
}

fn zips(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|read| read.filter_map(|e| e.ok().map(|e| e.path())).collect())
        .unwrap_or_default();
    found.retain(|p| p.extension().is_some_and(|x| x == "zip"));
    found.sort();
    found
}

fn entries(zip: &Path) -> BTreeMap<String, String> {
    let mut archive = zip::ZipArchive::new(File::open(zip).unwrap()).unwrap();
    let mut map = BTreeMap::new();
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        map.insert(file.name().to_string(), text);
    }
    map
}

fn find(db: &Arc<Db>, word: &str) -> Vec<String> {
    RecallIndex::new(db.clone(), Config::default().memory.recall.weights)
        .query(&Query { words: vec![word.into()], limit: 50, ..Query::default() })
        .unwrap()
        .into_iter()
        .map(|hit| hit.id)
        .collect()
}

fn lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path).unwrap().lines().filter(|l| l.starts_with("- ")).map(str::to_string).collect()
}

#[test]
fn config_defaults_match_the_spec() {
    let config = ArchiveConfig::default();
    assert!(config.enabled);
    assert_eq!(config.after_days, 30);
    assert!(config.roots.is_empty());
    assert!(!config.db_rows);
    assert!(config.out.is_empty() && config.compiled.is_empty());
    assert!(!config.tracked);
}

#[test]
fn old_files_go_into_a_named_zip_that_is_checked_before_originals_are_deleted() {
    let fx = fixture(false);
    let old = fx.library.join("handoffs/old.md");
    let older = fx.library.join("handoffs/nested/older.md");
    let fresh = fx.library.join("handoffs/fresh.md");
    write(&old, "# Old handoff\nzeppelin notes\n");
    write(&older, "# Older handoff\n");
    write(&fresh, "# Fresh handoff\n");
    let (t_old, t_older) = (age(&old, 35), age(&older, 40));
    age(&fresh, 1);

    let archiver = archiver(&fx, |_| {});
    let dry = archiver.run(true, true).unwrap();
    assert!(dry.zip.is_none());
    assert_eq!(dry.files.len(), 2);
    assert!(dry.lines.iter().any(|l| l.contains("would archive") && l.contains("old.md")), "{:?}", dry.lines);
    assert!(old.exists() && older.exists() && zips(&fx.library.join("archive")).is_empty());

    let report = archiver.run(false, true).unwrap();
    let zip = report.zip.clone().expect("a zip was written");
    let expected = format!("memory-{}_{}.zip", day(t_older), day(t_old));
    assert_eq!(zip.file_name().unwrap().to_string_lossy(), expected);
    assert_eq!(zip.parent().unwrap(), fx.library.join("archive"));
    assert!(!old.exists() && !older.exists(), "originals are deleted after the check");
    assert!(fresh.exists(), "a file newer than after_days stays");
    let content = entries(&zip);
    assert_eq!(content.len(), 2);
    assert!(content["library/handoffs/old.md"].contains("zeppelin"));
    assert_eq!(content["library/handoffs/nested/older.md"], "# Older handoff\n");

    let again = archiver.run(false, false).unwrap();
    assert!(again.zip.is_none() && again.lines.iter().any(|l| l.contains("not due")), "{:?}", again.lines);
}

#[test]
fn after_days_is_clamped_and_disabled_archive_does_nothing() {
    let fx = fixture(false);
    let file = fx.library.join("handoffs/a.md");
    write(&file, "# A\n");
    age(&file, 2);
    let off = archiver(&fx, |c| c.enabled = false).run(false, true).unwrap();
    assert!(off.zip.is_none() && file.exists());
    let clamped = archiver(&fx, |c| c.after_days = 0).run(false, true).unwrap();
    assert!(clamped.zip.is_some() && !file.exists(), "0 days is read as 1 day");
    let kept = fx.library.join("handoffs/b.md");
    write(&kept, "# B\n");
    age(&kept, 10);
    assert!(archiver(&fx, |c| c.after_days = 3650).run(false, true).unwrap().zip.is_none());
    assert!(kept.exists());
}

#[test]
fn a_failed_zip_check_deletes_nothing() {
    let fx = fixture(false);
    let file = fx.library.join("handoffs/old.md");
    write(&file, "# Old\nquokka\n");
    age(&file, 40);

    let mut broken = archiver(&fx, |_| {});
    broken.after_write = Some(Box::new(|zip| {
        let len = std::fs::metadata(zip).unwrap().len();
        OpenOptions::new().write(true).open(zip).unwrap().set_len(len / 2).unwrap();
    }));
    assert!(broken.run(false, true).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "# Old\nquokka\n");
    assert!(zips(&fx.library.join("archive")).is_empty(), "a zip that failed its check is removed");
    assert!(find(&fx.db, "quokka").is_empty(), "no recall row points at the failed zip");
    assert!(!fx.library.join("archive/compiled").exists());

    // a zip that cannot be written at all (the out folder is a file)
    let blocker = fx.root.join("blocker");
    write(&blocker, "x");
    let unwritable = archiver(&fx, |c| c.out = "blocker/zips".into());
    assert!(unwritable.run(false, true).is_err());
    assert!(file.exists());

    // and the next healthy run still archives it
    let healthy = archiver(&fx, |_| {}).run(false, true).unwrap();
    assert!(healthy.zip.is_some() && !file.exists());
}

#[test]
fn verify_rejects_a_truncated_zip_and_wrong_expectations() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = teff_store::project::canonical(tmp.path()).unwrap();
    let source = dir.join("a.txt");
    write(&source, "alpha beta gamma ".repeat(200).as_str());
    let items = [zipper::Item { name: "a.txt".into(), path: source.clone(), modified_ms: 0 }];
    let zip = dir.join("t.zip");
    let written = zipper::write(&zip, &items).unwrap();
    zipper::verify(&zip, &written).unwrap();
    assert!(zipper::write(&zip, &items).is_err(), "an existing zip is never replaced");

    let mut wrong = written.clone();
    wrong[0].crc ^= 1;
    assert!(zipper::verify(&zip, &wrong).is_err());
    let mut wrong = written.clone();
    wrong[0].len += 1;
    assert!(zipper::verify(&zip, &wrong).is_err());
    assert!(zipper::verify(&zip, &[]).is_err(), "an extra entry is a failure");

    let len = std::fs::metadata(&zip).unwrap().len();
    OpenOptions::new().write(true).open(&zip).unwrap().set_len(len / 2).unwrap();
    assert!(zipper::verify(&zip, &written).is_err());
}

#[test]
fn recall_finds_an_archived_file_and_show_reads_it_from_the_zip() {
    let fx = fixture(false);
    let file = fx.library.join("handoffs/old.md");
    write(&file, "# Handoff about the narwhal migration\nthe full body text\n");
    age(&file, 45);
    let report = archiver(&fx, |_| {}).run(false, true).unwrap();
    let zip = report.zip.unwrap();
    assert!(!file.exists());

    let id = format!("archive:{}!library/handoffs/old.md", zip.file_name().unwrap().to_string_lossy());
    assert_eq!(find(&fx.db, "narwhal"), std::slice::from_ref(&id));

    let shown_settings = settings(|_| {});
    let shown = MemoryTools::new(fx.db.clone(), fx.root.clone(), shown_settings).show(&id, false).unwrap();
    assert!(shown.contains("the full body text"), "{shown}");
    assert!(shown.contains("verify: verified"), "{shown}");
    assert_eq!(read_entry(&fx.library, &id).unwrap().unwrap(), "# Handoff about the narwhal migration\nthe full body text\n");
    assert_eq!(read_entry(&fx.library, "md:docs/a.md").unwrap(), None);
    assert!(read_entry(&fx.library, "archive:../x.zip!a").is_err());
    assert!(read_entry(&fx.library, "archive:memory-none.zip!a").is_err());

    // the zip is gone: show says so and keeps the row's text
    std::fs::remove_file(&zip).unwrap();
    let missing = MemoryTools::new(fx.db.clone(), fx.root.clone(), settings(|_| {})).show(&id, false).unwrap();
    assert!(missing.contains("archive entry unavailable"), "{missing}");
}

#[test]
fn compiled_files_hold_one_cited_line_per_item_and_grow_incrementally() {
    let fx = fixture(false);
    let handoffs = fx.library.join("handoffs");
    let (decision, failure, plain) =
        (handoffs.join("decision-cache.md"), handoffs.join("run-record.md"), handoffs.join("notes.md"));
    write(&decision, &format!("# Cache decision {}\n", "long ".repeat(80)));
    write(&failure, "# Run\nBLOCKED: no registry\n");
    write(&plain, "---\ndescription: Plain notes\n---\nbody\n");
    for (file, days) in [(&decision, 50), (&failure, 49), (&plain, 48)] {
        age(file, days);
    }
    let first = archiver(&fx, |_| {}).run(false, true).unwrap();
    let zip = first.zip.unwrap();
    let token = zip.file_name().unwrap().to_string_lossy().to_string();
    let compiled = fx.library.join("archive/compiled");
    for name in ["decisions.md", "failures.md", "timeline.md", "index.md"] {
        assert!(compiled.join(name).is_file(), "{name}");
        for line in lines(&compiled.join(name)) {
            assert!(line.chars().count() <= 200, "{line}");
            assert!(line.ends_with(']') && line.contains("[archive:"), "{line}");
        }
    }
    assert_eq!(lines(&compiled.join("timeline.md")).len(), 3);
    assert_eq!(lines(&compiled.join("index.md")).len(), 3);
    let decisions = lines(&compiled.join("decisions.md"));
    assert_eq!(decisions.len(), 1);
    assert!(decisions[0].contains(&format!("[archive:{token}!library/handoffs/decision-cache.md]")), "{decisions:?}");
    let failures = lines(&compiled.join("failures.md"));
    assert_eq!(failures.len(), 1);
    assert!(failures[0].contains("run-record.md"));
    assert!(lines(&compiled.join("timeline.md")).iter().any(|l| l.contains("Plain notes")));

    // a later run adds its lines and keeps the old ones, without duplicates
    let later = handoffs.join("later.md");
    write(&later, "# Later\n");
    age(&later, 44);
    archiver(&fx, |_| {}).run(false, true).unwrap();
    let timeline = lines(&compiled.join("timeline.md"));
    assert_eq!(timeline.len(), 4, "{timeline:?}");
    let mut unique = timeline.clone();
    unique.dedup();
    assert_eq!(unique.len(), timeline.len());
    assert_eq!(zips(&fx.library.join("archive")).len(), 2);
}

fn insert_raw_rows(db: &Arc<Db>, old: i64, new: i64) {
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO sessions (id, role, mode, output_style, created_at, updated_at) VALUES ('s1', 'orchestrator', 'default', 'default', ?1, ?1)",
            [old],
        )?;
        for (id, at) in [("m_old", old), ("m_new", new)] {
            tx.execute(
                "INSERT INTO messages (id, session_id, turn, seq, role, content, created_at) VALUES (?1, 's1', 1, ?3, 'user', ?1, ?2)",
                rusqlite::params![id, at, if id == "m_old" { 1 } else { 2 }],
            )?;
        }
        for (id, at, seq) in [("f_old", old, 1), ("f_new", new, 2)] {
            tx.execute(
                "INSERT INTO turn_facts (id, session_id, turn, seq, kind, created_at) VALUES (?1, 's1', 1, ?3, 'tool', ?2)",
                rusqlite::params![id, at, seq],
            )?;
        }
        for (id, at, message) in [("t_old", old, None), ("t_new", new, Some("m_old"))] {
            tx.execute(
                "INSERT INTO tool_calls (id, session_id, message_id, turn, tool, input, status, created_at) VALUES (?1, 's1', ?3, 1, 'read', '{}', 'ok', ?2)",
                rusqlite::params![id, at, message],
            )?;
        }
        tx.execute(
            "INSERT INTO decisions (id, session_id, turn, input, understanding, created_at, updated_at) VALUES ('d1', 's1', 1, 'use sqlite', 'Use sqlite for the index', ?1, ?1)",
            [old],
        )?;
        tx.execute(
            "INSERT INTO turn_summaries (session_id, turn, status, summary, created_at) VALUES ('s1', 1, 'FAILURE', 'The build failed on lint', ?1)",
            [old],
        )?;
        Ok(())
    })
    .unwrap();
}

fn count(db: &Arc<Db>, sql: &str) -> i64 {
    db.read(|c| Ok(c.query_row(sql, [], |r| r.get(0))?)).unwrap()
}

#[test]
fn db_rows_are_exported_and_deleted_after_the_check_and_decisions_stay() {
    let fx = fixture(false);
    let now = chrono::Utc::now().timestamp_millis();
    insert_raw_rows(&fx.db, now - 40 * 86_400_000, now - 86_400_000);
    fx.db.flush().unwrap();

    // without db_rows nothing leaves the database
    let off = archiver(&fx, |_| {}).run(false, true).unwrap();
    assert!(off.zip.is_none());
    assert_eq!(count(&fx.db, "SELECT count(*) FROM tool_calls"), 2);

    let report = archiver(&fx, |c| c.db_rows = true).run(false, true).unwrap();
    let zip = report.zip.expect("rows were exported");
    let content = entries(&zip);
    assert!(content["db/tool_calls.jsonl"].contains("\"t_old\"") && !content["db/tool_calls.jsonl"].contains("t_new"));
    assert!(content["db/turn_facts.jsonl"].contains("\"f_old\""));
    assert!(!content.contains_key("db/messages.jsonl"), "a message a newer tool call points at is not exported");
    assert_eq!(count(&fx.db, "SELECT count(*) FROM tool_calls WHERE id = 't_old'"), 0);
    assert_eq!(count(&fx.db, "SELECT count(*) FROM tool_calls WHERE id = 't_new'"), 1);
    assert_eq!(count(&fx.db, "SELECT count(*) FROM turn_facts WHERE id = 'f_old'"), 0);
    assert_eq!(count(&fx.db, "SELECT count(*) FROM turn_facts WHERE id = 'f_new'"), 1);
    // an old message that a newer tool call still points at stays
    assert_eq!(count(&fx.db, "SELECT count(*) FROM messages WHERE id = 'm_old'"), 1);
    assert_eq!(count(&fx.db, "SELECT count(*) FROM messages WHERE id = 'm_new'"), 1);
    // never deleted: decisions and their recall rows
    assert_eq!(count(&fx.db, "SELECT count(*) FROM decisions"), 1);
    assert_eq!(count(&fx.db, "SELECT count(*) FROM recall_rows WHERE id = 'dec:d1'"), 1);
    // compiled lines cite database ids
    let compiled = fx.library.join("archive/compiled");
    assert!(lines(&compiled.join("decisions.md")).iter().any(|l| l.ends_with("[dec:d1]")));
    assert!(lines(&compiled.join("failures.md")).iter().any(|l| l.ends_with("[turn:s1:1]")));
    assert!(lines(&compiled.join("timeline.md")).iter().any(|l| l.contains("db/tool_calls.jsonl")));
}

#[test]
fn a_failed_check_keeps_database_rows_too() {
    let fx = fixture(false);
    let now = chrono::Utc::now().timestamp_millis();
    insert_raw_rows(&fx.db, now - 40 * 86_400_000, now - 86_400_000);
    let mut broken = archiver(&fx, |c| c.db_rows = true);
    broken.after_write = Some(Box::new(|zip| {
        let len = std::fs::metadata(zip).unwrap().len();
        OpenOptions::new().write(true).open(zip).unwrap().set_len(len / 2).unwrap();
    }));
    assert!(broken.run(false, true).is_err());
    assert_eq!(count(&fx.db, "SELECT count(*) FROM tool_calls"), 2);
    assert_eq!(count(&fx.db, "SELECT count(*) FROM turn_facts"), 2);
    assert_eq!(count(&fx.db, "SELECT count(*) FROM messages"), 2);
}

#[test]
fn repository_files_move_only_under_listed_roots_and_never_when_tracked_and_clean() {
    let fx = fixture(true);
    let root = &fx.root;
    write(&root.join(".memory/runs/tracked.md"), "# Tracked run\n");
    write(&root.join(".memory/runs/dirty.md"), "# Dirty run\n");
    write(&root.join("docs/old.md"), "# Unlisted doc\n");
    commit(root, &[".memory/runs/tracked.md", ".memory/runs/dirty.md", "docs/old.md"], "add files");
    write(&root.join(".memory/runs/dirty.md"), "# Dirty run edited\n");
    write(&root.join(".memory/runs/untracked.md"), "# Untracked run\n");
    for path in [".memory/runs/tracked.md", ".memory/runs/dirty.md", ".memory/runs/untracked.md", "docs/old.md"] {
        age(&root.join(path), 60);
    }

    // empty roots never reach into the repository
    let nothing = archiver(&fx, |_| {}).run(false, true).unwrap();
    assert!(nothing.zip.is_none());
    assert!(root.join("docs/old.md").exists() && root.join(".memory/runs/untracked.md").exists());

    let roots = |c: &mut ArchiveConfig| c.roots = vec![".memory/runs/**".into(), "missing/**".into()];
    let dry = archiver(&fx, roots).run(true, true).unwrap();
    let listed: Vec<String> = dry.files.iter().map(|p| std::fs::canonicalize(p).unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(listed.len(), 2, "{:?}", dry.lines);
    let expect = |name: &str| std::fs::canonicalize(root.join(name)).unwrap().to_string_lossy().into_owned();
    assert!(listed.contains(&expect(".memory/runs/dirty.md")) && listed.contains(&expect(".memory/runs/untracked.md")));

    let report = archiver(&fx, roots).run(false, true).unwrap();
    let zip = report.zip.unwrap();
    assert_eq!(entries(&zip).keys().cloned().collect::<Vec<_>>(), [".memory/runs/dirty.md", ".memory/runs/untracked.md"]);
    assert!(root.join(".memory/runs/tracked.md").exists(), "tracked and clean in HEAD stays");
    assert!(root.join("docs/old.md").exists(), "a file outside the listed roots stays");
    assert!(!root.join(".memory/runs/dirty.md").exists() && !root.join(".memory/runs/untracked.md").exists());

    // with tracked = true the clean tracked file goes too
    let everything = archiver(&fx, |c| {
        c.roots = vec![".memory/runs/".into()];
        c.tracked = true;
    })
    .run(false, true)
    .unwrap();
    assert!(everything.zip.is_some());
    assert!(!root.join(".memory/runs/tracked.md").exists());
    assert!(root.join("docs/old.md").exists());
}

#[test]
fn the_dig_ladder_starts_with_the_archive_step() {
    let fx = fixture(true);
    let file = fx.library.join("handoffs/old.md");
    write(&file, "# Old\nthe marmoset decision\n");
    age(&file, 40);
    let zip = archiver(&fx, |_| {}).run(false, true).unwrap().zip.unwrap();
    let mut ladder = Ladder::new(fx.root.clone());
    ladder.archive = Some(fx.library.join("archive"));
    let steps = ladder.run("marmoset", None, None).unwrap();
    assert_eq!(steps[0].step, Step::Archive);
    let name = zip.file_name().unwrap().to_string_lossy().to_string();
    assert!(steps[0].lines[0].starts_with(&format!("archive:{name}!library/handoffs/old.md")), "{:?}", steps[0].lines);
    assert_eq!(steps.len(), 7);
    assert_eq!(steps[1].step, Step::Grep);
    ladder.archive = None;
    assert_eq!(ladder.run("marmoset", None, None).unwrap()[0].step, Step::Grep);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_start_archives_in_the_background_with_a_status_line() {
    let fx = fixture(false);
    let file = fx.library.join("handoffs/old.md");
    write(&file, "# Old\n");
    age(&file, 40);
    let (events, mut receiver) = tokio::sync::mpsc::channel(8);
    start_due(fx.db.clone(), fx.root.clone(), fx.library.clone(), settings(|_| {}), events);
    let event = tokio::time::timeout(Duration::from_secs(20), receiver.recv()).await.unwrap().unwrap();
    match event {
        Event::StatusNote { key, text } => {
            assert_eq!(key, "archive");
            assert_eq!(text, "archiving 1 files");
        }
        other => panic!("{other:?}"),
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    while file.exists() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!file.exists());
    assert_eq!(zips(&fx.library.join("archive")).len(), 1);

    // disabled: nothing is sent
    let (events, mut receiver) = tokio::sync::mpsc::channel(8);
    start_due(fx.db.clone(), fx.root.clone(), fx.library.clone(), settings(|c| c.enabled = false), events);
    assert!(tokio::time::timeout(Duration::from_millis(300), receiver.recv()).await.unwrap().is_none());
}

fn verify_column(db: &Arc<Db>, id: &str) -> String {
    let id = id.to_string();
    db.read(move |c| Ok(c.query_row("SELECT verify FROM recall_rows WHERE id = ?1", [&id], |r| r.get(0))?)).unwrap()
}

#[test]
fn an_archived_id_verifies_fresh_and_is_not_written_back_stale() {
    let fx = fixture(true);
    let file = fx.library.join("handoffs/old.md");
    write(&file, "# Handoff about the narwhal migration\n");
    age(&file, 45);
    let zip = archiver(&fx, |_| {}).run(false, true).unwrap().zip.unwrap();
    let token = zip.file_name().unwrap().to_string_lossy().to_string();
    let id = format!("archive:{token}!library/handoffs/old.md");
    let verifier = Verifier::new(fx.db.clone(), fx.root.clone());

    assert_eq!(verifier.check_id(&id).unwrap(), VerifyState::Verified);
    assert_ne!(verify_column(&fx.db, &id), "stale");

    // the zip is there but the entry is not: stale
    let missing = format!("archive:{token}!library/handoffs/none.md");
    assert_eq!(verifier.check_id(&missing).unwrap(), VerifyState::Stale);

    // the zip cannot be read: no verdict, never stale
    std::fs::remove_file(&zip).unwrap();
    assert_ne!(verifier.check_id(&id).unwrap(), VerifyState::Stale);
    assert_ne!(verify_column(&fx.db, &id), "stale");
}

#[test]
fn a_gitignored_file_is_archived_not_kept_as_tracked() {
    let fx = fixture(true);
    let root = &fx.root;
    write(&root.join(".gitignore"), ".memory/runs/\n");
    commit(root, &[".gitignore"], "ignore runs");
    write(&root.join(".memory/runs/ignored.md"), "# Ignored run\n");
    age(&root.join(".memory/runs/ignored.md"), 60);
    let report = archiver(&fx, |c| c.roots = vec![".memory/runs/**".into()]).run(false, true).unwrap();
    assert_eq!(entries(&report.zip.unwrap()).keys().cloned().collect::<Vec<_>>(), [".memory/runs/ignored.md"]);
    assert!(!root.join(".memory/runs/ignored.md").exists());
}

#[test]
fn a_project_inside_a_larger_repository_keeps_its_clean_tracked_files() {
    let fx = fixture(true);
    let sub = fx.root.join("sub");
    write(&sub.join(".memory/runs/tracked.md"), "# Tracked run\n");
    write(&sub.join(".memory/runs/untracked.md"), "# Untracked run\n");
    commit(&fx.root, &["sub/.memory/runs/tracked.md"], "add tracked");
    for name in ["tracked.md", "untracked.md"] {
        age(&sub.join(".memory/runs").join(name), 60);
    }
    let nested = Archiver::new(fx.db.clone(), sub.clone(), fx.library.clone(), settings(|c| c.roots = vec![".memory/runs/**".into()]));
    let report = nested.run(false, true).unwrap();
    assert_eq!(entries(&report.zip.unwrap()).keys().cloned().collect::<Vec<_>>(), [".memory/runs/untracked.md"]);
    assert!(sub.join(".memory/runs/tracked.md").exists(), "tracked and clean stays");
}

#[test]
fn a_failing_git_keeps_every_repository_file() {
    let fx = fixture(true);
    let root = &fx.root;
    write(&root.join(".memory/runs/a.md"), "# Run a\n");
    write(&root.join(".memory/runs/b.md"), "# Run b\n");
    commit(root, &[".memory/runs/a.md"], "add a");
    for name in ["a.md", "b.md"] {
        age(&root.join(".memory/runs").join(name), 60);
    }
    write(&root.join(".git/HEAD"), "not a ref\n");
    let report = archiver(&fx, |c| c.roots = vec![".memory/runs/**".into()]).run(false, true).unwrap();
    assert!(report.zip.is_none(), "{:?}", report.lines);
    assert!(root.join(".memory/runs/a.md").exists() && root.join(".memory/runs/b.md").exists());
}

#[test]
fn listed_roots_add_to_the_library_handoffs() {
    let fx = fixture(false);
    let preset: toml::Table = toml::from_str(include_str!("../../src/config/presets/standard.toml")).unwrap();
    let roots: Vec<String> = preset["config"]["memory"]["archive"]["roots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    let handoff = fx.library.join("handoffs/old.md");
    let run = fx.root.join(".memory/runs/old.md");
    write(&handoff, "# Old handoff\n");
    write(&run, "# Old run\n");
    age(&handoff, 60);
    age(&run, 60);
    let report = archiver(&fx, |c| c.roots = roots).run(false, true).unwrap();
    let names: Vec<String> = entries(&report.zip.unwrap()).keys().cloned().collect();
    assert_eq!(names, [".memory/runs/old.md", "library/handoffs/old.md"]);
    assert!(!handoff.exists() && !run.exists());
}

#[test]
fn the_dig_ladder_reads_the_configured_archive_folder() {
    let fx = fixture(true);
    let file = fx.library.join("handoffs/old.md");
    write(&file, "# Old\nthe wombat decision\n");
    age(&file, 40);
    let custom = settings(|c| c.out = ".memory/archive".into());
    let zip = Archiver::new(fx.db.clone(), fx.root.clone(), fx.library.clone(), custom.clone()).run(false, true).unwrap().zip.unwrap();
    assert_eq!(zip.parent().unwrap(), fx.root.join(".memory/archive"));
    let ladder = Ladder::with_settings(fx.root.clone(), &fx.library, &custom);
    let steps = ladder.run("wombat", None, None).unwrap();
    assert_eq!(steps[0].step, Step::Archive);
    assert!(steps[0].lines.iter().any(|l| l.ends_with("the wombat decision") && l.contains("library/handoffs/old.md")), "{:?}", steps[0].lines);
    let id = steps[0].lines[0].split(' ').next().unwrap();
    assert!(read_entry(&fx.library, id).unwrap().unwrap().contains("the wombat decision"), "{id}");
}

#[test]
fn a_full_reindex_keeps_the_archive_rows() {
    let fx = fixture(false);
    let file = fx.library.join("handoffs/old.md");
    write(&file, "# Handoff about the narwhal migration\nthe full body text\n");
    age(&file, 45);
    let zip = archiver(&fx, |_| {}).run(false, true).unwrap().zip.unwrap();
    assert!(!file.exists());
    let id = format!("archive:{}!library/handoffs/old.md", zip.file_name().unwrap().to_string_lossy());
    assert_eq!(find(&fx.db, "narwhal"), std::slice::from_ref(&id));

    let index = RecallIndex::new(fx.db.clone(), Config::default().memory.recall.weights);
    index.reindex(true).unwrap();
    assert_eq!(find(&fx.db, "narwhal"), [id], "the archive row has no source to rebuild from, so it stays");
}

#[test]
fn a_leftover_part_file_never_blocks_the_next_run() {
    let fx = fixture(false);
    let file = fx.library.join("handoffs/old.md");
    write(&file, "# Old\nquokka\n");
    let time = age(&file, 40);
    let out = fx.library.join("archive");
    std::fs::create_dir_all(&out).unwrap();
    let stem = format!("memory-{}_{}", day(time), day(time));
    let part = out.join(format!("{stem}.zip.part"));
    write(&part, "half a zip");
    set_mtime(&part, 2 * 3600);
    let stale = out.join("memory-2020-01-01_2020-01-02.zip.part");
    write(&stale, "older leftover");
    age(&stale, 3);

    let report = archiver(&fx, |_| {}).run(false, true).unwrap();
    let zip = report.zip.expect("a zip was written");
    assert_eq!(zip.file_name().unwrap().to_string_lossy(), format!("{stem}.zip"));
    assert!(!part.exists(), "a leftover older than the stale age is gone");
    assert!(!stale.exists(), "an older leftover is removed too");
    assert!(!file.exists());
}

#[test]
fn a_failure_after_the_zip_is_committed_resumes_without_a_second_zip() {
    let fx = fixture(false);
    let now = chrono::Utc::now().timestamp_millis();
    insert_raw_rows(&fx.db, now - 40 * 86_400_000, now - 86_400_000);
    let (one, two) = (fx.library.join("handoffs/one.md"), fx.library.join("handoffs/two.md"));
    write(&one, "# One\nnarwhal\n");
    write(&two, "# Two\nquokka\n");
    age(&one, 41);
    age(&two, 42);
    // the compiled folder cannot be created: a file sits where it should be
    let compiled = fx.library.join("archive/compiled");
    write(&compiled, "in the way");

    assert!(archiver(&fx, |c| c.db_rows = true).run(false, true).is_err());
    let out = fx.library.join("archive");
    assert_eq!(zips(&out).len(), 1, "the zip and its recall rows were committed");
    assert!(one.exists() && two.exists(), "nothing was deleted");
    assert_eq!(count(&fx.db, "SELECT count(*) FROM recall_rows WHERE id LIKE 'archive:%'"), 2);
    assert_eq!(count(&fx.db, "SELECT count(*) FROM tool_calls WHERE id = 't_old'"), 1);

    std::fs::remove_file(&compiled).unwrap();
    let report = archiver(&fx, |c| c.db_rows = true).run(false, true).unwrap();
    assert_eq!(zips(&out).len(), 1, "no second zip of the same files: {:?}", report.lines);
    assert_eq!(count(&fx.db, "SELECT count(*) FROM recall_rows WHERE id LIKE 'archive:%'"), 2, "no duplicate archive rows");
    assert!(!one.exists() && !two.exists(), "the originals are deleted after the resume");
    assert_eq!(count(&fx.db, "SELECT count(*) FROM tool_calls WHERE id = 't_old'"), 0, "the exported rows are deleted");
    assert_eq!(lines(&compiled.join("timeline.md")).iter().filter(|l| l.contains("archive:")).count(), 4, "two files and two table exports, each once");
}

#[test]
fn compiled_lines_with_a_bracket_in_the_entry_name_round_trip() {
    let fx = fixture(false);
    let (a, b) = (fx.library.join("handoffs/a/notes [draft].md"), fx.library.join("handoffs/b/notes [draft].md"));
    write(&a, "# First draft\n");
    write(&b, "# Second draft\n");
    age(&a, 41);
    age(&b, 42);
    archiver(&fx, |_| {}).run(false, true).unwrap();
    let timeline = fx.library.join("archive/compiled/timeline.md");
    assert_eq!(lines(&timeline).len(), 2);

    // a later run merges new lines into the file: both old lines must survive with their own citations
    let c = fx.library.join("handoffs/c.md");
    write(&c, "# Third\n");
    age(&c, 43);
    archiver(&fx, |_| {}).run(false, true).unwrap();
    let merged = lines(&timeline);
    assert_eq!(merged.len(), 3, "{merged:?}");
    for entry in ["a/notes [draft].md", "b/notes [draft].md"] {
        assert_eq!(merged.iter().filter(|l| l.ends_with(&format!("!library/handoffs/{entry}]"))).count(), 1, "{merged:?}");
    }
}

fn set_mtime(path: &Path, secs_ago: u64) {
    let time = SystemTime::now() - Duration::from_secs(secs_ago);
    OpenOptions::new().write(true).open(path).unwrap().set_modified(time).unwrap();
}

/// A file archived by one run, then re-created with the same bytes: returns the file, its new age as a time and the first zip.
fn archived_then_recreated(fx: &Fx, first_days: u64, second_days: u64) -> (PathBuf, SystemTime, PathBuf) {
    let file = fx.library.join("handoffs/old.md");
    write(&file, "# Old\nquokka\n");
    age(&file, first_days);
    let zip = archiver(fx, |_| {}).run(false, true).unwrap().zip.unwrap();
    assert!(!file.exists());
    write(&file, "# Old\nquokka\n");
    let again = age(&file, second_days);
    (file, again, zip)
}

#[test]
fn a_part_file_older_than_the_stale_age_is_removed_and_a_fresh_one_is_left_alone() {
    let fx = fixture(false);
    let file = fx.library.join("handoffs/old.md");
    write(&file, "# Old\nquokka\n");
    let time = age(&file, 40);
    let out = fx.library.join("archive");
    let dead = out.join("memory-2020-01-01_2020-01-02.zip.part");
    write(&dead, "dead");
    set_mtime(&dead, 2 * 3600);
    let stem = format!("memory-{}_{}", day(time), day(time));
    let live = out.join(format!("{stem}.zip.part"));
    write(&live, "live");

    let report = archiver(&fx, |_| {}).run(false, true).unwrap();
    assert!(!dead.exists(), "a part file older than an hour is removed");
    assert_eq!(std::fs::read_to_string(&live).unwrap(), "live", "a fresh part file is a live writer's");
    let names: Vec<String> = zips(&out).iter().map(|z| z.file_name().unwrap().to_string_lossy().into_owned()).collect();
    assert_eq!(names, [format!("{stem}-2.zip")], "{:?}", report.lines);
    assert!(!file.exists());
}

#[test]
fn writing_a_zip_never_removes_a_part_file_it_did_not_create() {
    let tmp = tempfile::tempdir().unwrap();
    let zip = tmp.path().join("memory-x.zip");
    let part = tmp.path().join("memory-x.zip.part");
    std::fs::write(&part, "live").unwrap();
    assert!(zipper::write(&zip, &[]).is_err());
    assert_eq!(std::fs::read_to_string(&part).unwrap(), "live");
    assert!(!zip.exists());
}

#[test]
fn a_resumed_item_gets_its_recall_row_from_the_current_file() {
    let fx = fixture(false);
    let (_file, again, zip) = archived_then_recreated(&fx, 40, 45);
    // no run mark: every zip is scanned for a resume
    std::fs::remove_file(fx.library.join(".archive-last-run")).unwrap();
    let report = archiver(&fx, |_| {}).run(false, true).unwrap();
    assert!(report.lines.iter().any(|l| l.starts_with("resumed")), "{:?}", report.lines);
    assert_eq!(report.zip.as_ref(), Some(&zip));
    let id = find(&fx.db, "quokka").pop().unwrap();
    let at: i64 = fx.db.read(move |c| Ok(c.query_row("SELECT at FROM recall_rows WHERE id = ?1", [&id], |r| r.get(0))?)).unwrap();
    let stored = SystemTime::UNIX_EPOCH + Duration::from_millis(at.unsigned_abs());
    assert_eq!(day(stored), day(again), "the row carries the new file's date");
}

#[test]
fn the_resume_scan_skips_zips_older_than_the_last_run() {
    let fx = fixture(false);
    let (file, _, zip) = archived_then_recreated(&fx, 40, 40);
    set_mtime(&zip, 3 * DAY);
    std::fs::write(fx.library.join(".archive-last-run"), chrono::Utc::now().timestamp_millis().to_string()).unwrap();
    let report = archiver(&fx, |_| {}).run(false, true).unwrap();
    assert!(!report.lines.iter().any(|l| l.starts_with("resumed")), "an old zip is complete and not read: {:?}", report.lines);
    assert_eq!(zips(&fx.library.join("archive")).len(), 2);
    assert!(!file.exists());
}
