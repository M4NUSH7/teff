//! Jenkins through its remote access API (www.jenkins.io/doc/book/using/remote-access-api).

use futures_util::future::BoxFuture;
use serde_json::Value;

use super::{Auth, CiError, CiProvider, CiState, RunRef, Verb, call, enc, env_token, text_of};
use crate::config::CiCfg;

const HOST: &str = "Jenkins";

pub struct Jenkins {
    url: String,
    job: String,
    user_env: String,
    token_env: String,
}

impl Jenkins {
    pub fn new(cfg: &CiCfg) -> Self {
        let j = &cfg.jenkins;
        Self { url: j.url.trim().trim_end_matches('/').to_string(), job: j.job.clone(), user_env: j.user_env.clone(), token_env: j.token_env.clone() }
    }

    fn auth(&self) -> Result<Auth, CiError> {
        Ok(Auth::Basic(env_token(&self.user_env)?, env_token(&self.token_env)?))
    }

    /// `<url>/job/a/job/b` for the job `a/b`.
    fn job_url(&self) -> Result<String, CiError> {
        let parts: Vec<String> = self.job.split('/').filter(|p| !p.is_empty()).map(|p| format!("job/{}", enc(p))).collect();
        if parts.is_empty() {
            return Err(CiError::NoProvider("ci.jenkins.job names the job to run".into()));
        }
        Ok(format!("{}/{}", self.url, parts.join("/")))
    }
}

impl CiProvider for Jenkins {
    fn provider(&self) -> &str {
        "jenkins"
    }

    fn trigger<'a>(&'a self, _git_ref: &'a str) -> BoxFuture<'a, Result<RunRef, CiError>> {
        Box::pin(async move {
            let (auth, job) = (self.auth()?, self.job_url()?);
            // POST <job>/build answers 201 with the queue item in `Location`.
            let reply = call(HOST, Verb::Post, &format!("{job}/build"), &auth, None).await?;
            let item = reply.location.as_deref().and_then(|l| l.trim_end_matches('/').rsplit('/').next()).filter(|n| n.chars().all(|c| c.is_ascii_digit()) && !n.is_empty());
            let item = item.ok_or_else(|| CiError::NotFound("the queued build (no Location header)".into()))?;
            Ok(RunRef { id: format!("q{item}"), url: String::new() })
        })
    }

    fn find<'a>(&'a self, sha: &'a str) -> BoxFuture<'a, Result<Option<RunRef>, CiError>> {
        Box::pin(async move {
            let (auth, job) = (self.auth()?, self.job_url()?);
            // GET <job>/api/json?tree=builds[...]: each build's `lastBuiltRevision.SHA1` is the commit it built.
            let tree = enc("builds[number,url,actions[lastBuiltRevision[SHA1]]]{0,30}");
            let body = call(HOST, Verb::Get, &format!("{job}/api/json?tree={tree}"), &auth, None).await?.body;
            let found = body["builds"].as_array().and_then(|builds| {
                builds.iter().find(|b| b["actions"].as_array().is_some_and(|a| a.iter().any(|x| x["lastBuiltRevision"]["SHA1"].as_str() == Some(sha))))
            });
            Ok(found.and_then(|b| Some(RunRef { id: text_of(&b["number"])?, url: b["url"].as_str().unwrap_or_default().to_string() })))
        })
    }

    fn status<'a>(&'a self, run: &'a RunRef) -> BoxFuture<'a, Result<CiState, CiError>> {
        Box::pin(async move {
            let (auth, job) = (self.auth()?, self.job_url()?);
            let mut number = run.id.clone();
            let mut url = run.url.clone();
            if let Some(item) = run.id.strip_prefix('q') {
                // GET <jenkins>/queue/item/<n>/api/json: `executable` appears once the build starts.
                let queued = call(HOST, Verb::Get, &format!("{}/queue/item/{item}/api/json", self.url), &auth, None).await?.body;
                if queued["cancelled"].as_bool() == Some(true) {
                    return Ok(CiState::Failed { url: String::new(), summary: "the queued build was cancelled".into() });
                }
                match text_of(&queued["executable"]["number"]) {
                    Some(n) => {
                        number = n;
                        url = queued["executable"]["url"].as_str().unwrap_or_default().to_string();
                    }
                    None => return Ok(CiState::Pending),
                }
            }
            // GET <job>/<n>/api/json: `building`, and `result` (SUCCESS, FAILURE, UNSTABLE, ABORTED) once done.
            let build = format!("{job}/{}", enc(&number));
            let body = call(HOST, Verb::Get, &format!("{build}/api/json"), &auth, None).await?.body;
            if body["building"].as_bool() == Some(true) {
                return Ok(CiState::Pending);
            }
            let Some(result) = body["result"].as_str() else { return Ok(CiState::Pending) };
            if result == "SUCCESS" {
                return Ok(CiState::Passed);
            }
            let url = if url.is_empty() { body["url"].as_str().unwrap_or(&build).to_string() } else { url };
            // GET <build>/wfapi/describe (Pipeline Stage View): the first stage that did not succeed.
            let stages = call(HOST, Verb::Get, &format!("{build}/wfapi/describe"), &auth, None).await.map(|r| r.body).unwrap_or(Value::Null);
            let bad = stages["stages"].as_array().and_then(|l| l.iter().find(|s| matches!(s["status"].as_str(), Some("FAILED" | "UNSTABLE" | "ABORTED"))));
            let summary = bad.and_then(|s| s["name"].as_str()).map_or_else(|| format!("build {result}"), str::to_string);
            Ok(CiState::Failed { url, summary })
        })
    }
}
