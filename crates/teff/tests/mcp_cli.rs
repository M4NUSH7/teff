//! `teff mcp list | add | rm` against a temporary home and project.

mod common;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn teff(home: &Path, dir: &Path, args: &[&str], stdin: &str) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    let mut child = cmd
        .args(["mcp"])
        .args(args)
        .env("TEFF_HOME", home)
        .env("HOME", home.join("user"))
        .env("USERPROFILE", home.join("user"))
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    {
        let mut input = child.stdin.take().expect("stdin");
        let _ = input.write_all(stdin.as_bytes());
    }
    child.wait_with_output().expect("wait")
}

fn out(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn err(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

#[test]
fn add_list_and_rm() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let proj = tmp.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();

    let bad = teff(
        &home,
        &proj,
        &["add", "bad", "--url", "https://example.invalid", "--header", "Authorization=Bearer abc"],
        "",
    );
    assert!(!bad.status.success());
    assert!(err(&bad).contains("Authorization=\"Bearer ${AUTHORIZATION}\""), "{}", err(&bad));
    assert!(!home.join("config.toml").exists(), "nothing written");

    let add = teff(
        &home,
        &proj,
        &["add", "docs", "--command", "docs-server", "--arg", "--fast", "--env", "DOCS_TOKEN=${DOCS_TOKEN}", "--enable"],
        "",
    );
    assert!(add.status.success(), "{}", err(&add));
    assert!(out(&add).contains("added mcp server docs"), "{}", out(&add));
    let web = teff(&home, &proj, &["add", "web", "--url", "https://example.com/mcp"], "");
    assert!(web.status.success(), "{}", err(&web));

    let list = teff(&home, &proj, &["list"], "");
    let text = out(&list);
    assert!(text.starts_with("NAME"), "{text}");
    let docs = text.lines().find(|l| l.starts_with("docs")).unwrap();
    for cell in ["global", "yes", "stdio", "docs-server --fast"] {
        assert!(docs.contains(cell), "{docs}");
    }
    let web = text.lines().find(|l| l.starts_with("web")).unwrap();
    for cell in ["no", "http", "https://example.com/mcp"] {
        assert!(web.contains(cell), "{web}");
    }

    let kept = teff(&home, &proj, &["rm", "docs"], "n\n");
    assert!(out(&kept).contains("cancelled"));
    let rm = teff(&home, &proj, &["rm", "docs"], "y\n");
    assert!(rm.status.success(), "{}", err(&rm));
    assert!(!out(&teff(&home, &proj, &["list"], "")).contains("docs"));
    let missing = teff(&home, &proj, &["rm", "docs"], "y\n");
    assert!(!missing.status.success());
}
