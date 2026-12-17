//! `shell`: one command through PowerShell (Windows) or `/bin/sh`, owned by the agent's
//! process owner, with RTK rewriting before the permission check and a cut on long output.

use std::path::PathBuf;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use crate::engine::wait_cancel;
use crate::exec::owners;
use crate::jobs::{JobHandle, NewJob};
use crate::protocol::{JobOrigin, JobState, ToolStatus};
use crate::tool::{Action, ActionError, ActionKind, Compression, Method, Tool, ToolCx, ToolDef, ToolOutput};

use super::cut::{cut, is_error_line};
use super::{Core, opt_str, opt_u64, rtk, short, str_arg};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
/// Output kept in memory; the rest is read and dropped.
const MAX_CAPTURE: usize = 64 * 1024 * 1024;
/// After the shell exits, how long to wait for a silent pipe a background process still holds.
const DRAIN_IDLE: Duration = Duration::from_millis(300);
const KILL_DRAIN: Duration = Duration::from_millis(500);

pub(crate) struct ShellTool {
    def: ToolDef,
    core: Arc<Core>,
    /// A reviewer's shell runs only these commands.
    allow: Option<Vec<String>>,
}

impl ShellTool {
    pub fn new(core: Arc<Core>, allow: Option<Vec<String>>) -> Self {
        let shell = if cfg!(windows) { "PowerShell" } else { "sh" };
        ShellTool {
            def: ToolDef {
                name: "shell".into(),
                description: format!(
                    "Run a command with {shell} in the project. Example: {{\"command\": \
                     \"cargo check\"}}."
                ),
                schema: json!({
                    "type": "object",
                    "properties": {
                        "command": {"type": "string"},
                        "timeout_ms": {"type": "integer", "minimum": 1, "maximum": 600000},
                        "cwd": {"type": "string", "description": "Project-relative folder"}
                    },
                    "required": ["command"]
                }),
                read_only: false,
            },
            core,
            allow,
        }
    }

    fn parse<'a>(&self, input: &'a Value, cx: &ToolCx) -> Result<Parsed<'a>, String> {
        let command = str_arg(input, "command")?;
        if command.trim().is_empty() {
            return Err("`command` must not be empty".into());
        }
        if let Some(allow) = &self.allow
            && cx.access.is_none()
            && !allow.iter().any(|c| c == command.trim())
        {
            return Err(format!("not a check command: {}", short(command)));
        }
        let timeout_ms = match opt_u64(input, "timeout_ms")? {
            None => DEFAULT_TIMEOUT_MS,
            Some(0) => return Err("`timeout_ms` must be positive".into()),
            Some(n) => n.min(MAX_TIMEOUT_MS),
        };
        let cwd = match opt_str(input, "cwd")? {
            None => cx.root.clone(),
            Some(c) => {
                let abs = cx.resolve(c);
                if cx.rel(&abs).is_none() {
                    return Err(format!("cwd must stay inside the project: {c}"));
                }
                abs
            }
        };
        Ok(Parsed {
            command,
            timeout: Duration::from_millis(timeout_ms),
            cwd,
        })
    }
}

struct Parsed<'a> {
    command: &'a str,
    timeout: Duration,
    cwd: PathBuf,
}

impl Tool for ShellTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        short(input.get("command").and_then(Value::as_str).unwrap_or(""))
    }

    fn actions(&self, input: &Value, cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let p = self.parse(input, cx)?;
        // A configured check command passes by exact match, before the `exec` patterns; it is never a glob.
        let check = self.allow.as_ref().is_some_and(|allow| allow.iter().any(|c| c == p.command.trim()));
        if let Some(access) = &cx.access
            && !check
            && !access.allows_exec(p.command.trim())
        {
            return Err(ActionError::Refused {
                reason: format!(
                    "not an allowed command (exec): {}; next: run one of the allowed commands, or ask the lead to run it",
                    short(p.command)
                ),
            });
        }
        let r = if cx.harness().rtk {
            rtk::rewrite(&self.core.rtk, p.command)
        } else {
            rtk::Rewrite {
                command: p.command.to_string(),
                rewritten: false,
                problem: None,
            }
        };
        if let Some(why) = &r.problem {
            self.core.log_rtk_problem(cx, why);
        }
        self.core.stash_rewrite(cx, p.command, &r.command);
        // The question shows what the model wrote; the rewrite is what runs and is judged as well.
        let mut action = Action::new(ActionKind::Shell, format!("run {}", short(p.command)));
        action.command = Some(r.command);
        action.source_command = Some(p.command.to_string());
        action.paths.push(p.cwd);
        Ok(vec![action])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let p = match self.parse(&input, cx) {
                Ok(p) => p,
                Err(e) => return ToolOutput::failed(e),
            };
            let original = p.command;
            // The command that runs is the one the permission check saw.
            let command = self
                .core
                .take_rewrite(cx, original)
                .unwrap_or_else(|| original.to_string());
            if !p.cwd.is_dir() {
                return ToolOutput::failed(format!("cwd is not a folder: {}", p.cwd.display()));
            }
            let run = match run(&command, &p.cwd, p.timeout, cx).await {
                Ok(r) => r,
                Err(e) => return ToolOutput::failed(format!("cannot start the shell: {e}")),
            };
            finish(run, command != original, p.timeout, cx)
        })
    }
}

pub(crate) fn shell_command(command: &str) -> Command {
    #[cfg(windows)]
    {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", command]);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(command);
        c
    }
}

enum End {
    Done(ExitStatus),
    Timeout,
    Cancelled,
    /// Stopped from the jobs list.
    Killed,
}

struct Run {
    end: End,
    output: String,
}

