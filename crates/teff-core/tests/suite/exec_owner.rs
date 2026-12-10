//! Process ownership: nothing a tool starts outlives its owner.

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use teff_core::exec::{ProcessOwner, SweepHook, owners};
use teff_core::hooks::{Hook, HookEvent};
use teff_core::protocol::{AgentId, SessionId};
use tokio::process::Command;

/// A shell that starts a grandchild sleeping 60 s, writes the grandchild's pid to `pidfile`,
/// then sleeps itself.
fn shell_with_grandchild(pidfile: &Path) -> Command {
    let pidfile = pidfile.to_string_lossy().into_owned();
    if cfg!(windows) {
        let script = format!(
            "$p = Start-Process -FilePath powershell.exe -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 60' -PassThru -WindowStyle Hidden; Set-Content -Path '{pidfile}' -Value $p.Id; Start-Sleep -Seconds 60"
        );
        let mut c = Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", &script]);
        c
    } else {
        let script = format!("sleep 60 & echo $! > '{pidfile}'; sleep 60");
        let mut c = Command::new("/bin/sh");
        c.args(["-c", &script]);
        c
    }
}

fn sleeper() -> Command {
    if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "Start-Sleep -Seconds 60"]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "sleep 60"]);
        c
    }
}

fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
            .stdin(Stdio::null())
            .output()
            .expect("tasklist runs");
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        // A killed child whose handle the test still holds is a zombie until reaped, and
        // `kill -0` succeeds on a zombie; `ps` shows its state as `Z`.
        let out = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .expect("ps runs");
        let stat = String::from_utf8_lossy(&out.stdout);
        let stat = stat.trim();
        !stat.is_empty() && !stat.starts_with('Z')
    }
}

async fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < limit, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn grandchild_pid(pidfile: &Path) -> u32 {
    let mut pid = 0;
    wait_for("the grandchild to start", Duration::from_secs(30), || {
        pid = std::fs::read_to_string(pidfile)
            .ok()
            .and_then(|t| t.trim_start_matches('\u{feff}').trim().parse().ok())
            .unwrap_or(0);
        pid != 0
    })
    .await;
    pid
}

async fn gone(what: &str, pid: u32) {
    wait_for(&format!("{what} (pid {pid}) to die"), Duration::from_secs(10), || !alive(pid)).await;
}

#[tokio::test]
async fn exec_dropping_the_owner_leaves_no_process() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("grandchild.pid");
    let owner = ProcessOwner::new("drop-test").unwrap();
    let child = owner.spawn(shell_with_grandchild(&pidfile)).unwrap();
    let shell = child.id().expect("a pid");
    let grandchild = grandchild_pid(&pidfile).await;
    assert!(alive(shell) && alive(grandchild), "both run before the owner goes");

    // The child handle stays alive: it is the owner going away that kills the tree.
    drop(owner);
    gone("the shell", shell).await;
    gone("its grandchild", grandchild).await;
    drop(child);
}

#[tokio::test]
async fn exec_sweep_kills_every_tree_of_the_owner() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("grandchild.pid");
    let owner = ProcessOwner::new("sweep-test").unwrap();
    let a = owner.spawn(shell_with_grandchild(&pidfile)).unwrap();
    let b = owner.spawn(sleeper()).unwrap();
    let grandchild = grandchild_pid(&pidfile).await;
    let (pa, pb) = (a.id().unwrap(), b.id().unwrap());
    assert!(alive(pa) && alive(pb) && alive(grandchild));

    owner.sweep();
    gone("the first shell", pa).await;
    gone("its grandchild", grandchild).await;
    gone("the second shell", pb).await;
}

