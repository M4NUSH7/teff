//! GitLab CI through the pipelines API (docs.gitlab.com/ee/api/pipelines.html).

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use super::detect::Origin;
use super::{Auth, CiError, CiProvider, CiState, RunRef, Verb, call, enc, env_token, text_of};
use crate::config::CiCfg;

const HOST: &str = "GitLab";

pub struct GitlabCi {
    origin: Origin,
    /// API root (`.../api/v4`); derived from the origin host when `None`.
    base: Option<String>,
    token_env: String,
}

impl GitlabCi {
    pub fn new(cfg: &CiCfg, origin: Origin) -> Self {
        let token_env = if cfg.token_env.is_empty() { "GITLAB_TOKEN".to_string() } else { cfg.token_env.clone() };
        Self { origin, base: None, token_env }
    }

    pub fn with_base(mut self, base: &str) -> Self {
        self.base = Some(base.trim_end_matches('/').to_string());
        self
    }

    /// `(auth, <api>/projects/<encoded path>)`.
    async fn project(&self) -> Result<(Auth, String), CiError> {
        let (host, path) = self.origin.resolve().await?;
        let base = self.base.clone().unwrap_or_else(|| format!("https://{host}/api/v4"));
        Ok((Auth::Header("private-token", env_token(&self.token_env)?), format!("{base}/projects/{}", enc(&path))))
    }
}

fn run_of(v: &Value) -> Option<RunRef> {
    Some(RunRef { id: text_of(&v["id"])?, url: v["web_url"].as_str().unwrap_or_default().to_string() })
}

impl CiProvider for GitlabCi {
    fn provider(&self) -> &str {
        "gitlab-ci"
    }

    fn trigger<'a>(&'a self, git_ref: &'a str) -> BoxFuture<'a, Result<RunRef, CiError>> {
        Box::pin(async move {
            let (auth, project) = self.project().await?;
            // POST /projects/:id/pipeline creates a pipeline for `ref`.
            let reply = call(HOST, Verb::Post, &format!("{project}/pipeline"), &auth, Some(&json!({ "ref": git_ref }))).await?;
            run_of(&reply.body).ok_or_else(|| CiError::NotFound(format!("the pipeline created on {git_ref}")))
        })
    }

    fn find<'a>(&'a self, sha: &'a str) -> BoxFuture<'a, Result<Option<RunRef>, CiError>> {
        Box::pin(async move {
            let (auth, project) = self.project().await?;
            // GET /projects/:id/pipelines?sha= lists the pipelines of one commit, newest first.
            let reply = call(HOST, Verb::Get, &format!("{project}/pipelines?sha={}&per_page=1", enc(sha)), &auth, None).await?;
            Ok(reply.body.as_array().and_then(|list| list.first()).and_then(run_of))
        })
    }

    fn status<'a>(&'a self, run: &'a RunRef) -> BoxFuture<'a, Result<CiState, CiError>> {
        Box::pin(async move {
            let (auth, project) = self.project().await?;
            // GET /projects/:id/pipelines/:pipeline_id: `status` is created, pending, running, success, failed, canceled, skipped, manual.
            let body = call(HOST, Verb::Get, &format!("{project}/pipelines/{}", enc(&run.id)), &auth, None).await?.body;
            let status = body["status"].as_str().unwrap_or_default();
            match status {
                "success" | "skipped" => Ok(CiState::Passed),
                "failed" | "canceled" | "canceling" => {
                    let url = body["web_url"].as_str().filter(|u| !u.is_empty()).unwrap_or(&run.url).to_string();
                    // GET /projects/:id/pipelines/:pipeline_id/jobs?scope[]=failed: the failed jobs.
                    let jobs = call(HOST, Verb::Get, &format!("{project}/pipelines/{}/jobs?scope%5B%5D=failed", enc(&run.id)), &auth, None).await.map(|r| r.body).unwrap_or(Value::Null);
                    let summary = jobs.as_array().and_then(|l| l.first()).and_then(|j| j["name"].as_str()).map_or_else(|| format!("pipeline {status}"), str::to_string);
                    Ok(CiState::Failed { url, summary })
                }
                _ => Ok(CiState::Pending),
            }
        })
    }
}
