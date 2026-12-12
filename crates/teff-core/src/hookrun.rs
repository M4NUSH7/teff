//! External hook runner (plan 13). Hook processes are children of the session's `hooks`
//! owner (`exec::owners()`), so a timeout kills the whole tree and ending the session sweeps
//! what is left.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use teff_store::{Db, new_id, now_ms, rows};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;

use crate::config;
use crate::exec::owners;
use crate::hooks::{Hook, HookDecision, HookEvent, HookKind, HookReply};
use crate::policy::split_hook_args;
use crate::session::Prepared;

/// How much of a hook's stderr is kept as the detail of a failure.
const STDERR_TAIL: usize = 2048;
/// How long to wait for a pipe to close after the hook has exited or been killed.
const DRAIN: Duration = Duration::from_millis(500);
const DEFAULT_TIMEOUT_MS: u64 = 5000;
/// How many characters of stderr become the reason of an exit-2 denial.
const REASON_CHARS: usize = 500;

#[derive(Clone, Debug)]
pub struct HookStatus {
    pub name: String,
    pub event: HookKind,
    pub at: i64,
    pub ms: u64,
    pub ok: bool,
    pub detail: Option<String>,
}

struct Entry {
    cfg: config::Hook,
    status: HookStatus,
    /// False for a hook dropped at load: it stays a status row and never runs.
    live: bool,
}

pub struct HookRunner {
    entries: Mutex<Vec<Entry>>,
    root: PathBuf,
    db: Option<Arc<Db>>,
    warned: Mutex<HashSet<String>>,
}

impl HookRunner {
    pub fn from_prepared(p: &Prepared, db: Option<Arc<Db>>) -> Self {
        Self::new(p.settings.config.hooks.clone(), p.project.root.clone(), db)
    }

    pub fn new(hooks: Vec<config::Hook>, root: PathBuf, db: Option<Arc<Db>>) -> Self {
        let mut dropped = Vec::new();
        let entries = hooks
            .into_iter()
            .map(|cfg| {
                let problem = cfg.problem();
                let name = match &cfg.agent {
                    Some(agent) => format!("agent:{agent}"),
                    None => cfg.run.clone(),
                };
                let status = HookStatus {
                    name,
                    event: kind_of(cfg.event),
                    at: 0,
                    ms: 0,
                    ok: problem.is_none(),
                    detail: problem.clone(),
                };
                if let Some(why) = problem {
                    dropped.push((format!("invalid:{}:{}", status.name, cfg.event.as_str()), format!("hook `{}` on {} is dropped: {why}", status.name, cfg.event.as_str())));
                }
                let live = status.ok;
                Entry { cfg, status, live }
            })
            .collect();
        let runner = HookRunner {
            entries: Mutex::new(entries),
            root,
            db,
            warned: Mutex::default(),
        };
        for (key, message) in dropped {
            runner.warn_once(key, message);
        }
        runner
    }

    pub fn last(&self) -> Vec<HookStatus> {
        self.entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|e| e.status.clone())
            .collect()
    }

    /// Sets the status row of an agent hook after a run; a failed run also logs an error row.
    pub fn record_agent(&self, agent: &str, kind: HookKind, ms: u64, ok: bool, detail: Option<String>) {
        let name = format!("agent:{agent}");
        {
            let mut entries = self.entries.lock().unwrap_or_else(|p| p.into_inner());
            for e in entries.iter_mut().filter(|e| e.status.name == name && e.status.event == kind) {
                e.status.at = now_ms();
                e.status.ms = ms;
                e.status.ok = ok;
                e.status.detail = detail.clone();
            }
        }
        if !ok {
            self.log(None, format!("agent hook `{agent}` failed on {}", kind.as_str()), detail);
        }
    }

    /// Logs a warning the first time `key` is seen.
    fn warn_once(&self, key: String, message: String) {
        let fresh = self.warned.lock().unwrap_or_else(|p| p.into_inner()).insert(key);
        if fresh {
            self.log(None, message, None);
        }
    }

    fn log(&self, session: Option<String>, message: String, detail: Option<String>) {
        let Some(db) = &self.db else { return };
        let row = rows::ErrorRow {
            id: new_id(),
            session_id: session,
            kind: "hook".into(),
            code: Some("hook".into()),
            message,
            context: detail,
            created_at: now_ms(),
        };
        db.submit(move |tx| rows::insert_error(tx, &row));
    }
}

impl Hook for HookRunner {
    fn name(&self) -> &str {
        "hooks"
    }

    fn wants(&self, kind: HookKind, tool: Option<&str>) -> bool {
        self.entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|e| e.live && entry_wants(&e.cfg, kind, tool))
    }

    fn run<'a>(&'a self, ev: &'a HookEvent) -> BoxFuture<'a, HookReply> {
        Box::pin(async move { self.run_all(ev).await })
    }
}

