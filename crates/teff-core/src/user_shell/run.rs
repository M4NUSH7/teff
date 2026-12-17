//! The process behind `!`: one shell line in the project root, owned by the session, cut and kept as a blob.

use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use teff_store::Db;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::exec::{OwnedChild, owners};
use crate::jobs::JobHandle;
use crate::protocol::JobState;
use crate::tools::cut::cut;
use crate::tools::shell_command;

/// How long a `!` line may run before its tree is killed.
pub const TIMEOUT: Duration = Duration::from_secs(120);
/// Output kept in memory; the rest is read and dropped.
const MAX_CAPTURE: usize = 64 * 1024 * 1024;
/// After the shell exits, how long to wait for a silent pipe a background process still holds.
const DRAIN_IDLE: Duration = Duration::from_millis(300);
const KILL_DRAIN: Duration = Duration::from_millis(500);

/// A finished run: the shown output is already cut, the full text is in the blob.
pub struct Done {
    pub exit: Option<i32>,
    pub header: String,
    pub shown: String,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub ms: u64,
    /// The run was stopped from the jobs list.
    pub killed: bool,
}

/// `exit N` or the timeout text.
pub fn header(exit: Option<i32>, timeout: Duration) -> String {
    match exit {
        Some(code) => format!("exit {code}"),
        None => {
            let secs = timeout.as_secs_f64();
            let secs = if secs.fract() == 0.0 { format!("{secs:.0}") } else { format!("{secs:.1}") };
            format!("timed out after {secs} s")
        }
    }
}

/// The header of a run: `stopped` when it was killed from the jobs list.
fn header_of(captured: &Captured, timeout: Duration) -> String {
    if captured.killed { "stopped".to_string() } else { header(captured.exit, timeout) }
}

/// Runs `command` as the user in `root`; output beyond `max` characters is cut and stored as a blob.
pub async fn execute(
    db: &Db,
    folder: &Path,
    root: &Path,
    session: &str,
    command: &str,
    timeout: Duration,
    max: usize,
) -> io::Result<Done> {
    execute_with_harness(db, folder, root, session, command, timeout, max, crate::config::Harness::default(), None).await
}

/// [`execute`] with the harness and, when the run is listed, its job: it gets the output and can stop the run.
#[allow(clippy::too_many_arguments)]
pub async fn execute_with_harness(
    db: &Db, folder: &Path, root: &Path, session: &str, command: &str,
    timeout: Duration, max: usize, harness: crate::config::Harness, job: Option<&JobHandle>,
) -> io::Result<Done> {
    let started = Instant::now();
    let captured = capture(session, root, command, timeout, job).await?;
    let ms = started.elapsed().as_millis() as u64;
    let mut shown = captured.output.clone();
    if harness.cut && let Some(candidate) = cut(&captured.output, max) {
        shown = match teff_store::blobs::put(db, folder, captured.output.as_bytes()) {
            Ok(sha) => format!("{candidate}\n[full output: blob {sha}]"),
            Err(_) => candidate,
        };
    }
    Ok(Done {
        exit: captured.exit,
        header: header_of(&captured, timeout),
        bytes_before: captured.output.len() as u64,
        bytes_after: shown.len() as u64,
        shown,
        ms,
        killed: captured.killed,
    })
}

/// [`execute_with_harness`] for a masked run: the same capture and cut, and nothing stored.
pub async fn execute_masked(
    root: &Path, session: &str, command: &str, timeout: Duration, max: usize, harness: crate::config::Harness,
    job: Option<&JobHandle>,
) -> io::Result<Done> {
    let started = Instant::now();
    let captured = capture(session, root, command, timeout, job).await?;
    let ms = started.elapsed().as_millis() as u64;
    let mut shown = captured.output.clone();
    if harness.cut && let Some(candidate) = cut(&captured.output, max) {
        shown = format!("{candidate}\n[output cut; not stored]");
    }
    Ok(Done {
        exit: captured.exit,
        header: header_of(&captured, timeout),
        bytes_before: captured.output.len() as u64,
        bytes_after: shown.len() as u64,
        shown,
        ms,
        killed: captured.killed,
    })
}

async fn read_some<R: AsyncRead + Unpin>(pipe: &mut Option<R>, buf: &mut [u8]) -> io::Result<usize> {
    match pipe {
        Some(p) => p.read(buf).await,
        None => std::future::pending().await,
    }
}

/// Resolves when the job is stopped; never without one.
async fn stopped(job: Option<&JobHandle>) {
    match job {
        Some(job) => job.killed().await,
        None => std::future::pending().await,
    }
}

