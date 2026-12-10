//! The process behind `!`: one shell line in the project root, owned by the session, cut and kept as a blob.

use std::io;
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use teff_store::Db;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::exec::owners;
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
    execute_with_harness(db, folder, root, session, command, timeout, max, crate::config::Harness::default()).await
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_with_harness(
    db: &Db, folder: &Path, root: &Path, session: &str, command: &str,
    timeout: Duration, max: usize, harness: crate::config::Harness,
) -> io::Result<Done> {
    let started = Instant::now();
    let (exit, output) = capture(session, root, command, timeout).await?;
    let ms = started.elapsed().as_millis() as u64;
    let mut shown = output.clone();
    if harness.cut && let Some(candidate) = cut(&output, max) {
        shown = match teff_store::blobs::put(db, folder, output.as_bytes()) {
            Ok(sha) => format!("{candidate}\n[full output: blob {sha}]"),
            Err(_) => candidate,
        };
    }
    Ok(Done {
        exit,
        header: header(exit, timeout),
        bytes_before: output.len() as u64,
        bytes_after: shown.len() as u64,
        shown,
        ms,
    })
}

/// [`execute_with_harness`] for a masked run: the same capture and cut, and nothing stored.
pub async fn execute_masked(
    root: &Path, session: &str, command: &str, timeout: Duration, max: usize, harness: crate::config::Harness,
) -> io::Result<Done> {
    let started = Instant::now();
    let (exit, output) = capture(session, root, command, timeout).await?;
    let ms = started.elapsed().as_millis() as u64;
    let mut shown = output.clone();
    if harness.cut && let Some(candidate) = cut(&output, max) {
        shown = format!("{candidate}\n[output cut; not stored]");
    }
    Ok(Done {
        exit,
        header: header(exit, timeout),
        bytes_before: output.len() as u64,
        bytes_after: shown.len() as u64,
        shown,
        ms,
    })
}

async fn read_some<R: AsyncRead + Unpin>(pipe: &mut Option<R>, buf: &mut [u8]) -> io::Result<usize> {
    match pipe {
        Some(p) => p.read(buf).await,
        None => std::future::pending().await,
    }
}

struct Capture {
    bytes: Vec<u8>,
    dropped: bool,
}

impl Capture {
    fn push(&mut self, data: &[u8]) {
        let room = MAX_CAPTURE.saturating_sub(self.bytes.len());
        if data.len() > room {
            self.dropped = true;
        }
        self.bytes.extend_from_slice(&data[..data.len().min(room)]);
    }
}

/// The exit code (`None`: timed out) and the merged output.
async fn capture(session: &str, root: &Path, command: &str, timeout: Duration) -> io::Result<(Option<i32>, String)> {
    let owner = owners().owner(session, None)?;
    let mut cmd = shell_command(command);
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = owner.spawn(cmd)?;
    let mut so = child.child_mut().stdout.take();
    let mut se = child.child_mut().stderr.take();
    let (mut a, mut b) = (vec![0u8; 8192], vec![0u8; 8192]);
    let mut cap = Capture { bytes: Vec::new(), dropped: false };
    let mut exit: Option<ExitStatus> = None;
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);

    let status = loop {
        if let Some(status) = exit
            && so.is_none()
            && se.is_none()
        {
            break Some(status);
        }
        tokio::select! {
            r = read_some(&mut so, &mut a) => match r {
                Ok(n) if n > 0 => cap.push(&a[..n]),
                _ => so = None,
            },
            r = read_some(&mut se, &mut b) => match r {
                Ok(n) if n > 0 => cap.push(&b[..n]),
                _ => se = None,
            },
            st = child.wait(), if exit.is_none() => exit = Some(st?),
            () = tokio::time::sleep(DRAIN_IDLE), if exit.is_some() => break exit,
            () = &mut deadline => break None,
        }
    };

    if status.is_none() {
        child.kill_tree().await;
        // The pipes close with the processes; take what was written before the kill.
        let _ = tokio::time::timeout(KILL_DRAIN, async {
            while so.is_some() || se.is_some() {
                tokio::select! {
                    r = read_some(&mut so, &mut a) => match r {
                        Ok(n) if n > 0 => cap.push(&a[..n]),
                        _ => so = None,
                    },
                    r = read_some(&mut se, &mut b) => match r {
                        Ok(n) if n > 0 => cap.push(&b[..n]),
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
    Ok((status.map(|s| s.code().unwrap_or(-1)), output.trim_end().to_string()))
}
