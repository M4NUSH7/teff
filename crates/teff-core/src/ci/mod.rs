//! CI provider: GitHub Actions, GitLab CI, Bitbucket Pipelines, Jenkins, or a command (22/05).

use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::config::CiCfg;
use crate::config::rules::duration_ms;
use crate::config::vars::{VarSource, VarValue};
use crate::tool::{Action, ActionKind};

pub mod actions;
pub mod bitbucket;
pub mod command;
pub mod detect;
pub mod gitlab;
pub mod jenkins;

/// One CI run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunRef {
    pub id: String,
    pub url: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CiState {
    Pending,
    Passed,
    /// The run URL and the first failing job name.
    Failed { url: String, summary: String },
}

#[derive(Debug, thiserror::Error)]
pub enum CiError {
    #[error("{0} is not set: the CI token is read from that environment variable")]
    MissingToken(String),
    #[error("{host} answered {status}: {message}")]
    Http { host: String, status: u16, message: String },
    #[error("CI command failed: {0}")]
    Command(String),
    #[error("no CI run found for {0}")]
    NotFound(String),
    #[error("no CI provider: {0}")]
    NoProvider(String),
}

// [SOT:ci:provider] S4: one CI system; `trigger` is a `ci(trigger)` permission action, `status` and `find` are `ci(status)`.
pub trait CiProvider: Send + Sync {
    fn provider(&self) -> &str;
    fn trigger<'a>(&'a self, git_ref: &'a str) -> BoxFuture<'a, Result<RunRef, CiError>>;
    fn find<'a>(&'a self, sha: &'a str) -> BoxFuture<'a, Result<Option<RunRef>, CiError>>;
    fn status<'a>(&'a self, run: &'a RunRef) -> BoxFuture<'a, Result<CiState, CiError>>;
}

/// The configured provider; `auto` looks at the CI files under `root`.
pub fn open(cfg: &CiCfg, root: &Path) -> Box<dyn CiProvider> {
    use detect::{Kind, Origin};
    let resolved = detect::resolve(cfg, root);
    match resolved.kind {
        Kind::GithubActions => Box::new(actions::GithubActions::new(cfg, Origin::new(root))),
        Kind::GitlabCi => Box::new(gitlab::GitlabCi::new(cfg, Origin::new(root))),
        Kind::BitbucketPipelines => Box::new(bitbucket::BitbucketPipelines::new(cfg, Origin::new(root))),
        Kind::Jenkins => Box::new(jenkins::Jenkins::new(cfg)),
        Kind::Command => Box::new(command::CommandCi::new(cfg, root)),
        Kind::None => Box::new(NoCi { reason: resolved.warning.unwrap_or_else(|| "ci.provider is none".into()) }),
    }
}

/// The provider when nothing is configured or detected.
struct NoCi {
    reason: String,
}

impl CiProvider for NoCi {
    fn provider(&self) -> &str {
        "none"
    }
    fn trigger<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<RunRef, CiError>> {
        Box::pin(async move { Err(CiError::NoProvider(self.reason.clone())) })
    }
    fn find<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<RunRef>, CiError>> {
        Box::pin(async move { Err(CiError::NoProvider(self.reason.clone())) })
    }
    fn status<'a>(&'a self, _: &'a RunRef) -> BoxFuture<'a, Result<CiState, CiError>> {
        Box::pin(async move { Err(CiError::NoProvider(self.reason.clone())) })
    }
}

/// Waits and limits of one CI run; `from_cfg` applies the documented bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pacing {
    pub poll: Duration,
    pub timeout: Duration,
    /// How long `find` may poll for a pushed commit's run.
    pub find_wait: Duration,
}

/// The shortest poll interval.
pub const MIN_POLL: Duration = Duration::from_secs(10);

impl Pacing {
    pub fn from_cfg(cfg: &CiCfg) -> Pacing {
        let poll = duration_ms(&cfg.poll).unwrap_or(30_000).max(10_000);
        let timeout = duration_ms(&cfg.timeout).unwrap_or(3_600_000).clamp(60_000, 86_400_000);
        Pacing { poll: Duration::from_millis(poll), timeout: Duration::from_millis(timeout), find_wait: Duration::from_secs(300) }
    }
}

/// What a finished CI step came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CiOutcome {
    /// No provider, or `when = off`: nothing ran.
    Skipped,
    Passed,
    Failed { url: String, summary: String },
    TimedOut,
    NotFound,
    /// A `ci(...)` permission was refused.
    Denied,
    Error(String),
}

