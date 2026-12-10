mod common;

use std::fs;
use std::io::Write;
use std::process::{Command, Stdio};
use teff_core::config::TeffHome;
use teff_store::rows::{self, Decision, Message, Session};
use teff_store::{Db, Library, ProjectRef};

/// Fills a `teff.db` created by the store's own migrations: a session, two messages and a
/// decision, so both full-text tables have rows.
fn seed(db: &Db) {
    db.write(|tx| {
        rows::insert_session(
            tx,
            &Session {
                id: "s1".into(),
                parent_id: None,
                role: "worker".into(),
                agent_name: Some("w1".into()),
                provider: Some("anthropic".into()),
                model: Some("sonnet".into()),
                title: Some("Test Session".into()),
                mode: "code".into(),
                output_style: "concise".into(),
                created_at: 1000,
                updated_at: 1000,
                ended_at: None,
                handoff_from: None,
                handoff_doc: None,
            },
        )?;
        for (seq, content) in [(1, "hello world"), (2, "goodbye moon")] {
            rows::insert_message(
                tx,
                &Message {
                    id: format!("m{seq}"),
                    session_id: "s1".into(),
                    turn: 1,
                    seq,
                    role: "user".into(),
                    content: Some(content.into()),
                    blocks: None,
                    tokens: Some(5),
                    created_at: 1000,
                },
            )?;
        }
        rows::insert_decision(
            tx,
            &Decision {
                id: "d1".into(),
                session_id: "s1".into(),
                turn: 1,
                input: "rename the quarterly report".into(),
                understanding: Some("rename a file".into()),
                created_at: 1000,
                updated_at: 1000,
            },
        )?;
        Ok(())
    })
    .expect("seed the database");
}

#[test]
fn projects_list_relink_export_and_rm() {
    let temp_home = tempfile::tempdir().expect("tempdir");
    let home = TeffHome::at(temp_home.path());
    home.ensure().expect("ensure home");

    // Create a mock project repository with .git
    let proj_dir = tempfile::tempdir().expect("tempdir");
    fs::create_dir_all(proj_dir.path().join(".git")).expect("mkdir .git");

    let proj_ref = ProjectRef {
        id: "abcdef12".to_string(),
        name: "test-proj".to_string(),
        root: proj_dir.path().to_path_buf(),
        is_git: true,
    };

    let library = Library::open(&home).expect("open library");
    let folder = library.touch(&proj_ref).expect("touch project");

    // The project database as teff creates it: the store's migrations, the real FTS triggers.
    {
        let db = Db::open(&folder.join("teff.db")).expect("open project db");
        seed(&db);
    }

    // 1. teff projects list
    let list_out = common::run_teff(&["projects", "list"], temp_home.path(), &[]);
    assert!(list_out.status.success());
    let list_stdout = String::from_utf8_lossy(&list_out.stdout);
    assert!(list_stdout.contains("NAME"));
    assert!(list_stdout.contains("ID"));
    assert!(list_stdout.contains("LAST OPENED"));
    assert!(list_stdout.contains("EXISTS"));
    assert!(list_stdout.contains("PATH"));
    assert!(list_stdout.contains("test-proj"));
    assert!(list_stdout.contains("abcdef12"));

    // 2. teff projects relink
    let new_repo_dir = temp_home.path().join("relinked-repo");
    fs::create_dir_all(&new_repo_dir).expect("create relinked dir");
    let new_path_str = new_repo_dir.to_string_lossy().to_string();
    let relink_out = common::run_teff(
        &["projects", "relink", "test-proj", &new_path_str],
        temp_home.path(),
        &[],
    );
    assert!(
        relink_out.status.success(),
        "relink failed: {}",
        String::from_utf8_lossy(&relink_out.stderr)
    );

    // Verify relink in list. The library stores the canonical root, so compare with that: on a
    // Windows runner the temp folder is an 8.3 short path (`C:\Users\RUNNER~1\...`) that
    // canonicalising expands to its long form.
    let stored_path_str = teff_store::project::canonical(&new_repo_dir)
        .expect("canonical relinked path")
        .to_string_lossy()
        .to_string();
    let list_out2 = common::run_teff(&["projects", "list"], temp_home.path(), &[]);
    let list_stdout2 = String::from_utf8_lossy(&list_out2.stdout);
    assert!(
        list_stdout2.contains("relinked-repo"),
        "projects list should show new project name after relink"
    );
    assert!(
        list_stdout2.contains(&stored_path_str),
        "projects list should reflect relinked path {stored_path_str}:\n{list_stdout2}"
    );

    // 3. teff projects export
    let export_dir = tempfile::tempdir().expect("tempdir");
    let export_out = common::run_teff(
        &[
            "projects",
            "export",
            "relinked-repo",
            "--out",
            &export_dir.path().to_string_lossy(),
        ],
        temp_home.path(),
        &[],
    );
    assert!(
        export_out.status.success(),
        "export failed: {}",
        String::from_utf8_lossy(&export_out.stderr)
    );

    // Find exported folder in export_dir
    let entries: Vec<_> = fs::read_dir(export_dir.path())
        .expect("read export dir")
        .flatten()
        .collect();
    assert_eq!(entries.len(), 1, "expected 1 exported folder");
    let exported_folder = entries[0].path();
    let exported_db = exported_folder.join("teff.db");
    assert!(exported_db.is_file(), "exported teff.db must exist");

    // Open the exported SQLite DB and verify rows match
    {
        let exp_conn = rusqlite::Connection::open(&exported_db).expect("open exported db");
        let count = |sql: &str| -> i64 {
            exp_conn.query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}: {e}"))
        };
        assert_eq!(count("SELECT count(*) FROM sessions"), 1);
        assert_eq!(count("SELECT count(*) FROM messages"), 2);
        assert_eq!(count("SELECT count(*) FROM decisions"), 1);

        // Both full-text tables answer on the exported copy ...
        assert_eq!(
            count("SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'hello'"),
            1
        );
        assert_eq!(
            count("SELECT count(*) FROM decisions_fts WHERE decisions_fts MATCH 'quarterly'"),
            1
        );
        // ... and pass the integrity check the export relies on.
        for table in ["messages_fts", "decisions_fts"] {
            exp_conn
                .execute(&format!("INSERT INTO {table}({table}) VALUES('integrity-check')"), [])
                .unwrap_or_else(|e| panic!("{table} integrity-check: {e}"));
        }
    }

    // 4. teff projects rm
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    let mut child = cmd
        .args(["projects", "rm", "relinked-repo"])
        .env("TEFF_HOME", temp_home.path())
        .env("HOME", temp_home.path().join("user"))
        .env("USERPROFILE", temp_home.path().join("user"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    {
        let mut stdin = child.stdin.take().expect("stdin");
        let _ = stdin.write_all(b"y\n");
    }
    let rm_res = child.wait_with_output().expect("wait");
    assert!(
        rm_res.status.success(),
        "rm failed: {}",
        String::from_utf8_lossy(&rm_res.stderr)
    );

    // Project repository on disk must NOT be touched
    assert!(
        new_repo_dir.exists(),
        "project repository must not be touched by rm"
    );
}