async fn read_some<R: AsyncRead + Unpin>(pipe: &mut Option<R>, buf: &mut [u8]) -> std::io::Result<usize> {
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
}

impl Capture {
    fn push(&mut self, data: &[u8], job: Option<&JobHandle>) {
        if let Some(job) = job {
            job.push(data);
        }
        let room = MAX_CAPTURE.saturating_sub(self.bytes.len());
        if data.len() > room {
            self.dropped = true;
        }
        self.bytes.extend_from_slice(&data[..data.len().min(room)]);
    }
}

/// Runs the command, listed as a job where the session has a registry.
async fn run(command: &str, cwd: &std::path::Path, timeout: Duration, cx: &ToolCx) -> std::io::Result<Run> {
    let job = cx.jobs.as_ref().map(|jobs| {
        jobs.start(NewJob { origin: JobOrigin::Agent(cx.agent.clone()), command: command.to_string(), masked: false, background: false })
    });
    let result = capture(command, cwd, timeout, cx, job.as_ref()).await;
    if let Some(job) = &job {
        job.finish(match &result {
            Ok(Run { end: End::Done(status), .. }) => JobState::Done { exit: status.code().unwrap_or(-1) },
            Ok(Run { end: End::Timeout, .. }) => JobState::TimedOut,
            Ok(Run { end: End::Cancelled | End::Killed, .. }) => JobState::Killed,
            Err(e) => JobState::Failed { reason: e.to_string() },
        });
    }
    result
}

async fn capture(
    command: &str, cwd: &std::path::Path, timeout: Duration, cx: &ToolCx, job: Option<&JobHandle>,
) -> std::io::Result<Run> {
    let owner = owners().owner(&cx.session.0, cx.agent.as_ref().map(|a| a.0.as_str()))?;
    let mut cmd = shell_command(command);
    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = owner.spawn(cmd)?;
    let mut so = child.child_mut().stdout.take();
    let mut se = child.child_mut().stderr.take();
    let (mut a, mut b) = (vec![0u8; 8192], vec![0u8; 8192]);
    let mut cap = Capture {
        bytes: Vec::new(),
        dropped: false,
    };
    let mut exit: Option<ExitStatus> = None;
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut cancel = cx.cancel.clone();

    let end = loop {
        if let Some(status) = exit
            && so.is_none()
            && se.is_none()
        {
            break End::Done(status);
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
            st = child.wait(), if exit.is_none() => match st {
                Ok(s) => exit = Some(s),
                Err(e) => return Err(e),
            },
            () = tokio::time::sleep(DRAIN_IDLE), if exit.is_some() => {
                // A background process still holds a pipe; what the shell wrote is in.
                break End::Done(exit.expect("exit is set"));
            }
            () = &mut deadline => break End::Timeout,
            () = wait_cancel(&mut cancel) => break End::Cancelled,
            () = stopped(job) => break End::Killed,
        }
    };

    if !matches!(end, End::Done(_)) {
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
    let output = output.trim_end().to_string();
    Ok(Run { end, output })
}

fn finish(run: Run, rewritten: bool, timeout: Duration, cx: &ToolCx) -> ToolOutput {
    let Run { end, output } = run;
    let over_time = matches!(end, End::Timeout).then(|| u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX));
    let (header, status, exit_code, failure) = match &end {
        End::Done(s) => {
            let code = s.code().unwrap_or(-1);
            let status = if code == 0 { ToolStatus::Ok } else { ToolStatus::Failed };
            (format!("exit {code}"), status, Some(code), code != 0)
        }
        End::Timeout => {
            let secs = timeout.as_secs_f64();
            let secs = if secs.fract() == 0.0 { format!("{secs:.0}") } else { format!("{secs:.1}") };
            (format!("timed out after {secs} s"), ToolStatus::Failed, None, true)
        }
        End::Cancelled => ("cancelled".to_string(), ToolStatus::Cancelled, None, true),
        End::Killed => ("stopped by the user".to_string(), ToolStatus::Failed, None, true),
    };

    let whole = if output.is_empty() {
        header.clone()
    } else {
        format!("{header}\n{output}")
    };
    let max = cx.settings.config.context.shell_output_max as usize;
    let mut content = whole.clone();
    let mut compression = None;
    if cx.harness().cut
        && let Some(candidate) = cut(&output, max)
        && let Ok(sha) = cx.put_blob(output.as_bytes())
    {
        content = format!("{header}\n{candidate}\n[full output: blob {sha}]");
        compression = Some(Compression {
            method: Method::Truncated,
            bytes_before: whole.len() as u64,
            bytes_after: content.len() as u64,
            blob: Some(sha),
        });
    }
    if compression.is_none() && rewritten {
        // RTK compressed the command's own output; the original was never run, so there is
        // no saving to claim.
        compression = Some(Compression {
            method: Method::Rewritten,
            bytes_before: content.len() as u64,
            bytes_after: content.len() as u64,
            blob: None,
        });
    }

    let error = if !failure {
        None
    } else if matches!(end, End::Cancelled) {
        Some("cancelled by user".to_string())
    } else if matches!(end, End::Timeout | End::Killed) {
        Some(header.clone())
    } else {
        output
            .lines()
            .find(|l| is_error_line(l))
            .or_else(|| output.lines().rev().find(|l| !l.trim().is_empty()))
            .map(|l| l.chars().take(200).collect())
    };

    ToolOutput {
        status,
        content,
        summary: Some(header.chars().take(80).collect()),
        exit_code,
        error,
        touched: Vec::new(),
        diffs: Vec::new(),
        events: Vec::new(),
        compression,
        end_run: false,
        over_time,
    }
}