/// The wave's reading of a report under `ci.enforce`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    /// Reported in the wave report; the plan continues.
    Warn(String),
    /// The wave is marked failed and later waves do not start.
    Block(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CiReport {
    pub provider: String,
    pub sha: String,
    pub run: Option<RunRef>,
    pub outcome: CiOutcome,
}

impl CiReport {
    pub fn message(&self) -> String {
        let p = &self.provider;
        match &self.outcome {
            CiOutcome::Skipped => format!("CI skipped ({p})"),
            CiOutcome::Passed => format!("CI passed ({p})"),
            CiOutcome::Failed { url, summary } => {
                let url = if url.is_empty() { String::new() } else { format!(" {url}") };
                format!("CI failed ({p}): {summary}{url}")
            }
            CiOutcome::TimedOut => format!("CI timed out ({p})"),
            CiOutcome::NotFound => format!("no CI run found for {}", self.sha),
            CiOutcome::Denied => format!("CI not run ({p}): permission refused"),
            CiOutcome::Error(e) => format!("CI error ({p}): {e}"),
        }
    }

    /// `enforce = block` blocks on anything but a pass; any other value only warns.
    pub fn verdict(&self, enforce: &str) -> Verdict {
        match self.outcome {
            CiOutcome::Skipped | CiOutcome::Passed => Verdict::Pass,
            _ if enforce == "block" => Verdict::Block(self.message()),
            _ => Verdict::Warn(self.message()),
        }
    }
}

/// The commit to check and where it sits.
#[derive(Clone, Copy, Debug)]
pub struct CiRequest<'a> {
    pub sha: &'a str,
    pub git_ref: &'a str,
    /// The wave label for the status note, such as `W2`.
    pub wave: &'a str,
}

