//! `teff` with a piped input and output stops with an error that names `teff run`.

mod common;

use std::io::Write;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Runs bare `teff` in a project with an untrusted skill, `a` waiting on the piped input; a run still alive after 30 s is killed and flagged.
fn teff_piped() -> (Output, bool) {
    let tmp = tempfile::tempdir().expect("tmp");
    let home = tmp.path().join("home");
    let project = tmp.path().join("shop");
    let skill = project.join(".teff").join("skills").join("greet");
    std::fs::create_dir_all(&skill).expect("project");
    std::fs::write(skill.join("SKILL.md"), "---\nname: greet\ndescription: says hello\n---\nSay hello.\n").expect("skill");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
    common::scrub_keys(&mut cmd);
    cmd.current_dir(&project)
        .env("TEFF_HOME", &home)
        .env("HOME", home.join("user"))
        .env("USERPROFILE", home.join("user"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // a hidden console of its own, so a build without the check never touches the developer's console
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().expect("spawn teff");
    // the answer that would trust every skill, for a build that still asks
    let _ = child.stdin.take().expect("stdin").write_all(b"a\n");
    let started = Instant::now();
    let mut killed = false;
    while child.try_wait().expect("wait").is_none() {
        if started.elapsed() > Duration::from_secs(30) {
            let _ = child.kill();
            killed = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    (child.wait_with_output().expect("output"), killed)
}

#[test]
fn teff_with_piped_input_and_output_exits_1_and_names_teff_run() {
    let (out, killed) = teff_piped();
    let err = common::stderr(&out);
    let shown = String::from_utf8_lossy(&out.stdout);
    assert!(!killed, "teff did not stop within 30 s; stderr:\n{err}");
    assert_eq!(out.status.code(), Some(1), "stderr:\n{err}\nstdout:\n{shown:?}");
    assert!(err.contains("teff run"), "{err}");
    assert!(shown.is_empty(), "a question or text was written before the refusal: {shown:?}");
    assert!(!shown.contains('\u{1b}'), "control codes written into the pipe: {shown:?}");
}
