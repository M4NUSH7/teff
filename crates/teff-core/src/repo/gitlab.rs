//! GitLab merge requests.

use super::*;
use serde_json::json;

pub(super) struct Gitlab(pub(super) HttpRepo);

impl RepoClient for Gitlab {
    fn provider(&self) -> &str {
        "gitlab"
    }

    fn open_pr<'a>(&'a self, req: &'a PrRequest) -> BoxFuture<'a, Result<PrRef, RepoError>> {
        Box::pin(async move {
            // POST /projects/:id/merge_requests: https://docs.gitlab.com/api/merge_requests/#create-a-merge-request
            let path = format!("/projects/{}/merge_requests", self.0.path_slug(true)?);
            let title = if (req.draft || self.0.draft) && !req.title.starts_with("Draft:") {
                format!("Draft: {}", req.title)
            } else {
                req.title.clone()
            };
            let value = self.0.json(&path, Some(json!({"source_branch": req.head, "target_branch": req.base, "title": title, "description": req.body}))).await?;
            self.0.reference(&value, "iid", "/web_url")
        })
    }

    fn pr_status<'a>(&'a self, pr: &'a PrRef) -> BoxFuture<'a, Result<PrState, RepoError>> {
        Box::pin(async move {
            // GET /projects/:id/merge_requests/:iid: https://docs.gitlab.com/api/merge_requests/#get-single-mr
            let path = format!(
                "/projects/{}/merge_requests/{}",
                self.0.path_slug(true)?,
                pr.number
            );
            let value = self.0.json(&path, None).await?;
            match value.get("state").and_then(Value::as_str) {
                Some("opened") => Ok(PrState::Open),
                Some("merged") => Ok(PrState::Merged),
                Some("closed") => Ok(PrState::Closed),
                _ => Err(self.0.malformed("unknown merge request state")),
            }
        })
    }
}
