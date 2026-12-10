//! Repo client: pull and merge requests on GitHub, GitLab, Bitbucket, or through user commands (22/04).

use futures_util::future::BoxFuture;
use serde_json::Value;
use std::time::Duration;
use teff_provider::{ProviderEntry, Secret, WireFormat, http};

use crate::config::RepoCfg;
use crate::config::vars::{VarSource, VarValue};

mod bitbucket;
mod command;
pub mod detect;
mod github;
mod gitlab;

/// A pull or merge request.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrRef {
    pub number: u64,
    pub url: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrState {
    Open,
    Merged,
    Closed,
}

/// What `open_pr` sends.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrRequest {
    pub head: String,
    pub base: String,
    pub title: String,
    pub body: String,
    pub draft: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum RepoError {
    #[error("{0} is not set: the repo token is read from that environment variable")]
    MissingToken(String),
    #[error("{host} answered {status}: {message}")]
    Http {
        host: String,
        status: u16,
        message: String,
    },
    #[error("repo command failed: {0}")]
    Command(String),
    #[error("no repo provider: {0}")]
    NoProvider(String),
    #[error("{0}")]
    Invalid(String),
}

// [SOT:repo:client] S3: one provider; every write is a `repo(<op>)` permission action.
pub trait RepoClient: Send + Sync {
    fn provider(&self) -> &str;
    fn open_pr<'a>(&'a self, req: &'a PrRequest) -> BoxFuture<'a, Result<PrRef, RepoError>>;
    fn pr_status<'a>(&'a self, pr: &'a PrRef) -> BoxFuture<'a, Result<PrState, RepoError>>;
}

/// The configured provider; `auto` reads the host from `origin_url`.
pub fn open(cfg: &RepoCfg, origin_url: Option<&str>) -> Box<dyn RepoClient> {
    let vars = RepoVars::new(cfg, origin_url, None);
    match vars.provider.as_str() {
        "github" => Box::new(github::Github(HttpRepo::new(
            cfg,
            vars.slug,
            "github",
            "https://api.github.com",
            "GITHUB_TOKEN",
        ))),
        "gitlab" => Box::new(gitlab::Gitlab(HttpRepo::new(
            cfg,
            vars.slug,
            "gitlab",
            "https://gitlab.com/api/v4",
            "GITLAB_TOKEN",
        ))),
        "bitbucket" => Box::new(bitbucket::Bitbucket(HttpRepo::new(
            cfg,
            vars.slug,
            "bitbucket",
            "https://api.bitbucket.org/2.0",
            "BITBUCKET_TOKEN",
        ))),
        "command" => Box::new(command::CommandRepo::new(cfg, vars)),
        _ => Box::new(NoneRepo(vars.provider)),
    }
}

/// The repo values supplied to workflow template rendering; tokens are never included.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoVars {
    pub provider: String,
    pub slug: String,
    pub url: String,
    pub pr_number: Option<u64>,
}

impl RepoVars {
    pub fn new(cfg: &RepoCfg, origin: Option<&str>, pr: Option<&PrRef>) -> Self {
        let provider = if cfg.provider == "auto" {
            origin.map(detect::provider).unwrap_or("none").to_string()
        } else {
            cfg.provider.clone()
        };
        let slug = if cfg.slug.is_empty() {
            origin.and_then(detect::slug).unwrap_or_default()
        } else {
            cfg.slug.clone()
        };
        let host = match provider.as_str() {
            "github" => "github.com",
            "gitlab" => "gitlab.com",
            "bitbucket" => "bitbucket.org",
            _ => "",
        };
        let url = origin.and_then(detect::url).unwrap_or_else(|| {
            if host.is_empty() || slug.is_empty() {
                String::new()
            } else {
                format!("https://{host}/{slug}")
            }
        });
        Self {
            provider,
            slug,
            url,
            pr_number: pr.map(|p| p.number),
        }
    }
}

impl VarSource for RepoVars {
    fn get(&self, name: &str) -> Option<VarValue> {
        let value = match name {
            "repo.provider" => self.provider.clone(),
            "repo.slug" => self.slug.clone(),
            "repo.url" => self.url.clone(),
            "pr.number" => self.pr_number?.to_string(),
            _ => return None,
        };
        Some(VarValue::Str(value))
    }
}

struct NoneRepo(String);

impl RepoClient for NoneRepo {
    fn provider(&self) -> &str {
        "none"
    }

    fn open_pr<'a>(&'a self, _req: &'a PrRequest) -> BoxFuture<'a, Result<PrRef, RepoError>> {
        Box::pin(async { Err(RepoError::NoProvider(self.0.clone())) })
    }

