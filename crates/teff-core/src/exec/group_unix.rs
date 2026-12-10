//! Unix process trees through process groups. Each child leads its own group; kills go to
//! the whole group through the `kill` executable, so no `unsafe` is needed. A SIGKILLed teff
//! cannot reach its children from here (spec, open questions): they are swept on every normal
//! exit.

use std::os::unix::process::CommandExt;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use tokio::process::{Child, Command};

const GRACE: Duration = Duration::from_secs(2);

pub fn prepare(cmd: &mut Command) {
    cmd.as_std_mut().process_group(0);
}

/// A child's process group (the child is its leader).
pub struct Group {
    pgid: Option<u32>,
    gone: AtomicBool,
}

impl Group {
    pub fn attach(child: &Child) -> Group {
        Group {
            pgid: child.id(),
            gone: AtomicBool::new(false),
        }
    }

    /// Sends `signal` to the group; true when the group exists.
    fn signal(&self, signal: &str) -> bool {
        let Some(pgid) = self.pgid else { return false };
        std::process::Command::new("kill")
            .args([signal, "--", &format!("-{pgid}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }

    /// SIGTERM, then SIGKILL after two seconds when the group is still there.
    pub fn terminate(&self) {
        if self.gone.load(Ordering::Relaxed) || !self.signal("-TERM") {
            return;
        }
        let start = Instant::now();
        while start.elapsed() < GRACE {
            std::thread::sleep(Duration::from_millis(50));
            if !self.signal("-0") {
                return;
            }
        }
        self.signal("-KILL");
    }

    /// True once a check found the group empty.
    pub fn gone(&self) -> bool {
        self.gone.load(Ordering::Relaxed)
    }

    /// Called after the leader exits: remembers whether anything is left in the group, so a
    /// later sweep never signals a recycled group id.
    pub fn note_exit(&self) {
        if !self.signal("-0") {
            self.gone.store(true, Ordering::Relaxed);
        }
    }
}

pub async fn kill_tree(group: &Group, child: &mut Child) {
    if group.signal("-TERM") && tokio::time::timeout(GRACE, child.wait()).await.is_err() {
        group.signal("-KILL");
    }
    let _ = child.start_kill();
    let _ = child.wait().await;
}
