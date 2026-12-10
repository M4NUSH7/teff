use crate::engine::TurnIo;
use crate::exec::ProcessOwner;
use crate::protocol::Event;
use std::path::Path;
use std::process::Stdio;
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
    io.emit(Event::Status {
        role: crate::protocol::Role::Reviewer,
        task: None,
        verb: "checking".into(),
        target: command.into(),
        reason: None,
    })
    .await;
    let result = execute(command, root, io, timeout).await;
    match result {
        Ok(run) => run,
        Err(e) => CheckRun {
            command: command.into(),
            ok: false,
            first_error: Some(e.to_string()),
            tail: String::new(),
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
}
impl Capture {
    fn push(&mut self, bytes: &[u8]) {
        self.tail.extend_from_slice(bytes);
        if self.tail.len() > 4096 {
            self.tail.drain(..self.tail.len() - 4096);
        }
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
) -> std::io::Result<CheckRun> {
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
    let mut status = None;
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
            n=read(&mut stdout,&mut a)=>match n {Ok(n) if n>0=>out.push(&a[..n]),_=>stdout=None},
            n=read(&mut stderr,&mut b)=>match n {Ok(n) if n>0=>err.push(&b[..n]),_=>stderr=None},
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
    let first_error = failure
        .or_else(|| out.first_error.map(|line| detail(line, &out_text)))
        .or_else(|| err.first_error.map(|line| detail(line, &err_text)))
        .or_else(|| (!ok).then(|| Some(last_lines(&text)).filter(|s| !s.is_empty()).unwrap_or_else(|| NO_DETAIL.into())));
    Ok(CheckRun {
        command: command.into(),
        ok,
        first_error,
        tail,
    })
}
