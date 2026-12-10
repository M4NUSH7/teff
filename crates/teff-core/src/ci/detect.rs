//! `auto` detection from CI files, and the host and path of `origin`.

use std::path::{Path, PathBuf};

use crate::config::CiCfg;

use super::CiError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    GithubActions,
    GitlabCi,
    BitbucketPipelines,
    Jenkins,
    Command,
    None,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::GithubActions => "github-actions",
            Kind::GitlabCi => "gitlab-ci",
            Kind::BitbucketPipelines => "bitbucket-pipelines",
            Kind::Jenkins => "jenkins",
            Kind::Command => "command",
            Kind::None => "none",
        }
    }
}

/// The provider `ci.provider` resolves to, with the one warning when it fell back to `none`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    pub kind: Kind,
    pub warning: Option<String>,
}

/// The first CI system whose file is under `root`, in the order of the plan.
pub fn detect(root: &Path) -> Option<Kind> {
    let has_workflow = std::fs::read_dir(root.join(".github").join("workflows")).is_ok_and(|dir| {
        dir.flatten().any(|e| e.path().extension().is_some_and(|x| x == "yml" || x == "yaml"))
    });
    if has_workflow {
        Some(Kind::GithubActions)
    } else if root.join(".gitlab-ci.yml").is_file() {
        Some(Kind::GitlabCi)
    } else if root.join("bitbucket-pipelines.yml").is_file() {
        Some(Kind::BitbucketPipelines)
    } else if root.join("Jenkinsfile").is_file() {
        Some(Kind::Jenkins)
    } else {
        None
    }
}

pub fn resolve(cfg: &CiCfg, root: &Path) -> Resolved {
    let kind = match cfg.provider.as_str() {
        "auto" => detect(root).unwrap_or(Kind::None),
        "github-actions" => Kind::GithubActions,
        "gitlab-ci" => Kind::GitlabCi,
        "bitbucket-pipelines" => Kind::BitbucketPipelines,
        "jenkins" => Kind::Jenkins,
        "command" => Kind::Command,
        "none" => Kind::None,
        other => {
            return Resolved { kind: Kind::None, warning: Some(format!("ci.provider `{other}` is not a known provider; CI is off")) };
        }
    };
    if kind == Kind::Jenkins && cfg.jenkins.url.trim().is_empty() {
        return Resolved { kind: Kind::None, warning: Some("a Jenkinsfile needs ci.jenkins.url; CI is off".into()) };
    }
    Resolved { kind, warning: None }
}

/// `(host, path)` of a remote URL: `https://host/owner/repo.git`, `git@host:owner/repo`, `ssh://git@host/owner/repo`.
pub fn parse_origin(url: &str) -> Option<(String, String)> {
    let url = url.trim();
    let (host, path) = if let Some((_, rest)) = url.split_once("://") {
        let rest = rest.rsplit_once('@').map_or(rest, |(_, h)| h);
        rest.split_once('/')?
    } else {
        let rest = url.rsplit_once('@').map_or(url, |(_, h)| h);
        rest.split_once(':')?
    };
    let host = host.split(':').next().unwrap_or(host);
    let path = path.trim_matches('/').trim_end_matches(".git");
    (!host.is_empty() && path.contains('/')).then(|| (host.to_string(), path.to_string()))
}

/// Where the repository lives: given, or read from `origin` of the checkout at call time.
#[derive(Clone, Debug)]
pub struct Origin {
    root: PathBuf,
    fixed: Option<(String, String)>,
}

impl Origin {
    pub fn new(root: &Path) -> Origin {
        Origin { root: root.to_path_buf(), fixed: None }
    }

    pub fn fixed(host: &str, path: &str) -> Origin {
        Origin { root: PathBuf::new(), fixed: Some((host.into(), path.into())) }
    }

    pub async fn resolve(&self) -> Result<(String, String), CiError> {
        if let Some(fixed) = &self.fixed {
            return Ok(fixed.clone());
        }
        let url = git_out(&self.root, &["remote", "get-url", "origin"]).await.ok_or_else(|| CiError::NoProvider("no origin remote".into()))?;
        parse_origin(&url).ok_or_else(|| CiError::NoProvider(format!("cannot read a host and path from the origin URL `{url}`")))
    }
}

/// The trimmed stdout of `git -C root <args>`, or `None` when it fails.
pub(crate) async fn git_out(root: &Path, args: &[&str]) -> Option<String> {
    let out = tokio::process::Command::new("git").arg("-C").arg(root).args(args).stdin(std::process::Stdio::null()).kill_on_drop(true).output().await.ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}
