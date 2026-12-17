//! `!!cmd` and `!cmd --mask`: the run is shown to the user and reaches nothing the agent can read.

use crate::loop_common;

use std::path::Path;

use loop_common::*;
use teff_core::protocol::{Event, FrontEnd, Op, TextKind};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, text_reply};
use teff_core::user_shell::HIDDEN;

const HEADING: &str = "User ran in the shell (not by you):";

/// A shell line that prints `n` numbered lines in both shells.
fn lines_cmd(n: usize) -> String {
    if cfg!(windows) {
        format!("1..{n} | ForEach-Object {{ \"line $_ padded out text\" }}")
    } else {
        format!("i=0; while [ $i -lt {n} ]; do echo \"line $i padded out text\"; i=$((i+1)); done")
    }
}

fn config(env: &Env, extra: &str) {
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), format!("[plan]\nenforce = false\n{extra}")).unwrap();
}

fn opened(env: &Env, replies: usize) -> (FrontEnd, teff_core::session::SessionHandle, ScriptedProvider) {
    let provider = ScriptedProvider::new((0..replies).map(|_| text_reply("ok")).collect());
    let (front, handle) = engine_with(&env.root, provider.clone(), Approvals::Interactive, |_| {});
    (front, handle, provider)
}

/// Sends `/shell args` and returns the events up to its transcript block or error.
async fn shell(front: &mut FrontEnd, args: &str) -> Vec<Event> {
    front
        .ops
        .send(Op::SlashCommand { name: "shell".into(), args: args.into() })
        .await
        .unwrap();
    until(front, |e| matches!(e, Event::Text { done: true, .. } | Event::Error { .. })).await
}

/// The text blocks of `kind` among `events`.
fn texts_of(events: &[Event], kind: TextKind) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { kind: k, text, .. } if *k == kind => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The `Shell` text blocks among `events`: what an unmasked run (or a refusal) shows.
fn shell_texts(events: &[Event]) -> Vec<String> {
    texts_of(events, TextKind::Shell)
}

/// The `Shell` texts of ended runs: a run also sends its command when it starts, with `done: false`.
fn ended_texts(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { kind: TextKind::Shell, text, done: true, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The `ShellMasked` text blocks among `events`: what a masked run shows.
fn masked_texts(events: &[Event]) -> Vec<String> {
    texts_of(events, TextKind::ShellMasked)
}

/// Every cell of every table of the session database, as text.
fn dump(env: &Env) -> String {
    env.db()
        .read(|c| {
            let mut tables = c.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
            let names = tables.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
            let mut out = String::new();
            for name in names {
                let Ok(mut q) = c.prepare(&format!("SELECT * FROM \"{name}\"")) else { continue };
                let cols = q.column_count();
                let Ok(mut rows) = q.query([]) else { continue };
                while let Ok(Some(row)) = rows.next() {
                    for i in 0..cols {
                        let cell = row.get_ref(i)?;
                        let text = cell
                            .as_str()
                            .map(str::to_owned)
                            .or_else(|_| cell.as_blob().map(|b| String::from_utf8_lossy(b).into_owned()))
                            .unwrap_or_default();
                        out.push_str(&format!("{name}: {}\n", text.replace('\n', " ")));
                    }
                }
            }
            Ok(out)
        })
        .unwrap()
}

/// Every file under `dir` that holds `needle`, by path.
fn files_with(dir: &Path, needle: &str, found: &mut Vec<String>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_with(&path, needle, found);
        } else if std::fs::read(&path).is_ok_and(|b| String::from_utf8_lossy(&b).contains(needle)) {
            found.push(path.display().to_string());
        }
    }
}

/// Files of the blob store.
fn blobs(env: &Env) -> Vec<String> {
    fn walk(dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.push(path.display().to_string());
            }
        }
    }
    let mut out = Vec::new();
    walk(&env.db_path().parent().unwrap().join("blobs"), &mut out);
    out.sort();
    out
}

type FactRow = (Option<String>, Option<i64>, Option<i64>, Option<i64>, Option<i64>, Option<String>, Option<i64>);

