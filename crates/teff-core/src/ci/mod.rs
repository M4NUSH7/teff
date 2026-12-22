//! CI provider: GitHub Actions, GitLab CI, Bitbucket Pipelines, Jenkins, or a command (22/05).

use std::path::Path;
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::Value;

use crate::config::CiCfg;
use crate::config::vars::{VarSource, VarValue};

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