impl HookRunner {
    async fn run_all(&self, ev: &HookEvent) -> HookReply {
        let kind = ev.kind();
        // What `match` compares: the tool of a tool event, the action of a git event.
        let tool = match ev {
            HookEvent::PreGit { action, .. } => Some(action.as_str()),
            _ => ev.tool(),
        };
        let idxs: Vec<usize> = self
            .entries
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .enumerate()
            .filter(|(_, e)| e.live && e.cfg.agent.is_none() && entry_wants(&e.cfg, kind, tool))
            .map(|(i, _)| i)
            .collect();
        let mut out = HookReply::default();
        for i in idxs {
            let (cfg, timeout_ms) = {
                let g = self.entries.lock().unwrap_or_else(|p| p.into_inner());
                (g[i].cfg.clone(), g[i].cfg.timeout_ms)
            };
            let started = std::time::Instant::now();
            let reply = self.run_one(&cfg, ev, timeout_ms).await;
            let ms = started.elapsed().as_millis() as u64;
            let ok = reply.1;
            {
                let mut g = self.entries.lock().unwrap_or_else(|p| p.into_inner());
                g[i].status.at = now_ms();
                g[i].status.ms = ms;
                g[i].status.ok = ok;
                g[i].status.event = kind;
                g[i].status.detail = reply.2.clone();
            }
            merge_reply(&mut out, reply.0);
        }
        out
    }

    async fn run_one(
        &self,
        cfg: &config::Hook,
        ev: &HookEvent,
        timeout_ms: u64,
    ) -> (HookReply, bool, Option<String>) {
        let kind = ev.kind();
        if cfg.fail_closed && !closes(cfg, kind) {
            let msg = format!("hook `{}` sets fail_closed, which has no effect on {}", cfg.run, kind.as_str());
            self.warn_once(format!("fail_closed:{}:{}", cfg.run, kind.as_str()), msg);
        }
        let payload = match serde_json::to_vec(ev) {
            Ok(mut v) => {
                v.push(b'\n');
                v
            }
            Err(e) => {
                let msg = format!("hook event could not be serialised: {e}");
                self.log(None, msg.clone(), None);
                return (failed(cfg, kind, &msg), false, Some(msg));
            }
        };
        let run = expand_tilde(&cfg.run);
        let mut cmd = match command_for(&run) {
            Ok(c) => c,
            Err(why) => {
                let msg = format!("hook `{}` cannot run: {why}", cfg.run);
                self.log(None, msg.clone(), None);
                return (failed(cfg, kind, &msg), false, Some(msg));
            }
        };
        cmd.current_dir(&self.root);
        cmd.env("TEFF_EVENT", ev.kind().as_str());
        cmd.env("TEFF_SESSION", &ev.session().0);
        cmd.env("TEFF_PROJECT_ROOT", &self.root);
        cmd.stdin(std::process::Stdio::piped());
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());
        let spawned = owners()
            .owner(&ev.session().0, Some("hooks"))
            .and_then(|owner| owner.spawn(cmd));
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                let msg = format!("hook `{}` failed to start: {e}", cfg.run);
                self.log(None, msg.clone(), None);
                return (failed(cfg, kind, &msg), false, Some(msg));
            }
        };

        // All three pipes are served at once: a hook that fills stderr, or never reads
        // stdin, must not stop the others.
        let stdin = child.child_mut().stdin.take();
        let write = tokio::spawn(async move {
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(&payload).await;
            }
        });
        let out = Capture::new(0);
        let out_task = tokio::spawn(out.clone().read(child.child_mut().stdout.take()));
        let err = Capture::new(STDERR_TAIL);
        let err_task = tokio::spawn(err.clone().read(child.child_mut().stderr.take()));

        let timeout_ms = if timeout_ms == 0 { DEFAULT_TIMEOUT_MS } else { timeout_ms };
        let waited = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()).await;
        if waited.is_err() || matches!(waited, Ok(Err(_))) {
            child.kill_tree().await;
        }
        write.abort();
        // A background process may still hold a pipe; what the hook wrote is in by now.
        settle(out_task).await;
        settle(err_task).await;
        let bytes = out.take();
        let tail = String::from_utf8_lossy(&err.take()).trim().to_string();

        match waited {
            Ok(Ok(status)) => {
                let mut detail = None;
                if !status.success() {
                    let msg = with_tail(format!("hook `{}` exited {status}", cfg.run), &tail);
                    self.log(None, msg.clone(), (!tail.is_empty()).then(|| tail.clone()));
                    detail = Some(msg);
                }
                // [SOT:hooks:exit] exit 2 denies on user_prompt, pre_tool, pre_git; fail_closed denies other failures
                let code = status.code();
                if code == Some(2) {
                    if matches!(kind, HookKind::UserPrompt | HookKind::PreTool | HookKind::PreGit) {
                        let reason = if tail.is_empty() {
                            format!("hook {} denied (exit 2)", cfg.run)
                        } else {
                            tail.chars().skip(tail.chars().count().saturating_sub(REASON_CHARS)).collect()
                        };
                        return (deny(reason), false, detail);
                    }
                    let msg = format!("hook `{}` exited 2 on {}, which cannot block; its JSON still applies", cfg.run, kind.as_str());
                    self.warn_once(format!("exit2:{}:{}", cfg.run, kind.as_str()), msg);
                } else if !status.success()
                    && let Some(msg) = detail.as_deref().filter(|_| closes(cfg, kind))
                {
                    return (deny(msg.to_string()), false, detail);
                }
                let stdout = String::from_utf8_lossy(&bytes);
                let trimmed = stdout.trim();
                if trimmed.is_empty() {
                    return (HookReply::default(), status.success(), detail);
                }
                match serde_json::from_str::<HookReply>(trimmed) {
                    Ok(reply) => (reply, status.success(), detail),
                    Err(e) => {
                        let msg = with_tail(format!("hook `{}` returned invalid JSON: {e}", cfg.run), &tail);
                        self.log(None, msg.clone(), Some(trimmed.into()));
                        (failed(cfg, kind, &msg), false, Some(msg))
                    }
                }
            }
            Ok(Err(e)) => {
                let msg = with_tail(format!("hook `{}` wait failed: {e}", cfg.run), &tail);
                self.log(None, msg.clone(), None);
                (failed(cfg, kind, &msg), false, Some(msg))
            }
            Err(_) => {
                let msg = with_tail(format!("hook `{}` timed out after {timeout_ms} ms", cfg.run), &tail);
                self.log(None, msg.clone(), (!tail.is_empty()).then(|| tail.clone()));
                (failed(cfg, kind, &msg), false, Some(msg))
            }
        }
    }
}