    fn pr_status<'a>(&'a self, _pr: &'a PrRef) -> BoxFuture<'a, Result<PrState, RepoError>> {
        Box::pin(async { Err(RepoError::NoProvider(self.0.clone())) })
    }
}

struct HttpRepo {
    provider: &'static str,
    slug: String,
    api_url: String,
    token_env: String,
    draft: bool,
}

impl HttpRepo {
    fn new(cfg: &RepoCfg, slug: String, provider: &'static str, api: &str, token: &str) -> Self {
        Self {
            provider,
            slug,
            api_url: if cfg.api_url.is_empty() {
                api.into()
            } else {
                cfg.api_url.trim_end_matches('/').into()
            },
            token_env: if cfg.token_env.is_empty() {
                token.into()
            } else {
                cfg.token_env.clone()
            },
            draft: cfg.pr_draft,
        }
    }

    fn path_slug(&self, whole: bool) -> Result<String, RepoError> {
        if self.slug.is_empty()
            || self
                .slug
                .split('/')
                .any(|s| s.is_empty() || s == "." || s == "..")
        {
            return Err(RepoError::Invalid(
                "repo.slug must name a repository".into(),
            ));
        }
        Ok(if whole {
            encode(&self.slug)
        } else {
            self.slug
                .split('/')
                .map(encode)
                .collect::<Vec<_>>()
                .join("/")
        })
    }

    fn malformed(&self, message: &str) -> RepoError {
        RepoError::Invalid(format!("{}: {message}", self.provider))
    }

    async fn json(&self, path: &str, body: Option<Value>) -> Result<Value, RepoError> {
        let token = std::env::var(&self.token_env)
            .ok()
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| RepoError::MissingToken(self.token_env.clone()))?;
        let secret = Secret::new(token);
        let result = tokio::time::timeout(Duration::from_secs(30), async {
            let entry = ProviderEntry {
                id: self.provider.into(),
                name: self.provider.into(),
                base_url: self.api_url.clone(),
                key_env: Vec::new(),
                format: WireFormat::ChatCompletions,
                local: false,
                headers: Default::default(),
                models: Vec::new(),
            };
            let header = if self.provider == "gitlab" {
                http::KeyHeader::Named("private-token")
            } else {
                http::KeyHeader::Bearer
            };
            let url = format!("{}{path}", self.api_url);
            let request = if let Some(body) = body {
                http::post_json(
                    &entry,
                    Some(&secret),
                    header,
                    &url,
                    &body.to_string(),
                    None,
                    "",
                    &[],
                )
            } else {
                http::request(
                    &entry,
                    Some(&secret),
                    header,
                    "GET".parse().expect("GET is a method"),
                    &url,
                )
            }
            .map_err(|e| self.malformed(&secret.redact(&e.to_string())))?;
            let client =
                http::client().map_err(|_| self.malformed("could not create HTTP client"))?;
            let response = client
                .execute(request)
                .await
                .map_err(|e| self.malformed(&secret.redact(&e.without_url().to_string())))?;
            let status = response.status();
            let text = response
                .text()
                .await
                .map_err(|_| self.malformed("could not read response"))?;
            let text = secret.redact(&text);
            let mut value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            redact_json(&mut value, &secret);
            if !status.is_success() {
                let message = value
                    .pointer("/error/message")
                    .or_else(|| value.get("message"))
                    .map(|v| {
                        v.as_str()
                            .map(str::to_string)
                            .unwrap_or_else(|| v.to_string())
                    })
                    .unwrap_or(text);
                return Err(RepoError::Http {
                    host: self.provider.into(),
                    status: status.as_u16(),
                    message,
                });
            }
            if !value.is_object() {
                return Err(self.malformed("expected a JSON object"));
            }
            Ok(value)
        })
        .await;
        result.unwrap_or_else(|_| Err(self.malformed("HTTP request timed out after 30 seconds")))
    }

    fn reference(&self, value: &Value, number: &str, url: &str) -> Result<PrRef, RepoError> {
        let number = value
            .get(number)
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .ok_or_else(|| self.malformed("response has no positive request number"))?;
        let url = value
            .pointer(url)
            .and_then(Value::as_str)
            .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
            .ok_or_else(|| self.malformed("response has no request URL"))?;
        Ok(PrRef {
            number,
            url: url.into(),
        })
    }
}

fn redact_json(value: &mut Value, secret: &Secret) {
    match value {
        Value::String(text) => *text = secret.redact(text),
        Value::Array(items) => items.iter_mut().for_each(|item| redact_json(item, secret)),
        Value::Object(items) => items
            .values_mut()
            .for_each(|item| redact_json(item, secret)),
        _ => {}
    }
}

fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