struct Capture {
    bytes: Vec<u8>,
    dropped: bool,
    /// False for a background command: its output lives in the job's tail only.
    keep: bool,
}

impl Capture {
    fn push(&mut self, data: &[u8], job: Option<&JobHandle>) {
        if let Some(job) = job {
            job.push(data);
        }
        if !self.keep {
            return;
        }
        let room = MAX_CAPTURE.saturating_sub(self.bytes.len());
        if data.len() > room {
            self.dropped = true;
        }
        self.bytes.extend_from_slice(&data[..data.len().min(room)]);
    }
}

enum Ending {
    Exited(ExitStatus),
    Timeout,
    Killed,
}

/// How a command ended and what it printed.
struct Captured {
    /// `None`: timed out or stopped.
    exit: Option<i32>,
    killed: bool,
    output: String,
}

/// Starts `command` in `root` as a child of the session's process owner.
pub fn start(session: &str, root: &Path, command: &str) -> io::Result<OwnedChild> {
    let owner = owners().owner(session, None)?;
    let mut cmd = shell_command(command);
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    owner.spawn(cmd)
}

async fn capture(
    session: &str, root: &Path, command: &str, timeout: Duration, job: Option<&JobHandle>,
) -> io::Result<Captured> {
    drive(start(session, root, command)?, Some(timeout), job, true).await
}

/// Reads `child` to its end: the exit code, a timeout (`None`: no limit) or a stop from the job.
async fn drive(
    mut child: OwnedChild, timeout: Option<Duration>, job: Option<&JobHandle>, keep: bool,
) -> io::Result<Captured> {
    let mut so = child.child_mut().stdout.take();
    let mut se = child.child_mut().stderr.take();
    let (mut a, mut b) = (vec![0u8; 8192], vec![0u8; 8192]);
    let mut cap = Capture { bytes: Vec::new(), dropped: false, keep };
    let mut exit: Option<ExitStatus> = None;
    let deadline = tokio::time::sleep(timeout.unwrap_or_default());
    tokio::pin!(deadline);

    let ending = loop {
        if let Some(status) = exit
            && so.is_none()
            && se.is_none()
        {
            break Ending::Exited(status);
        }
        tokio::select! {
            r = read_some(&mut so, &mut a) => match r {
                Ok(n) if n > 0 => cap.push(&a[..n], job),
                _ => so = None,
            },
            r = read_some(&mut se, &mut b) => match r {
                Ok(n) if n > 0 => cap.push(&b[..n], job),
                _ => se = None,
            },
            st = child.wait(), if exit.is_none() => exit = Some(st?),
            () = tokio::time::sleep(DRAIN_IDLE), if exit.is_some() => {
                break Ending::Exited(exit.expect("exit is set"));
            }
            () = &mut deadline, if timeout.is_some() => break Ending::Timeout,
            () = stopped(job) => break Ending::Killed,
        }
    };

    if !matches!(ending, Ending::Exited(_)) {
        child.kill_tree().await;
        // The pipes close with the processes; take what was written before the kill.
        let _ = tokio::time::timeout(KILL_DRAIN, async {
            while so.is_some() || se.is_some() {
                tokio::select! {
                    r = read_some(&mut so, &mut a) => match r {
                        Ok(n) if n > 0 => cap.push(&a[..n], job),
                        _ => so = None,
                    },
                    r = read_some(&mut se, &mut b) => match r {
                        Ok(n) if n > 0 => cap.push(&b[..n], job),
                        _ => se = None,
                    },
                }
            }
        })
        .await;
    }

    let mut output = String::from_utf8_lossy(&cap.bytes).replace("\r\n", "\n");
    if cap.dropped {
        output.push_str("\n[output beyond 64 MiB was discarded]");
    }
    let exit = match &ending {
        Ending::Exited(status) => Some(status.code().unwrap_or(-1)),
        Ending::Timeout | Ending::Killed => None,
    };
    Ok(Captured { exit, killed: matches!(ending, Ending::Killed), output: output.trim_end().to_string() })
}

/// Runs a started background command to its end, with no time limit, and ends its job.
pub async fn background(child: OwnedChild, job: JobHandle) -> JobState {
    let state = match drive(child, None, Some(&job), false).await {
        Ok(captured) if captured.killed => JobState::Killed,
        Ok(captured) => JobState::Done { exit: captured.exit.unwrap_or(-1) },
        Err(e) => JobState::Failed { reason: e.to_string() },
    };
    job.finish(state.clone());
    state
}
