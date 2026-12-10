//! Bitbucket Pipelines through the Cloud REST API (developer.atlassian.com/cloud/bitbucket/rest/api-group-pipelines).

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use super::detect::Origin;
use super::{Auth, CiError, CiProvider, CiState, RunRef, Verb, call, enc, env_token, text_of};
use crate::config::CiCfg;

const HOST: &str = "Bitbucket";

pub struct BitbucketPipelines {
    origin: Origin,
    base: Option<String>,
    token_env: String,
}

impl BitbucketPipelines {
    pub fn new(cfg: &CiCfg, origin: Origin) -> Self {
        let token_env = if cfg.token_env.is_empty() { "BITBUCKET_TOKEN".to_string() } else { cfg.token_env.clone() };
        Self { origin, base: None, token_env }
    }

    pub fn with_base(mut self, base: &str) -> Self {
        self.base = Some(base.trim_end_matches('/').to_string());
        self
    }

    /// `(auth, <api>/repositories/<workspace>/<repo>/pipelines, workspace/repo)`.
    async fn pipelines(&self) -> Result<(Auth, String, String), CiError> {
        let (_, path) = self.origin.resolve().await?;
        let base = self.base.clone().unwrap_or_else(|| "https://api.bitbucket.org/2.0".into());
        Ok((Auth::Bearer(env_token(&self.token_env)?), format!("{base}/repositories/{path}/pipelines"), path))
    }
}

fn run_of(v: &Value, path: &str) -> Option<RunRef> {
    let id = text_of(&v["uuid"])?;
    let url = text_of(&v["build_number"]).map(|n| format!("https://bitbucket.org/{path}/pipelines/results/{n}")).unwrap_or_default();
    Some(RunRef { id, url })
}

impl CiProvider for BitbucketPipelines {
    fn provider(&self) -> &str {
        "bitbucket-pipelines"
    }

    fn trigger<'a>(&'a self, git_ref: &'a str) -> BoxFuture<'a, Result<RunRef, CiError>> {
        Box::pin(async move {
            let (auth, url, path) = self.pipelines().await?;
            // POST /repositories/{workspace}/{repo_slug}/pipelines starts a pipeline on a ref target.
            let body = json!({ "target": { "type": "pipeline_ref_target", "ref_type": "branch", "ref_name": git_ref } });
            let reply = call(HOST, Verb::Post, &format!("{url}/"), &auth, Some(&body)).await?;
            run_of(&reply.body, &path).ok_or_else(|| CiError::NotFound(format!("the pipeline created on {git_ref}")))
        })
    }

    fn find<'a>(&'a self, sha: &'a str) -> BoxFuture<'a, Result<Option<RunRef>, CiError>> {
        Box::pin(async move {
            let (auth, url, path) = self.pipelines().await?;
            // GET /repositories/{workspace}/{repo_slug}/pipelines?sort=-created_on: the newest pipelines; match the commit.
            let reply = call(HOST, Verb::Get, &format!("{url}/?sort=-created_on&pagelen=50"), &auth, None).await?;
            let found = reply.body["values"].as_array().and_then(|list| {
                list.iter().find(|p| p["target"]["commit"]["hash"].as_str().is_some_and(|h| !h.is_empty() && (h == sha || sha.starts_with(h) || h.starts_with(sha))))
            });
            Ok(found.and_then(|p| run_of(p, &path)))
        })
    }

    fn status<'a>(&'a self, run: &'a RunRef) -> BoxFuture<'a, Result<CiState, CiError>> {
        Box::pin(async move {
            let (auth, url, _) = self.pipelines().await?;
            // GET .../pipelines/{pipeline_uuid}: `state.name` PENDING, IN_PROGRESS or COMPLETED; `state.result.name` once completed.
            let body = call(HOST, Verb::Get, &format!("{url}/{}", enc(&run.id)), &auth, None).await?.body;
            if body["state"]["name"].as_str() != Some("COMPLETED") {
                return Ok(CiState::Pending);
            }
            let result = body["state"]["result"]["name"].as_str().unwrap_or_default();
            if result == "SUCCESSFUL" {
                return Ok(CiState::Passed);
            }
            // GET .../pipelines/{pipeline_uuid}/steps/: the first step whose result is not successful.
            let steps = call(HOST, Verb::Get, &format!("{url}/{}/steps/", enc(&run.id)), &auth, None).await.map(|r| r.body).unwrap_or(Value::Null);
            let bad = steps["values"].as_array().and_then(|list| list.iter().find(|s| matches!(s["state"]["result"]["name"].as_str(), Some("FAILED" | "ERROR" | "STOPPED"))));
            let summary = bad.and_then(|s| s["name"].as_str()).map_or_else(|| format!("pipeline {}", result.to_lowercase()), str::to_string);
            Ok(CiState::Failed { url: run.url.clone(), summary })
        })
    }
}