/// command, rewritten, exit code, bytes before, bytes after, error, refused of every `!` fact.
fn facts(env: &Env) -> Vec<FactRow> {
    env.db()
        .read(|c| {
            let mut q = c.prepare(
                "SELECT json_extract(detail, '$.command'), json_extract(detail, '$.rewritten'), exit_code,
                        bytes_before, bytes_after, error, json_extract(detail, '$.refused')
                 FROM turn_facts WHERE tool = 'user_shell' AND kind = 'tool' ORDER BY seq",
            )?;
            let rows = q.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap()
}

#[tokio::test]
async fn a_masked_run_reaches_no_request_row_or_file_and_the_front_end_gets_it_once() {
    let env = Env::new();
    config(&env, "");
    let (mut front, handle, provider) = opened(&env, 2);
    started(&mut front).await;

    // `!!echo ...` reaches the command as `!echo ...`; `--mask` is the other way to ask.
    let mut seen = shell(&mut front, "!echo zq9marker-bang").await;
    seen.extend(shell(&mut front, "echo zq9marker-flag --mask").await);
    seen.extend(run_turn(&mut front, "hello").await);
    seen.extend(run_turn(&mut front, "again").await);
    finish(front, handle).await;

    // The kind marks the block as masked; no line of the text does.
    assert!(shell_texts(&seen).is_empty(), "a masked run is not a Shell block: {:?}", shell_texts(&seen));
    let texts = masked_texts(&seen);
    assert_eq!(texts.len(), 2, "one ShellMasked block per run: {texts:?}");
    for (text, marker) in texts.iter().zip(["zq9marker-bang", "zq9marker-flag"]) {
        assert!(text.starts_with(&format!("! echo {marker}")), "{text}");
        assert!(text.lines().any(|l| l == marker) && !text.contains(HIDDEN), "{text}");
    }

    assert_eq!(provider.requests().len(), 2);
    for (i, request) in provider.requests().iter().enumerate() {
        let all = format!("{request:?}");
        assert!(!all.contains("zq9marker") && !all.contains(HEADING), "request {i}: {all}");
    }
    let rows = dump(&env);
    let leaks: Vec<&str> = rows.lines().filter(|l| l.contains("zq9marker")).collect();
    assert!(leaks.is_empty(), "a database row holds the masked text: {leaks:?}");
    let mut found = Vec::new();
    files_with(env.tmp.path(), "zq9marker", &mut found);
    assert!(found.is_empty(), "files hold the masked text: {found:?}");
    assert!(blobs(&env).is_empty(), "{:?}", blobs(&env));

    assert!(facts(&env).is_empty(), "a masked run writes no fact row: {:?}", facts(&env));
}

#[tokio::test]
async fn a_masked_run_that_fails_writes_no_fact_row_and_an_unmasked_one_does() {
    let env = Env::new();
    config(&env, "");
    let (mut front, handle, _provider) = opened(&env, 0);
    started(&mut front).await;

    // A non-zero exit is masked too.
    let seen = shell(&mut front, "!exit 3").await;
    assert_eq!(masked_texts(&seen).len(), 1, "{seen:?}");
    assert!(masked_texts(&seen)[0].contains("exit 3"), "{seen:?}");
    assert!(facts(&env).is_empty(), "{:?}", facts(&env));
    // The control: the same run without the mask keeps its row, exit code included.
    shell(&mut front, "exit 3").await;
    // The fact writer is a background task and `env.db()` is a fresh handle: poll, bounded.
    let start = std::time::Instant::now();
    let mut rows = facts(&env);
    while rows.is_empty() && start.elapsed() < std::time::Duration::from_secs(5) {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        rows = facts(&env);
    }
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].0.as_deref(), rows[0].2), (Some("exit 3"), Some(3)));
    finish(front, handle).await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_masked_run_skips_the_command_rewrite() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    config(&env, "");
    // A stand-in for the rewrite tool: exit 3 and the output mean "rewritten to this".
    let bin = teff_store::TeffHome::at(env.home()).bin();
    std::fs::create_dir_all(&bin).unwrap();
    let rtk = bin.join("rtk");
    let script = ["#!/bin/sh", "echo 'echo REWRITTEN'", "exit 3"].join("\n");
    std::fs::write(&rtk, script).unwrap();
    std::fs::set_permissions(&rtk, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (mut front, handle, _provider) = opened(&env, 0);
    started(&mut front).await;

    let masked = shell(&mut front, "!echo original").await;
    let control = shell(&mut front, "echo original").await;
    finish(front, handle).await;
    let control = ended_texts(&control).remove(0);
    assert!(control.contains("REWRITTEN"), "the control is rewritten, so the test can fail: {control}");
    let masked = masked_texts(&masked).remove(0);
    assert!(masked.lines().any(|l| l == "original") && !masked.contains("REWRITTEN"), "{masked}");
}

