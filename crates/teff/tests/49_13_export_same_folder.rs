mod common;

use std::fs;
use std::path::{Path, PathBuf};

use teff_core::config::TeffHome;
use teff_store::rows::{self, Message, Session};
use teff_store::{Db, Library, ProjectRef};

/// Registers a project and fills its `teff.db` with a session and two messages.
fn seed(home: &Path, repo: &Path) -> PathBuf {
    let home = TeffHome::at(home);
    home.ensure().expect("ensure home");
    fs::create_dir_all(repo.join(".git")).expect("mkdir .git");
    let library = Library::open(&home).expect("open library");
    let folder = library
        .touch(&ProjectRef {
            id: "abcdef12".to_string(),
            name: "test-proj".to_string(),
            root: repo.to_path_buf(),
            is_git: true,
        })
        .expect("touch project");

    let db = Db::open(&folder.join("teff.db")).expect("open project db");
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
        Ok(())
    })
    .expect("seed the database");
    folder
}

fn message_count(db: &Path) -> i64 {
    let conn = rusqlite::Connection::open(db).expect("open db");
    conn.query_row("SELECT count(*) FROM messages", [], |r| r.get(0))
        .expect("count messages")
}

#[test]
fn export_into_own_folder_is_refused() {
    let home = tempfile::tempdir().expect("tempdir");
    let repo = tempfile::tempdir().expect("tempdir");
    let folder = seed(home.path(), repo.path());
    let projects_dir = folder.parent().expect("library projects folder");

    let out = common::run_teff(
        &["projects", "export", "test-proj", "--out", &projects_dir.to_string_lossy()],
        home.path(),
        &[],
    );
    assert!(!out.status.success(), "export must fail: {}", common::stdout(&out));
    assert!(common::stderr(&out).contains("own folder"), "{}", common::stderr(&out));
    assert!(folder.join("teff.db").is_file(), "the project database must survive");
    assert_eq!(message_count(&folder.join("teff.db")), 2);
}

#[test]
fn export_elsewhere_still_works() {
    let home = tempfile::tempdir().expect("tempdir");
    let repo = tempfile::tempdir().expect("tempdir");
    let folder = seed(home.path(), repo.path());
    let export = tempfile::tempdir().expect("tempdir");

    let out = common::run_teff(
        &["projects", "export", "test-proj", "--out", &export.path().to_string_lossy()],
        home.path(),
        &[],
    );
    assert!(out.status.success(), "export failed: {}", common::stderr(&out));
    let copy = export.path().join(folder.file_name().expect("folder name")).join("teff.db");
    assert_eq!(message_count(&copy), 2);
    assert_eq!(message_count(&folder.join("teff.db")), 2);
}
