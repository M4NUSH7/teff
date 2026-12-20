//! 54-34: no path that exists only for an older teff, one schema file per store line, and the same schema.

mod common;

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use common::{scrub_keys, stderr, stdout};
use rusqlite::Connection;
use teff_store::{Db, Library, StoreKind, TeffHome};

/// A name no command, table or key has.
const MADE_UP: &str = "zzzmadeup";

/// A throwaway home and project.
struct World {
    home: tempfile::TempDir,
    project: tempfile::TempDir,
}

impl World {
    fn new() -> World {
        World { home: tempfile::tempdir().expect("home"), project: tempfile::tempdir().expect("project") }
    }

    /// Runs `teff` in the project with no key-named variable.
    fn teff(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
        scrub_keys(&mut cmd);
        let user = self.home.path().join("user");
        cmd.args(args)
            .current_dir(self.project.path())
            .stdin(Stdio::null())
            .env("TEFF_HOME", self.home.path())
            .env("HOME", &user)
            .env("USERPROFILE", &user)
            .env("TEFF_RELEASE_BASE", "http://127.0.0.1:1")
            .output()
            .expect("execute teff")
    }

    fn write_home(&self, name: &str, text: &str) {
        fs::write(self.home.path().join(name), text).unwrap_or_else(|e| panic!("{name}: {e}"));
    }
}

/// The lines of a stream without clap's tips and the nearest-key hints, which differ by the word typed.
fn said(text: &str) -> String {
    text.lines()
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with("tip:"))
        .map(|l| l.split(" Nearest:").next().unwrap_or(l))
        .map(|l| l.split("; nearest").next().unwrap_or(l))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Exit code, standard output and standard error of a run.
fn shape(out: &Output) -> (Option<i32>, String, String) {
    (out.status.code(), said(&stdout(out)), said(&stderr(out)))
}

/// `teff <parent> <old>` answers exactly as `teff <parent> <made up>` does; returns that answer.
fn same_as_made_up(world: &World, parent: &str, old: &str) -> (Option<i32>, String, String) {
    let (code, out, err) = shape(&world.teff(&[parent, MADE_UP]));
    let expected = (code, out.replace(MADE_UP, old), err.replace(MADE_UP, old));
    let got = shape(&world.teff(&[parent, old]));
    assert_eq!(got, expected, "`teff {parent} {old}` is not answered like an unknown word");
    expected
}

#[test]
fn config_upgrade_is_unknown() {
    let (code, _, err) = same_as_made_up(&World::new(), "config", "upgrade");
    assert_ne!(code, Some(0), "an unknown word after `config` fails: {err}");
}

#[test]
fn config_migrate_is_unknown() {
    let (code, _, err) = same_as_made_up(&World::new(), "config", "migrate");
    assert_ne!(code, Some(0), "an unknown word after `config` fails: {err}");
}

#[test]
fn agents_migrate_is_unknown() {
    let world = World::new();
    let (code, _, err) = same_as_made_up(&world, "agents", "migrate");
    assert_eq!(code, Some(2), "{err}");
    assert!(err.contains("unrecognized subcommand"), "{err}");

    // An old agent table is an unknown table, with no pointer to the removed command.
    world.write_home("workflow.toml", "version = 2\n\n[agents.x]\ndescription = \"writes docs\"\n");
    let out = world.teff(&["config", "general.update_check"]);
    let text = format!("{}{}", stdout(&out), stderr(&out));
    assert!(out.status.success(), "an unknown table does not stop a load: {text}");
    assert!(text.contains("unknown key agents.x"), "{text}");
    for gone in ["was removed", "agents migrate", "config upgrade"] {
        assert!(!text.contains(gone), "`{gone}` in: {text}");
    }
}

#[test]
fn old_config_names_are_unknown_keys() {
    let world = World::new();
    let read = || world.teff(&["config", "general.update_check"]);
    for (old, made_up, name) in [
        ("[local]\njudge = \"laya\"\n", "[zzzmadeup]\njudge = \"laya\"\n", "local"),
        ("[judge.consent]\nx = true\n", "[judge.zzzmadeup]\nx = true\n", "consent"),
    ] {
        world.write_home("config.toml", made_up);
        let (code, out, err) = shape(&read());
        assert_eq!(code, Some(0), "{err}");
        assert!(err.contains("unknown key") && err.contains(MADE_UP), "the made-up table is reported: {err}");
        let expected = (code, out.replace(MADE_UP, name), err.replace(MADE_UP, name));

        world.write_home("config.toml", old);
        let got = shape(&read());
        assert_eq!(got, expected, "the old `{name}` table is not answered like an unknown table");
        let text = format!("{}{}", got.1, got.2);
        for new in ["judge.mode", "use judge", "was removed", "config upgrade"] {
            assert!(!text.contains(new), "`{new}` in: {text}");
        }
    }
}