/// Whether `fail_closed` applies to this hook on this event.
fn closes(cfg: &config::Hook, kind: HookKind) -> bool {
    cfg.fail_closed && matches!(kind, HookKind::PreTool | HookKind::PreGit)
}

fn deny(reason: String) -> HookReply {
    HookReply {
        decision: Some(HookDecision::Deny),
        reason: Some(reason),
        ..HookReply::default()
    }
}

/// The reply for a hook that failed: Deny when it is fail-closed here, else empty.
fn failed(cfg: &config::Hook, kind: HookKind, why: &str) -> HookReply {
    if closes(cfg, kind) { deny(why.to_string()) } else { HookReply::default() }
}

/// What a pipe reader has collected so far, shared with the task that fills it. `keep` bounds
/// it to the last `keep` bytes (0: unbounded).
#[derive(Clone)]
struct Capture {
    bytes: Arc<Mutex<Vec<u8>>>,
    keep: usize,
}

impl Capture {
    fn new(keep: usize) -> Self {
        Capture {
            bytes: Arc::default(),
            keep,
        }
    }

    async fn read<R: tokio::io::AsyncRead + Unpin>(self, pipe: Option<R>) {
        let Some(mut pipe) = pipe else { return };
        let mut buf = [0u8; 4096];
        while let Ok(n) = pipe.read(&mut buf).await {
            if n == 0 {
                return;
            }
            let mut bytes = self.bytes.lock().unwrap_or_else(|p| p.into_inner());
            bytes.extend_from_slice(&buf[..n]);
            if self.keep > 0 && bytes.len() > self.keep {
                let extra = bytes.len() - self.keep;
                bytes.drain(..extra);
            }
        }
    }