#[tokio::test]
async fn exec_kill_tree_kills_one_child_and_its_descendants_only() {
    let dir = tempfile::tempdir().unwrap();
    let pidfile = dir.path().join("grandchild.pid");
    let owner = ProcessOwner::new("kill-test").unwrap();
    let mut a = owner.spawn(shell_with_grandchild(&pidfile)).unwrap();
    let b = owner.spawn(sleeper()).unwrap();
    let grandchild = grandchild_pid(&pidfile).await;
    let (pa, pb) = (a.id().unwrap(), b.id().unwrap());

    a.kill_tree().await;
    gone("the killed shell", pa).await;
    gone("its grandchild", grandchild).await;
    assert!(alive(pb), "the owner's other child is left alone");
    drop(owner);
    gone("the other child, with its owner", pb).await;
}

#[tokio::test]
async fn exec_a_finished_child_is_reaped_and_the_owner_still_works() {
    let owner = ProcessOwner::new("reap-test").unwrap();
    let mut quick = if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "exit 7"]);
        c
    } else {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "exit 7"]);
        c
    };
    quick.stdin(Stdio::null());
    let mut child = owner.spawn(quick).unwrap();
    assert_eq!(child.wait().await.unwrap().code(), Some(7));
    // Spawning again prunes the finished one and works.
    let mut again = owner.spawn(sleeper()).unwrap();
    let pid = again.id().unwrap();
    again.kill_tree().await;
    gone("the sleeper", pid).await;
}

fn subagent_stop(session: &str, agent: &str) -> HookEvent {
    HookEvent::SubagentStop {
        session: SessionId(session.into()),
        agent: AgentId(agent.into()),
        ok: true,
        summary: String::new(),
    }
}

#[tokio::test]
async fn exec_subagent_stop_sweeps_that_agents_owner_only() {
    let session = "sweep-hook-subagent";
    let a1 = owners().owner(session, Some("a1")).unwrap();
    let a2 = owners().owner(session, Some("a2")).unwrap();
    let own = owners().owner(session, None).unwrap();
    let (c1, c2, c3) = (
        a1.spawn(sleeper()).unwrap(),
        a2.spawn(sleeper()).unwrap(),
        own.spawn(sleeper()).unwrap(),
    );
    let (p1, p2, p3) = (c1.id().unwrap(), c2.id().unwrap(), c3.id().unwrap());

    SweepHook.run(&subagent_stop(session, "a1")).await;
    gone("agent a1's process", p1).await;
    assert!(alive(p2) && alive(p3), "other owners are untouched");

    // A new call by the same agent gets a fresh owner.
    let again = owners().owner(session, Some("a1")).unwrap();
    assert!(!std::sync::Arc::ptr_eq(&again, &a1));

    owners().sweep_session(session);
    gone("agent a2's process", p2).await;
    gone("the session agent's process", p3).await;
}

#[tokio::test]
async fn exec_session_end_sweeps_every_owner_of_the_session() {
    let (session, other) = ("sweep-hook-end", "sweep-hook-other-session");
    let a1 = owners().owner(session, Some("a1")).unwrap();
    let own = owners().owner(session, None).unwrap();
    let foreign = owners().owner(other, None).unwrap();
    let (c1, c2, c3) = (
        a1.spawn(sleeper()).unwrap(),
        own.spawn(sleeper()).unwrap(),
        foreign.spawn(sleeper()).unwrap(),
    );
    let (p1, p2, p3) = (c1.id().unwrap(), c2.id().unwrap(), c3.id().unwrap());

    SweepHook.run(&HookEvent::SessionEnd { session: SessionId(session.into()) }).await;
    gone("agent a1's process", p1).await;
    gone("the session agent's process", p2).await;
    assert!(alive(p3), "another session's processes are not ours to kill");
    owners().sweep_session(other);
    gone("the other session's process", p3).await;
}

#[test]
fn exec_sweep_hook_wants_only_subagent_stop_and_session_end() {
    use teff_core::hooks::HookKind::*;
    for kind in [SessionStart, UserPrompt, PreTool, PostTool, GateResult, SubagentStart, PreGit, PreCompact, TurnEnd] {
        assert!(!SweepHook.wants(kind, None), "{kind:?}");
    }
    assert!(SweepHook.wants(SubagentStop, None) && SweepHook.wants(SessionEnd, None));
}
