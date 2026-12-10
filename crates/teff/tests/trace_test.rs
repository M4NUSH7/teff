mod common;

use std::path::PathBuf;
use std::process::{Command, Output};
use teff_store::{Db, Library, TeffHome};

struct Fixture {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    home: TeffHome,
    database: PathBuf,
    index: PathBuf,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir(root.join(".git")).unwrap();
    let home = TeffHome::at(tmp.path().join("home"));
    home.ensure().unwrap();
    let library = Library::open(&home).unwrap();
    let project = teff_store::project::discover(&root).unwrap();
    let database = library.touch(&project).unwrap().join("teff.db");
    let db = Db::open(&database).unwrap();
    db.write(|tx| {
        tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('root-session','worker','manual','efficient',1000,1000)", [])?;
        tx.execute("INSERT INTO messages (id,session_id,turn,seq,role,content,created_at) VALUES ('m','root-session',1,0,'user','Inspect sources',1000)", [])?;
        tx.execute("INSERT INTO usage_log (id,session_id,turn,provider,model_requested,input,output,cost_usd,agent_type,created_at) VALUES ('u','root-session',1,'p','m',100,20,0.25,'worker',1100)", [])?;
        Ok(())
    }).unwrap();
    drop(db);
    drop(library);
    let index = home.library().join("index.db");
    Fixture { _tmp: tmp, root, home, database, index }
}

fn command(f: &Fixture, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    cmd.arg("trace").args(args)
        .current_dir(&f.root).env("TEFF_HOME", f.home.root()).output().unwrap()
}

#[test]
fn trace_cli_summary_markdown_json_conflict_output_and_unknown() {
    let f = fixture();
    let text = command(&f, &[]);
    assert!(text.status.success(), "{}", String::from_utf8_lossy(&text.stderr));
    let text = String::from_utf8(text.stdout).unwrap();
    assert!(text.starts_with("session root-ses project 1970-01-01 1 turns"), "{text}");
    assert!(text.contains("Tokens by phase") && text.contains("worker") && text.contains("0.250000"));
    let md = command(&f, &["root", "--md"]);
    assert!(md.status.success());
    let md = String::from_utf8(md.stdout).unwrap();
    assert!(md.starts_with("# Trace root-ses\n"), "{md}");
    for heading in ["## Summary", "## Timeline", "## Notes", "UTC offset"] { assert!(md.contains(heading)); }
    let json = command(&f, &["--json"]);
    assert!(json.status.success());
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(value["version"], 1);
    assert_eq!(value["session"]["id"], "root-session");
    assert_eq!(value["summary"]["tokens"][0]["input"], 100);
    assert_eq!(command(&f, &["--md", "--json"]).status.code(), Some(2));
    let out = f.root.join("trace.md");
    let output = command(&f, &["--md", "--out", out.to_str().unwrap()]);
    assert!(output.status.success() && output.stdout.is_empty());
    assert_eq!(std::fs::read_to_string(&out).unwrap(), md);
    assert_eq!(command(&f, &["--out", out.to_str().unwrap()]).status.code(), Some(1));
    assert_eq!(std::fs::read_to_string(&out).unwrap(), md);
    let empty = f.root.join("empty.txt");
    std::fs::write(&empty, "").unwrap();
    assert!(command(&f, &["--out", empty.to_str().unwrap()]).status.success());
    assert_eq!(std::fs::read_to_string(empty).unwrap(), text);
    let unknown = command(&f, &["unknown-session"]);
    assert_eq!(unknown.status.code(), Some(1));
    assert!(String::from_utf8(unknown.stderr).unwrap().starts_with("teff trace: unknown session"));
}

#[test]
fn trace_reads_current_and_older_databases_without_changing_bytes() {
    let f = fixture();
    for old in [false, true] {
        if old {
            let conn = rusqlite::Connection::open(&f.database).unwrap();
            conn.execute("DROP TABLE overrides", []).unwrap();
            conn.execute("DROP TABLE agent_messages", []).unwrap();
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(())).unwrap();
        }
        let before = std::fs::read(&f.database).unwrap();
        let index = std::fs::read(&f.index).unwrap();
        for args in [&[][..], &["--md"][..], &["--json"][..]] {
            let output = command(&f, args);
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            if old { assert!(String::from_utf8_lossy(&output.stdout).contains("no overrides in this database")); }
            assert_eq!(std::fs::read(&f.database).unwrap(), before);
            assert_eq!(std::fs::read(&f.index).unwrap(), index);
        }
    }
}