    fn take(&self) -> Vec<u8> {
        std::mem::take(&mut *self.bytes.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

/// Waits briefly for a reader to reach the end of its pipe, then stops it.
async fn settle(mut task: tokio::task::JoinHandle<()>) {
    if tokio::time::timeout(DRAIN, &mut task).await.is_err() {
        task.abort();
    }
}

fn with_tail(msg: String, tail: &str) -> String {
    if tail.is_empty() { msg } else { format!("{msg}: {tail}") }
}

fn merge_reply(out: &mut HookReply, reply: HookReply) {
    if let Some(ctx) = reply.context.filter(|c| !c.is_empty()) {
        match &mut out.context {
            Some(have) => {
                have.push('\n');
                have.push_str(&ctx);
            }
            None => out.context = Some(ctx),
        }
    }
    if let Some(d) = reply.decision {
        let stronger = match (out.decision, d) {
            (None, _) => true,
            (Some(have), new) => strength(new) > strength(have),
        };
        if stronger {
            out.decision = Some(d);
            out.reason = reply.reason;
        }
    }
    if let Some(input) = reply.input {
        out.input = Some(input);
    }
}

fn strength(d: crate::hooks::HookDecision) -> u8 {
    match d {
        crate::hooks::HookDecision::Allow => 0,
        crate::hooks::HookDecision::Ask => 1,
        crate::hooks::HookDecision::Deny => 2,
    }
}

/// `tool` is the tool name or, for a git event, the git action; `None` (the bus pre-filter,
/// which has no git action) keeps a matching `pre_git` entry a candidate.
fn entry_wants(cfg: &config::Hook, kind: HookKind, tool: Option<&str>) -> bool {
    if kind_of(cfg.event) != kind {
        return false;
    }
    if cfg.agent.is_some() && !kind.is_boundary() {
        return false;
    }
    if let Some(pat) = &cfg.matcher {
        match kind {
            HookKind::PreTool | HookKind::PostTool => return glob(pat, tool.unwrap_or("")),
            HookKind::PreGit => return tool.is_none_or(|action| glob(pat, action)),
            _ => {}
        }
    }
    true
}

fn glob(pat: &str, text: &str) -> bool {
    crate::policy::rules_glob(pat, text)
}

fn kind_of(e: config::HookEvent) -> HookKind {
    match e {
        config::HookEvent::SessionStart => HookKind::SessionStart,
        config::HookEvent::UserPrompt => HookKind::UserPrompt,
        config::HookEvent::PreTool => HookKind::PreTool,
        config::HookEvent::PostTool => HookKind::PostTool,
        config::HookEvent::GateResult => HookKind::GateResult,
        config::HookEvent::SubagentStart => HookKind::SubagentStart,
        config::HookEvent::SubagentStop => HookKind::SubagentStop,
        config::HookEvent::PreGit => HookKind::PreGit,
        config::HookEvent::PreCompact => HookKind::PreCompact,
        config::HookEvent::TurnEnd => HookKind::TurnEnd,
        config::HookEvent::SessionEnd => HookKind::SessionEnd,
        config::HookEvent::Checkpoint => HookKind::Checkpoint,
        config::HookEvent::MemoryWrite => HookKind::MemoryWrite,
    }
}

fn expand_tilde(s: &str) -> PathBuf {
    if s == "~" {
        return std::env::home_dir().unwrap_or_else(|| PathBuf::from(s));
    }
    if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        let mut p = std::env::home_dir().unwrap_or_else(|| PathBuf::from("~"));
        p.push(rest);
        return p;
    }
    PathBuf::from(s)
}

/// The PowerShell that runs `.ps1` hooks: `pwsh` when on PATH, else Windows' own `powershell`.
fn powershell() -> Option<&'static str> {
    static FOUND: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| powershell_in(std::env::var_os("PATH").as_deref()))
}

fn powershell_in(path: Option<&std::ffi::OsStr>) -> Option<&'static str> {
    let on_path = |name: &str| {
        let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
        path.is_some_and(|p| std::env::split_paths(p).any(|dir| dir.join(&file).is_file()))
    };
    if on_path("pwsh") {
        Some("pwsh")
    } else if cfg!(windows) && on_path("powershell") {
        Some("powershell")
    } else {
        None
    }
}

fn command_for(run: &Path) -> Result<Command, &'static str> {
    let s = run.to_string_lossy();
    let lower = s.to_ascii_lowercase();
    Ok(if lower.ends_with(".ps1") {
        let shell = powershell().ok_or("a .ps1 hook needs PowerShell (pwsh, or powershell on Windows) on PATH")?;
        let mut c = Command::new(shell);
        c.arg("-NoProfile").arg("-File").arg(run);
        c
    } else if lower.ends_with(".sh") {
        let mut c = Command::new("sh");
        c.arg(run);
        c
    } else if lower.ends_with(".py") {
        let mut c = Command::new("python");
        c.arg(run);
        c
    } else {
        let words = split_hook_args(&s);
        let mut c = Command::new(words.first().map(String::as_str).unwrap_or("true"));
        if words.len() > 1 {
            c.args(&words[1..]);
        }
        c
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ps1_hook_without_any_powershell_is_a_clear_error() {
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(powershell_in(Some(empty.path().as_os_str())), None);
        assert_eq!(powershell_in(None), None);
    }

    #[test]
    fn pwsh_is_preferred_and_windows_falls_back_to_powershell() {
        let dir = tempfile::tempdir().unwrap();
        let exe = |name: &str| dir.path().join(if cfg!(windows) { format!("{name}.exe") } else { name.into() });
        std::fs::write(exe("powershell"), "").unwrap();
        let found = powershell_in(Some(dir.path().as_os_str()));
        assert_eq!(found, cfg!(windows).then_some("powershell"));
        std::fs::write(exe("pwsh"), "").unwrap();
        assert_eq!(powershell_in(Some(dir.path().as_os_str())), Some("pwsh"));
    }
}