/// The permission check: true when the action may run.
pub type Permit<'a> = &'a (dyn Fn(Action) -> BoxFuture<'static, bool> + Send + Sync);

/// Receives the status note text (key `ci`).
pub type Note<'a> = &'a (dyn Fn(String) + Send + Sync);

/// `ci(trigger)`: starts a run.
pub fn trigger_action(provider: &str) -> Action {
    op_action("trigger", provider)
}

/// `ci(status)`: reads runs.
pub fn status_action(provider: &str) -> Action {
    op_action("status", provider)
}

fn op_action(op: &str, provider: &str) -> Action {
    let mut action = Action::new(ActionKind::Ci, format!("ci({op}) on {provider}"));
    action.tool = Some(op.into());
    action
}

/// The status note text: `ci: <provider> W2 running`.
pub fn note_text(provider: &str, wave: &str, word: &str) -> String {
    format!("ci: {provider} {wave} {word}")
}

/// `${ci.provider}` and `${ci.run_id}` for phase 20's templates, plus what the command provider needs.
#[derive(Clone, Debug, Default)]
pub struct CiVars {
    pub provider: String,
    pub run_id: String,
    pub git_ref: String,
    pub sha: String,
    pub root: String,
}

impl VarSource for CiVars {
    fn get(&self, name: &str) -> Option<VarValue> {
        let text = match name {
            "ci.provider" => &self.provider,
            "ci.run_id" => &self.run_id,
            "git.branch" if !self.git_ref.is_empty() => &self.git_ref,
            "git.head_sha" if !self.sha.is_empty() => &self.sha,
            "project.root" if !self.root.is_empty() => &self.root,
            _ => return None,
        };
        Some(VarValue::Str(text.clone()))
    }
}

/// Consecutive transient failures a wait tolerates before it gives up.
const MAX_ERRORS: u32 = 3;

fn fatal(e: &CiError) -> bool {
    match e {
        CiError::Http { status, .. } => (400..500).contains(status) && *status != 408 && *status != 429,
        CiError::Command(_) | CiError::NotFound(_) => false,
        CiError::MissingToken(_) | CiError::NoProvider(_) => true,
    }
}

fn report(provider: &str, req: &CiRequest<'_>, run: Option<RunRef>, outcome: CiOutcome) -> CiReport {
    CiReport { provider: provider.into(), sha: req.sha.into(), run, outcome }
}

// [SOT:ci:run] The bounded CI step: trigger or find, then poll to a result; never retries a trigger.
pub async fn run_ci(
    provider: &dyn CiProvider,
    cfg: &CiCfg,
    pacing: &Pacing,
    req: &CiRequest<'_>,
    permit: Permit<'_>,
    note: Note<'_>,
) -> CiReport {
    let name = provider.provider().to_string();
    if name == "none" {
        return report(&name, req, None, CiOutcome::Skipped);
    }
    let say = |word: &str| note(note_text(&name, req.wave, word));
    let run = if name == "command" || cfg.trigger == "dispatch" {
        if !permit(trigger_action(&name)).await {
            return report(&name, req, None, CiOutcome::Denied);
        }
        say("starting");
        match provider.trigger(req.git_ref).await {
            Ok(run) => run,
            Err(e) => return report(&name, req, None, CiOutcome::Error(e.to_string())),
        }
    } else {
        say("waiting");
        match find_run(provider, &name, pacing, req, permit).await {
            Ok(run) => run,
            Err(outcome) => return report(&name, req, None, outcome),
        }
    };
    say("running");
    let outcome = poll_run(provider, &name, pacing, &run, permit).await;
    say(match &outcome {
        CiOutcome::Passed => "passed",
        CiOutcome::Failed { .. } => "failed",
        CiOutcome::TimedOut => "timed out",
        _ => "error",
    });
    report(&name, req, Some(run), outcome)
}

async fn find_run(
    provider: &dyn CiProvider,
    name: &str,
    pacing: &Pacing,
    req: &CiRequest<'_>,
    permit: Permit<'_>,
) -> Result<RunRef, CiOutcome> {
    let started = Instant::now();
    let mut errors = 0;
    loop {
        if !permit(status_action(name)).await {
            return Err(CiOutcome::Denied);
        }
        match provider.find(req.sha).await {
            Ok(Some(run)) => return Ok(run),
            Ok(None) => errors = 0,
            Err(e) if fatal(&e) => return Err(CiOutcome::Error(e.to_string())),
            Err(e) => {
                errors += 1;
                if errors >= MAX_ERRORS {
                    return Err(CiOutcome::Error(e.to_string()));
                }
            }
        }
        if started.elapsed() + pacing.poll > pacing.find_wait {
            return Err(CiOutcome::NotFound);
        }
        tokio::time::sleep(pacing.poll).await;
    }
}

async fn poll_run(provider: &dyn CiProvider, name: &str, pacing: &Pacing, run: &RunRef, permit: Permit<'_>) -> CiOutcome {
    let started = Instant::now();
    let mut errors = 0;
    loop {
        if !permit(status_action(name)).await {
            return CiOutcome::Denied;
        }
        match provider.status(run).await {
            Ok(CiState::Passed) => return CiOutcome::Passed,
            Ok(CiState::Failed { url, summary }) => return CiOutcome::Failed { url, summary },
            Ok(CiState::Pending) => errors = 0,
            Err(e) if fatal(&e) => return CiOutcome::Error(e.to_string()),
            Err(e) => {
                errors += 1;
                if errors >= MAX_ERRORS {
                    return CiOutcome::Error(e.to_string());
                }
            }
        }
        let left = pacing.timeout.saturating_sub(started.elapsed());
        if left.is_zero() {
            return CiOutcome::TimedOut;
        }
        tokio::time::sleep(pacing.poll.min(left)).await;
    }
}

// --- shared HTTP helpers for the four hosted providers ---

pub(crate) enum Verb {
    Get,
    Post,
}

pub(crate) enum Auth {
    Bearer(String),
    Header(&'static str, String),
    Basic(String, String),
}

impl Auth {
    fn secrets(&self) -> Vec<&str> {
        match self {
            Auth::Bearer(t) | Auth::Header(_, t) => vec![t.as_str()],
            Auth::Basic(u, t) => vec![u.as_str(), t.as_str()],
        }
    }
}

pub(crate) struct Reply {
    pub body: Value,
    pub location: Option<String>,
}

/// The token in the named environment variable; never stored.
pub(crate) fn env_token(name: &str) -> Result<String, CiError> {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
        _ => Err(CiError::MissingToken(name.to_string())),
    }
}

fn redact(text: &str, secrets: &[&str]) -> String {
    secrets.iter().filter(|s| s.len() >= 4).fold(text.to_string(), |t, s| t.replace(s, "***"))
}

/// One JSON request; a non-2xx answer is `CiError::Http` with the token redacted from the text.
pub(crate) async fn call(host: &str, verb: Verb, url: &str, auth: &Auth, body: Option<&Value>) -> Result<Reply, CiError> {
    let secrets = auth.secrets();
    let fail = |status: u16, message: &str| CiError::Http { host: host.to_string(), status, message: redact(message, &secrets) };
    let client = teff_provider::http::client().map_err(|e| fail(0, &e.to_string()))?;
    let mut request = match verb {
        Verb::Get => client.get(url),
        Verb::Post => client.post(url),
    };
    request = request.header("accept", "application/json").timeout(Duration::from_secs(30));
    request = match auth {
        Auth::Bearer(t) => request.bearer_auth(t),
        Auth::Header(name, t) => request.header(*name, t.as_str()),
        Auth::Basic(user, t) => request.basic_auth(user, Some(t)),
    };
    if let Some(body) = body {
        request = request.json(body);
    }
    let resp = request.send().await.map_err(|e| fail(0, &e.to_string()))?;
    let status = resp.status().as_u16();
    let location = resp.headers().get("location").and_then(|v| v.to_str().ok()).map(str::to_owned);
    let text = resp.text().await.unwrap_or_default();
    if !(200..300).contains(&status) {
        return Err(fail(status, &text.chars().take(200).collect::<String>()));
    }
    Ok(Reply { body: serde_json::from_str(&text).unwrap_or(Value::Null), location })
}

/// A JSON string or number as text.
pub(crate) fn text_of(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Percent-encodes everything but unreserved characters.
pub(crate) fn enc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
