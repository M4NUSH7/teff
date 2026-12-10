//! The command provider: a user command whose exit code is the result.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use futures_util::future::BoxFuture;

use super::detect::git_out;
use super::{CiError, CiProvider, CiState, CiVars, RunRef};
use crate::config::CiCfg;
use crate::config::layers::Span;
use crate::config::vars::{Shell, Template};

/// `ci.command.run` runs once; `trigger` prints a run id and `status` is polled (0 passed, 1 failed, 2 pending).
pub struct CommandCi {
    run: String,
    trigger: String,
    status: String,
    root: PathBuf,
    timeout: Duration,
    /// Last output line of a `run`-mode command, for the failure summary.
    tail: Mutex<String>,
}

struct Output {
    code: i32,
    stdout: String,
    tail: String,
}

impl CommandCi {
    pub fn new(cfg: &CiCfg, root: &Path) -> Self {
        let c = &cfg.command;
        let timeout = crate::config::rules::duration_ms(&cfg.timeout).unwrap_or(3_600_000).clamp(60_000, 86_400_000);
        Self { run: c.run.clone(), trigger: c.trigger.clone(), status: c.status.clone(), root: root.to_path_buf(), timeout: Duration::from_millis(timeout), tail: Mutex::new(String::new()) }
    }

    /// A shorter command timeout than `ci.timeout` allows, for tests.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    async fn exec(&self, template: &str, vars: &CiVars) -> Result<Output, CiError> {
        let shell = if cfg!(windows) { Shell::PowerShell } else { Shell::Posix };
        let template = Template::parse(template, Span::default()).map_err(|e| CiError::Command(e.to_string()))?;
        let line = template.render(vars, shell).map_err(|e| CiError::Command(e.to_string()))?;
        let mut cmd = shell_command(&line);
        cmd.current_dir(&self.root).stdin(std::process::Stdio::null()).kill_on_drop(true);
        let child = cmd.output();
        let out = tokio::time::timeout(self.timeout, child)
            .await
            .map_err(|_| CiError::Command(format!("timed out after {}s", self.timeout.as_secs())))?
            .map_err(|e| CiError::Command(e.to_string()))?;
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail = stdout.lines().chain(stderr.lines()).map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default().chars().take(200).collect();
        Ok(Output { code: out.status.code().unwrap_or(-1), stdout, tail })
    }

    async fn vars(&self, git_ref: &str, run_id: &str) -> CiVars {
        let sha = git_out(&self.root, &["rev-parse", "HEAD"]).await.unwrap_or_default();
        CiVars { provider: "command".into(), run_id: run_id.into(), git_ref: git_ref.into(), sha, root: self.root.display().to_string() }
    }
}

fn shell_command(line: &str) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let mut cmd = tokio::process::Command::new("powershell.exe");
        cmd.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", line]);
        cmd
    }
    #[cfg(not(windows))]
    {
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.args(["-c", line]);
        cmd
    }
}

impl CiProvider for CommandCi {
    fn provider(&self) -> &str {
        "command"
    }

    fn trigger<'a>(&'a self, git_ref: &'a str) -> BoxFuture<'a, Result<RunRef, CiError>> {
        Box::pin(async move {
            let vars = self.vars(git_ref, "").await;
            if !self.trigger.is_empty() {
                let out = self.exec(&self.trigger, &vars).await?;
                if out.code != 0 {
                    return Err(CiError::Command(format!("ci.command.trigger exited {}: {}", out.code, out.tail)));
                }
                let id = out.stdout.lines().map(str::trim).find(|l| !l.is_empty()).ok_or_else(|| CiError::Command("ci.command.trigger printed no run id".into()))?;
                return Ok(RunRef { id: id.to_string(), url: String::new() });
            }
            if self.run.is_empty() {
                return Err(CiError::NoProvider("set ci.command.run, or ci.command.trigger with ci.command.status".into()));
            }
            let out = self.exec(&self.run, &vars).await?;
            *self.tail.lock().unwrap_or_else(|p| p.into_inner()) = out.tail;
            Ok(RunRef { id: format!("exit:{}", out.code), url: String::new() })
        })
    }

    fn find<'a>(&'a self, _sha: &'a str) -> BoxFuture<'a, Result<Option<RunRef>, CiError>> {
        Box::pin(async { Ok(None) })
    }

    fn status<'a>(&'a self, run: &'a RunRef) -> BoxFuture<'a, Result<CiState, CiError>> {
        Box::pin(async move {
            let failed = |code: i32, tail: String| {
                let summary = if tail.is_empty() { format!("command exited {code}") } else { format!("command exited {code}: {tail}") };
                Ok(CiState::Failed { url: String::new(), summary })
            };
            if let Some(code) = run.id.strip_prefix("exit:") {
                let code: i32 = code.parse().unwrap_or(-1);
                let tail = self.tail.lock().unwrap_or_else(|p| p.into_inner()).clone();
                return if code == 0 { Ok(CiState::Passed) } else { failed(code, tail) };
            }
            if self.status.is_empty() {
                return Err(CiError::NoProvider("ci.command.status is required with ci.command.trigger".into()));
            }
            let out = self.exec(&self.status, &self.vars("", &run.id).await).await?;
            match out.code {
                0 => Ok(CiState::Passed),
                1 => failed(1, out.tail),
                2 => Ok(CiState::Pending),
                other => Err(CiError::Command(format!("ci.command.status exited {other}: {}", out.tail))),
            }
        })
    }
}