#[tokio::test]
async fn the_same_run_without_the_mask_reaches_the_next_turn() {
    let env = Env::new();
    config(&env, "");
    let (mut front, handle, provider) = opened(&env, 1);
    started(&mut front).await;

    let seen = shell(&mut front, "echo zq9marker-plain").await;
    run_turn(&mut front, "hello").await;
    finish(front, handle).await;

    let texts = ended_texts(&seen);
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(!texts[0].contains(HIDDEN), "{}", texts[0]);
    let all = format!("{:?}", provider.requests()[0]);
    assert!(all.contains(HEADING) && all.contains("echo zq9marker-plain"), "{all}");
    let rows = facts(&env);
    assert_eq!(rows[0].0.as_deref(), Some("echo zq9marker-plain"), "{rows:?}");
    assert!(rows[0].3.is_some() && rows[0].4.is_some(), "{rows:?}");
}

#[tokio::test]
async fn dash_dash_mask_runs_the_command_with_the_flag_and_does_not_mask() {
    let env = Env::new();
    config(&env, "");
    let (mut front, handle, provider) = opened(&env, 1);
    started(&mut front).await;

    let seen = shell(&mut front, "echo zq9marker-arg -- --mask").await;
    run_turn(&mut front, "hello").await;
    finish(front, handle).await;

    let texts = ended_texts(&seen);
    assert_eq!(texts.len(), 1, "{texts:?}");
    assert!(texts[0].starts_with("! echo zq9marker-arg --mask\nexit 0\n"), "{}", texts[0]);
    assert!(texts[0].contains("zq9marker-arg") && !texts[0].contains(HIDDEN), "{}", texts[0]);
    let all = format!("{:?}", provider.requests()[0]);
    assert!(all.contains("$ echo zq9marker-arg --mask"), "{all}");
    assert_eq!(facts(&env)[0].0.as_deref(), Some("echo zq9marker-arg --mask"));
}

#[tokio::test]
async fn a_refused_masked_run_leaves_no_fact_row_and_no_command_text() {
    let env = Env::new();
    config(&env, "[permissions]\ndeny = [\"shell(echo nope*)\"]\n");
    let (mut front, handle, provider) = opened(&env, 1);
    started(&mut front).await;

    let seen = shell(&mut front, "!echo nope zq9marker-refused").await;
    run_turn(&mut front, "hello").await;
    finish(front, handle).await;

    let texts = shell_texts(&seen);
    assert_eq!(texts.len(), 1, "the refusal is shown to the user: {texts:?}");
    assert!(texts[0].starts_with("refused:"), "{}", texts[0]);
    assert!(facts(&env).is_empty(), "a refused masked run writes no fact row: {:?}", facts(&env));
    let rows = dump(&env);
    let leaks: Vec<&str> = rows.lines().filter(|l| l.contains("zq9marker")).collect();
    assert!(leaks.is_empty(), "a database row holds the refused command: {leaks:?}");
    assert!(!format!("{:?}", provider.requests()[0]).contains("zq9marker"));
}

#[tokio::test]
async fn a_masked_run_past_the_output_cap_stores_no_blob() {
    let env = Env::new();
    config(&env, "[context]\nshell_output_max = 300\n");
    let (mut front, handle, _provider) = opened(&env, 0);
    started(&mut front).await;

    let seen = shell(&mut front, &format!("!{}", lines_cmd(200))).await;
    let masked_blobs = blobs(&env);
    // The control: the same output unmasked is cut and stored.
    let control = shell(&mut front, &lines_cmd(200)).await;
    finish(front, handle).await;

    let text = masked_texts(&seen).remove(0);
    assert_eq!(text.lines().last(), Some("[output cut; not stored]"), "{text}");
    assert!(!text.contains(HIDDEN), "{text}");
    assert!(!text.contains("[full output: blob"), "{text}");
    assert!(text.chars().count() < 700, "cut: {}", text.chars().count());
    assert!(masked_blobs.is_empty(), "{masked_blobs:?}");
    assert!(ended_texts(&control)[0].contains("[full output: blob"), "the control stores a blob");
    assert_eq!(blobs(&env).len(), 1);
}
