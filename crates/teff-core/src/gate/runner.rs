use crate::engine::TurnIo;
use crate::exec::ProcessOwner;
use crate::protocol::Event;
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use teff_gate::evidence::CheckRun;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

pub const CHECK_TIMEOUT: Duration = Duration::from_secs(600);

/// The `first_error` of a failed check that printed nothing to go on.
pub const NO_DETAIL: &str = "check exited unsuccessfully";

pub async fn run(command: &str, root: &Path, io: &TurnIo) -> CheckRun {
    run_with_timeout(command, root, io, CHECK_TIMEOUT).await
}

/// The smaller deadline is also useful to callers cancelling checks during shutdown.
pub async fn run_with_timeout(
    command: &str,
    root: &Path,
    io: &TurnIo,
    timeout: Duration,
) -> CheckRun {
    detailed(command, root, io, timeout).await.run
}

async fn detailed(command: &str, root: &Path, io: &TurnIo, timeout: Duration) -> Detailed {
    io.emit(Event::Status {
        role: crate::protocol::Role::Reviewer,
        task: None,
        verb: "checking".into(),
        target: command.into(),
        reason: None,
    })
    .await;
    let started_ms = teff_store::now_ms();
    match execute(command, root, io, timeout).await {
        Ok(done) => Detailed { started_ms, finished_ms: teff_store::now_ms(), ..done },
        Err(e) => Detailed {
            run: CheckRun {
                command: command.into(),
                ok: false,
                first_error: Some(e.to_string()),
                tail: String::new(),
            },
            exit_code: None,
            sha256: hex(&Sha256::digest(b"")),
            blob: Vec::new(),
            started_ms,
            finished_ms: teff_store::now_ms(),
        },
    }
}
fn shell(command: &str) -> Command {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("powershell.exe");
        cmd.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            command,
        ]);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", command]);
        cmd
    }
}
#[derive(Default)]
struct Capture {
    tail: Vec<u8>,
    line: Vec<u8>,
    first_error: Option<String>,
    blob: Vec<u8>,
}
fn keep_last(buf: &mut Vec<u8>, max: usize) {
    if buf.len() > max {
        buf.drain(..buf.len() - max);
    }
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
const BLOB_CAP: usize = 64 * 1024;
const SPILL_AT: usize = 1024 * 1024;

/// Stderr waiting to be hashed after stdout: in memory up to `SPILL_AT`, the rest in a temporary file.
#[derive(Default)]
struct Later {
    mem: Vec<u8>,
    file: Option<(std::fs::File, PathBuf)>,
    spilled: u64,
    broken: bool,
}
impl Later {
    fn push(&mut self, bytes: &[u8]) {
        self.mem.extend_from_slice(bytes);
        if self.mem.len() < SPILL_AT || self.broken {
            return;
        }
        if self.file.is_none() {
            self.file = spill_file().ok();
        }
        // A file that cannot be written leaves the rest in memory, so the hash stays whole.
        let written = self.file.as_mut().is_some_and(|(file, _)| file.write_all(&self.mem).is_ok());
        if written {
            self.spilled += self.mem.len() as u64;
            self.mem.clear();
        } else {
            self.broken = true;
        }
    }
    fn hash_into(&mut self, hash: &mut Sha256) -> std::io::Result<()> {
        if let Some((file, _)) = &mut self.file {
            file.rewind()?;
            let mut spilled = file.take(self.spilled);
            let mut buf = [0; 8192];
            loop {
                let n = spilled.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hash.update(&buf[..n]);
            }
        }
        hash.update(&self.mem);
        Ok(())
    }
}
impl Drop for Later {
    fn drop(&mut self) {
        if let Some((file, path)) = self.file.take() {
            drop(file);
            let _ = std::fs::remove_file(path);
        }
    }
}
fn spill_file() -> std::io::Result<(std::fs::File, PathBuf)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = format!("teff-check-{}-{}-{}", std::process::id(), teff_store::now_ms(), NEXT.fetch_add(1, Ordering::Relaxed));
    let path = std::env::temp_dir().join(name);
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    Ok((options.open(&path)?, path))
}
impl Capture {
    fn push(&mut self, bytes: &[u8]) {
        self.tail.extend_from_slice(bytes);
        keep_last(&mut self.tail, 4096);
        self.blob.extend_from_slice(bytes);
        keep_last(&mut self.blob, BLOB_CAP);
        if self.first_error.is_none() {
            for &byte in bytes {
                if byte == b'\n' {
                    self.line_end();
                } else if self.line.len() < 8192 {
                    self.line.push(byte);
                }
            }
        }
    }
    fn line_end(&mut self) {
        let line = String::from_utf8_lossy(&self.line);
        if self.first_error.is_none() && crate::tools::cut::is_error_line(&line) {
            self.first_error = Some(line.trim().chars().take(200).collect());
        }
        self.line.clear();
    }
}
/// The last two non-empty lines of the output, the last 200 characters of them.
fn last_lines(text: &str) -> String {
    let mut lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).rev().take(2).collect();
    lines.reverse();
    let joined = lines.join("\n");
    let skip = joined.chars().count().saturating_sub(200);
    joined.chars().skip(skip).collect()
}