/// Every file under `dir`.
fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.expect("a folder entry").path();
        if path.is_dir() {
            walk(&path, files);
        } else {
            files.push(path);
        }
    }
}

#[test]
fn no_key_move_and_no_backup_copy() {
    let world = World::new();
    world.write_home("config.toml", "[general]\nupdate_check = false\n");
    // No model is set up, so the run ends with an error after the whole start.
    let out = world.teff(&["run", "list the files"]);
    let spoken = format!("{}{}", stdout(&out), stderr(&out));
    assert!(spoken.contains("tokens in 0 out 0"), "the start did not finish: {spoken}");

    let mut files = Vec::new();
    walk(world.home.path(), &mut files);
    walk(world.project.path(), &mut files);
    let stores: Vec<&PathBuf> = files.iter().filter(|p| p.extension() == Some(OsStr::new("teffdb"))).collect();
    assert!(!stores.is_empty(), "the start made no store: {spoken}");
    let marker = files.iter().find(|p| p.file_name() == Some(OsStr::new("key-migration.json")));
    assert_eq!(marker, None, "the key move left its marker");
    for store in stores {
        let copy = files.iter().find(|p| p.parent() == store.parent() && p.extension() == Some(OsStr::new("bak")));
        assert_eq!(copy, None, "a backup copy beside {}", store.display());
    }
}

#[test]
fn one_schema_file_per_line() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../teff-store/src/migrations");
    let lines = [("memory", root.clone()), ("registry", root.join("library")), ("code", root.join("code"))];
    let counts: Vec<(&str, usize)> = lines
        .iter()
        .map(|(line, dir)| {
            let mut files = Vec::new();
            for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
                let path = entry.expect("a folder entry").path();
                if path.is_file() && path.extension() == Some(OsStr::new("sql")) {
                    files.push(path);
                }
            }
            (*line, files.len())
        })
        .collect();
    assert_eq!(counts, [("memory", 1), ("registry", 1), ("code", 1)], ".sql files per store line");
}

/// The schema of a store as text: one object a line, then `user_version` and `application_id`.
fn schema_text(conn: &Connection) -> String {
    let mut stmt = conn
        .prepare("SELECT type, name, tbl_name, sql FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type, name")
        .expect("read sqlite_master");
    let rows = stmt
        .query_map([], |r| {
            let sql = r.get::<_, Option<String>>(3)?.unwrap_or_default();
            let sql = sql.split_whitespace().collect::<Vec<_>>().join(" ");
            Ok([r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, sql].join("\t"))
        })
        .expect("query sqlite_master");
    let mut text = String::new();
    for row in rows {
        text += &row.expect("a row of sqlite_master");
        text.push('\n');
    }
    for pragma in ["user_version", "application_id"] {
        let n: i64 = conn.pragma_query_value(None, pragma, |r| r.get(0)).expect("read a pragma");
        text += &format!("{pragma} {n}\n");
    }
    text
}

/// The schema of a store that `Db::open_as` made new in an empty folder.
fn new_store(kind: StoreKind, file: &str) -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    let db = Db::open_as(&dir.path().join(file), kind).expect("make a store");
    db.read(|conn| Ok(schema_text(conn))).expect("read the store")
}

/// The schema of a registry that `Library::open` made new in an empty home.
fn new_registry() -> String {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = TeffHome::at(dir.path());
    drop(Library::open(&home).expect("make the registry"));
    schema_text(&Connection::open(home.library().join("index.db")).expect("open the registry"))
}

/// `None` when the texts are byte-equal, else the number of the first line that differs.
fn difference(computed: &str, fixture: &str) -> Option<usize> {
    if computed == fixture {
        return None;
    }
    let same = computed.split('\n').zip(fixture.split('\n')).take_while(|(a, b)| a == b).count();
    Some(same + 1)
}

#[test]
fn the_schema_of_a_new_store_is_unchanged() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/54_34");
    let computed = [
        ("memory.schema", new_store(StoreKind::Memory, "memory.teffdb")),
        ("registry.schema", new_registry()),
        ("code.schema", new_store(StoreKind::Code, "code.teffdb")),
    ];
    let mut wrong = Vec::new();
    for (name, text) in computed {
        let fixture = fs::read_to_string(fixtures.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        if let Some(line) = difference(&text, &fixture) {
            wrong.push(format!("{name} differs from line {line}; computed:\n{text}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_schema_with_one_more_column_differs() {
    let memory = new_store(StoreKind::Memory, "memory.teffdb");
    let open = memory
        .find("CREATE TABLE ")
        .and_then(|at| memory[at..].find('(').map(|paren| at + paren + 1))
        .expect("a table in the memory schema");
    let mut more = memory.clone();
    more.insert_str(open, " one_more TEXT,");
    assert_eq!(difference(&memory, &memory), None);
    assert!(difference(&more, &memory).is_some(), "one more column is not seen");
}
