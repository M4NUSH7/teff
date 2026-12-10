//! Bitbucket Cloud pull requests.

use super::*;
use serde_json::json;

pub(super) struct Bitbucket(pub(super) HttpRepo);

impl RepoClient for Bitbucket {
    fn provider(&self) -> &str {
        "bitbucket"
    }

    fn open_pr<'a>(&'a self, req: &'a PrRequest) -> BoxFuture<'a, Result<PrRef, RepoError>> {
        Box::pin(async move {
            // POST /repositories/{workspace}/{repo_slug}/pullrequests: https://developer.atlassian.com/cloud/bitbucket/rest/api-group-pullrequests/#api-repositories-workspace-repo-slug-pullrequests-post
            let path = format!("/repositories/{}/pullrequests", self.0.path_slug(false)?);
            let value = self.0.json(&path, Some(json!({"title": req.title, "description": req.body, "source": {"branch": {"name": req.head}}, "destination": {"branch": {"name": req.base}}, "draft": req.draft || self.0.draft}))).await?;
            self.0.reference(&value, "id", "/links/html/href")
        })
    }

    fn pr_status<'a>(&'a self, pr: &'a PrRef) -> BoxFuture<'a, Result<PrState, RepoError>> {
        Box::pin(async move {
            // GET /repositories/{workspace}/{repo_slug}/pullrequests/{id}: https://developer.atlassian.com/cloud/bitbucket/rest/api-group-pullrequests/#api-repositories-workspace-repo-slug-pullrequests-pull-request-id-get
            let path = format!(
                "/repositories/{}/pullrequests/{}",
                self.0.path_slug(false)?,
                pr.number
            );
            let value = self.0.json(&path, None).await?;
            match value.get("state").and_then(Value::as_str) {
                Some("OPEN") => Ok(PrState::Open),
                Some("MERGED") => Ok(PrState::Merged),
                Some("DECLINED" | "SUPERSEDED") => Ok(PrState::Closed),
                _ => Err(self.0.malformed("unknown pull request state")),
            }
        })
    }
}