/// A matched error line, or the last lines of its stream when it opens a traceback.
fn detail(line: String, stream: &str) -> String {
    if !line.contains("Traceback (most recent call last)") {
        return line;
    }
    Some(last_lines(stream)).filter(|s| !s.is_empty()).unwrap_or(line)
}
async fn read<R: AsyncRead + Unpin>(
    pipe: &mut Option<R>,
    buf: &mut [u8],
) -> std::io::Result<usize> {
    match pipe {
        Some(pipe) => pipe.read(buf).await,
        None => std::future::pending().await,
    }
}
async fn execute(
    command: &str,
    root: &Path,
    io: &TurnIo,
    timeout: Duration,
) -> std::io::Result<Detailed> {
    let owner = ProcessOwner::new("gate")?;
    let mut cmd = shell(command);
    cmd.current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = owner.spawn(cmd)?;
    let (mut stdout, mut stderr) = (
        child.child_mut().stdout.take(),
        child.child_mut().stderr.take(),
    );
    let (mut a, mut b) = ([0; 8192], [0; 8192]);
    let (mut out, mut err) = (Capture::default(), Capture::default());
    let (mut hash, mut later) = (Sha256::new(), Later::default());
    let mut status: Option<std::process::ExitStatus> = None;
    let mut failure = None;
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut cancel = io.cancel_rx();
    loop {
        if *cancel.borrow() {
            failure = Some("check cancelled".to_string());
            break;
        }
        if status.is_some() && stdout.is_none() && stderr.is_none() {
            break;
        }
        tokio::select! {
            n=read(&mut stdout,&mut a)=>match n {Ok(n) if n>0=>{hash.update(&a[..n]);out.push(&a[..n]);},_=>stdout=None},
            n=read(&mut stderr,&mut b)=>match n {Ok(n) if n>0=>{later.push(&b[..n]);err.push(&b[..n]);},_=>stderr=None},
            result=child.wait(),if status.is_none()=>status=Some(result?),
            ()=&mut deadline=>{failure=Some("check timed out after 10-minute limit".into());break;},
            changed=cancel.changed()=>if changed.is_err() { failure=Some("check cancelled".into());break; },
        }
    }
    if failure.is_some() {
        child.kill_tree().await;
    }
    // Completed shells can leave descendants holding inherited pipes; the owner sweeps those too.
    owner.sweep();
    out.line_end();
    err.line_end();
    let lossy = |b: &[u8]| String::from_utf8_lossy(b).replace("\r\n", "\n");
    let (out_text, err_text) = (lossy(&out.tail), lossy(&err.tail));
    let mut bytes = out.tail;
    bytes.extend(err.tail);
    let text = lossy(&bytes);
    let tail: String = text
        .chars()
        .rev()
        .take(400)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    let ok = failure.is_none() && status.is_some_and(|s| s.success());
    let exit_code = if failure.is_none() { status.and_then(|s| s.code()) } else { None };
    later.hash_into(&mut hash)?;
    let mut blob = out.blob;
    blob.extend(err.blob);
    keep_last(&mut blob, BLOB_CAP);
    let first_error = failure
        .or_else(|| out.first_error.map(|line| detail(line, &out_text)))
        .or_else(|| err.first_error.map(|line| detail(line, &err_text)))
        .or_else(|| (!ok).then(|| Some(last_lines(&text)).filter(|s| !s.is_empty()).unwrap_or_else(|| NO_DETAIL.into())));
    Ok(Detailed {
        run: CheckRun {
            command: command.into(),
            ok,
            first_error,
            tail,
        },
        exit_code,
        sha256: hex(&hash.finalize()),
        blob,
        started_ms: 0,
        finished_ms: 0,
    })
}

/// A check run with what the evidence table keeps of it.
#[derive(Clone, Debug)]
pub struct Detailed {
    pub run: CheckRun,
    /// `None` on a timeout or a cancel.
    pub exit_code: Option<i32>,
    /// SHA-256 hex of the whole output, stdout then stderr.
    pub sha256: String,
    /// The last 64 KiB of the output.
    pub blob: Vec<u8>,
    pub started_ms: i64,
    pub finished_ms: i64,
}

// [SOT:gate:run-detailed] `run` plus the exit code, the hash of the full output and its last 64 KiB.
pub async fn run_detailed(command: &str, root: &Path, io: &TurnIo) -> Detailed {
    detailed(command, root, io, CHECK_TIMEOUT).await
}

/// `run_detailed` with the caller's deadline in place of `CHECK_TIMEOUT`.
pub async fn run_detailed_with_timeout(command: &str, root: &Path, io: &TurnIo, timeout: Duration) -> Detailed {
    detailed(command, root, io, timeout).await
}
