//! GitHub Actions through the REST API (docs.github.com/en/rest/actions).

use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use super::detect::Origin;
use super::{Auth, CiError, CiProvider, CiState, RunRef, Verb, call, enc, env_token, text_of};
use crate::config::CiCfg;

const HOST: &str = "GitHub";

pub struct GithubActions {
    origin: Origin,
    /// API root; derived from the origin host when `None`.
    base: Option<String>,
    token_env: String,
    workflow: String,
    /// How long a dispatch waits before it looks for the run it started.
    settle: Duration,
}

impl GithubActions {
    pub fn new(cfg: &CiCfg, origin: Origin) -> Self {
        let token_env = if cfg.token_env.is_empty() { "GITHUB_TOKEN".to_string() } else { cfg.token_env.clone() };
        Self { origin, base: None, token_env, workflow: cfg.workflow.clone(), settle: Duration::from_secs(3) }
    }

    /// A fixed API root and repository, for a host that is not derived from `origin`.
    pub fn with_base(mut self, base: &str) -> Self {
        self.base = Some(base.trim_end_matches('/').to_string());
        self
    }

    pub fn with_settle(mut self, settle: Duration) -> Self {
        self.settle = settle;
        self
    }

    /// `(auth, repos/<slug> URL)`.
    async fn repo(&self) -> Result<(Auth, String), CiError> {
        let (host, slug) = self.origin.resolve().await?;
        let base = match &self.base {
            Some(base) => base.clone(),
            None if host == "github.com" => "https://api.github.com".into(),
            None => format!("https://{host}/api/v3"),
        };
        Ok((Auth::Bearer(env_token(&self.token_env)?), format!("{base}/repos/{slug}")))
    }

    async fn get(&self, auth: &Auth, url: &str) -> Result<Value, CiError> {
        call(HOST, Verb::Get, url, auth, None).await.map(|r| r.body)
    }

    /// The newest run id and URL of the dispatch workflow on `git_ref`.
    async fn latest_dispatch(&self, auth: &Auth, repo: &str, git_ref: &str) -> Result<Option<(u64, RunRef)>, CiError> {
        let url = format!("{repo}/actions/workflows/{}/runs?event=workflow_dispatch&branch={}&per_page=1", enc(&self.workflow), enc(git_ref));
        Ok(first_run(&self.get(auth, &url).await?).and_then(|r| Some((r.id.parse().ok()?, r))))
    }
}

fn first_run(body: &Value) -> Option<RunRef> {
    let run = body.get("workflow_runs")?.as_array()?.first()?;
    Some(RunRef { id: text_of(&run["id"])?, url: run["html_url"].as_str().unwrap_or_default().to_string() })
}

impl CiProvider for GithubActions {
    fn provider(&self) -> &str {
        "github-actions"
    }

    fn trigger<'a>(&'a self, git_ref: &'a str) -> BoxFuture<'a, Result<RunRef, CiError>> {
        Box::pin(async move {
            if self.workflow.is_empty() {
                return Err(CiError::NoProvider("ci.workflow names the workflow file a dispatch starts".into()));
            }
            let (auth, repo) = self.repo().await?;
            let before = self.latest_dispatch(&auth, &repo, git_ref).await?.map_or(0, |(id, _)| id);
            // POST /repos/{owner}/{repo}/actions/workflows/{workflow_id}/dispatches answers 204 without a run.
            let url = format!("{repo}/actions/workflows/{}/dispatches", enc(&self.workflow));
            call(HOST, Verb::Post, &url, &auth, Some(&json!({ "ref": git_ref }))).await?;
            for _ in 0..10 {
                tokio::time::sleep(self.settle).await;
                if let Some((id, run)) = self.latest_dispatch(&auth, &repo, git_ref).await?
                    && id > before
                {
                    return Ok(run);
                }
            }
            Err(CiError::NotFound(format!("the dispatch of {} on {git_ref}", self.workflow)))
        })
    }

    fn find<'a>(&'a self, sha: &'a str) -> BoxFuture<'a, Result<Option<RunRef>, CiError>> {
        Box::pin(async move {
            let (auth, repo) = self.repo().await?;
            // GET /repos/{owner}/{repo}/actions/runs?head_sha= lists the runs of one commit.
            let url = if self.workflow.is_empty() {
                format!("{repo}/actions/runs?head_sha={}&per_page=1", enc(sha))
            } else {
                format!("{repo}/actions/workflows/{}/runs?head_sha={}&per_page=1", enc(&self.workflow), enc(sha))
            };
            Ok(first_run(&self.get(&auth, &url).await?))
        })
    }

    fn status<'a>(&'a self, run: &'a RunRef) -> BoxFuture<'a, Result<CiState, CiError>> {
        Box::pin(async move {
            let (auth, repo) = self.repo().await?;
            // GET /repos/{owner}/{repo}/actions/runs/{run_id}: `status`, then `conclusion` once completed.
            let body = self.get(&auth, &format!("{repo}/actions/runs/{}", enc(&run.id))).await?;
            if body["status"].as_str() != Some("completed") {
                return Ok(CiState::Pending);
            }
            let conclusion = body["conclusion"].as_str().unwrap_or_default();
            if matches!(conclusion, "success" | "neutral" | "skipped") {
                return Ok(CiState::Passed);
            }
            let url = body["html_url"].as_str().filter(|u| !u.is_empty()).unwrap_or(&run.url).to_string();
            // GET /repos/{owner}/{repo}/actions/runs/{run_id}/jobs: the first job that did not succeed.
            let jobs = self.get(&auth, &format!("{repo}/actions/runs/{}/jobs?per_page=100", enc(&run.id))).await.unwrap_or(Value::Null);
            let failing = jobs["jobs"].as_array().and_then(|list| {
                list.iter().find(|j| !matches!(j["conclusion"].as_str(), None | Some("success" | "skipped" | "neutral")))
            });
            let summary = failing.and_then(|j| j["name"].as_str()).map_or_else(|| format!("run {conclusion}"), str::to_string);
            Ok(CiState::Failed { url, summary })
        })
    }
}
