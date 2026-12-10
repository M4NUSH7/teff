//! GitHub pull requests.

use super::*;
use serde_json::json;

pub(super) struct Github(pub(super) HttpRepo);

impl RepoClient for Github {
    fn provider(&self) -> &str {
        "github"
    }

    fn open_pr<'a>(&'a self, req: &'a PrRequest) -> BoxFuture<'a, Result<PrRef, RepoError>> {
        Box::pin(async move {
            // POST /repos/{owner}/{repo}/pulls: https://docs.github.com/en/rest/pulls/pulls#create-a-pull-request
            let path = format!("/repos/{}/pulls", self.0.path_slug(false)?);
            let value = self.0.json(&path, Some(json!({"head": req.head, "base": req.base, "title": req.title, "body": req.body, "draft": req.draft || self.0.draft}))).await?;
            self.0.reference(&value, "number", "/html_url")
        })
    }

    fn pr_status<'a>(&'a self, pr: &'a PrRef) -> BoxFuture<'a, Result<PrState, RepoError>> {
        Box::pin(async move {
            // GET /repos/{owner}/{repo}/pulls/{number}: https://docs.github.com/en/rest/pulls/pulls#get-a-pull-request
            let path = format!("/repos/{}/pulls/{}", self.0.path_slug(false)?, pr.number);
            let value = self.0.json(&path, None).await?;
            match value.get("state").and_then(Value::as_str) {
                Some("closed")
                    if value.get("merged").and_then(Value::as_bool) == Some(true)
                        || value.get("merged_at").is_some_and(Value::is_string) =>
                {
                    Ok(PrState::Merged)
                }
                Some("closed") => Ok(PrState::Closed),
                Some("open") => Ok(PrState::Open),
                _ => Err(self.0.malformed("unknown pull request state")),
            }
        })
    }
}
