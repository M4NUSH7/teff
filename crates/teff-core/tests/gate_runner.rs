use std::time::Duration;
use teff_core::engine::TurnIo;
use teff_core::gate::runner;
use teff_core::protocol::Event;
use teff_core::session::Approvals;
use tokio::sync::{mpsc, watch};

#[tokio::test]
async fn gate_owned_checks_report_status_errors_bounded_tail_and_timeout() {
    let dir = tempfile::tempdir().unwrap();
    let (events, mut rx) = mpsc::channel(20);
    let (_cancel, flag) = watch::channel(false);
    let io = TurnIo::detached(1, events, flag, Approvals::DenyAll);
    let run = runner::run("echo check-ok", dir.path(), &io).await;
    assert!(run.ok);
    assert!(run.tail.contains("check-ok"));
    assert!(
        matches!(rx.recv().await,Some(Event::Status {verb,target,..}) if verb=="checking" && target=="echo check-ok")
    );
    let run = runner::run(
        "echo 'error: first failure'; echo tail; exit 1",
        dir.path(),
        &io,
    )
    .await;
    assert!(!run.ok);
    assert_eq!(run.first_error.as_deref(), Some("error: first failure"));
    let large = if cfg!(windows) {
        "1..5000 | ForEach-Object { Write-Output 'a long line of output' }"
    } else {
        "i=0; while [ $i -lt 5000 ]; do echo 'a long line of output'; i=$((i+1)); done"
    };
    let run = runner::run(large, dir.path(), &io).await;
    assert!(run.ok);
    assert!(run.tail.chars().count() <= 400);
    assert!(run.tail.contains("a long line of output"));
    let wait = if cfg!(windows) {
        "Start-Sleep -Seconds 30"
    } else {
        "sleep 30"
    };
    let run = runner::run_with_timeout(wait, dir.path(), &io, Duration::from_millis(80)).await;
    assert!(!run.ok);
    assert!(run.first_error.unwrap().contains("timed out"));
}
#[tokio::test]
async fn a_traceback_detail_is_its_last_lines() {
    let dir = tempfile::tempdir().unwrap();
    let (events, _rx) = mpsc::channel(20);
    let (_cancel, flag) = watch::channel(false);
    let io = TurnIo::detached(1, events, flag, Approvals::DenyAll);
    let command = "echo 'Traceback (most recent call last):'; echo '  assert x'; echo 'AssertionError: boom'; echo ''; exit 1";
    let run = runner::run(command, dir.path(), &io).await;
    assert!(!run.ok);
    assert_eq!(run.first_error.as_deref(), Some("assert x\nAssertionError: boom"));
}
#[tokio::test]
async fn gate_cancelled_check_is_not_a_success() {
    let dir = tempfile::tempdir().unwrap();
    let (events, _rx) = mpsc::channel(4);
    let (_cancel, flag) = watch::channel(true);
    let io = TurnIo::detached(1, events, flag, Approvals::DenyAll);
    let run = runner::run("echo cancelled", dir.path(), &io).await;
    assert!(!run.ok);
    assert_eq!(run.first_error.as_deref(), Some("check cancelled"));
}

#[tokio::test]
async fn a_failed_check_with_no_error_line_gives_its_last_lines() {
    let dir = tempfile::tempdir().unwrap();
    let (events, _rx) = mpsc::channel(20);
    let (_cancel, flag) = watch::channel(false);
    let io = TurnIo::detached(1, events, flag, Approvals::DenyAll);
    let run = runner::run("echo one; echo two; echo three; exit 1", dir.path(), &io).await;
    assert!(!run.ok);
    assert_eq!(run.first_error.as_deref(), Some("two\nthree"));
    let run = runner::run("exit 1", dir.path(), &io).await;
    assert_eq!(run.first_error.as_deref(), Some(runner::NO_DETAIL), "no output keeps the generic text");
}

#[tokio::test]
async fn a_long_traceback_keeps_the_exception() {
    let dir = tempfile::tempdir().unwrap();
    let (events, _rx) = mpsc::channel(20);
    let (_cancel, flag) = watch::channel(false);
    let io = TurnIo::detached(1, events, flag, Approvals::DenyAll);
    let long = "x".repeat(250);
    for opener in ["Traceback (most recent call last):", "python : Traceback (most recent call last):"] {
        let command = format!("echo '{opener}'; echo '{long}'; echo 'AssertionError: boom'; exit 1");
        let run = runner::run(&command, dir.path(), &io).await;
        let detail = run.first_error.unwrap();
        assert!(detail.ends_with("AssertionError: boom"), "{opener}: {detail}");
        assert!(detail.chars().count() <= 200, "{detail}");
    }
}
