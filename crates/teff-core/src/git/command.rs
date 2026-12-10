use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::Git;
use crate::commands::{Command, CommandSpec};
use crate::engine::CommandCx;
use crate::protocol::{Event, TextKind};

pub struct GitCommand {
    spec: CommandSpec,
    git: Option<Arc<Git>>,
}

impl GitCommand {
    pub fn new(git: Option<Arc<Git>>) -> Self {
        Self {
            spec: CommandSpec::new("git", "Show branch, changes and git policy", "/git"),
            git,
        }
    }

    async fn text(&self, cx: &mut CommandCx<'_>) -> Result<String, super::GitError> {
        let Some(git) = &self.git else {
            return Ok("not a git repository; git policy inactive".into());
        };
        let config = &cx.settings().workflow.git;
        let branch = git.current_branch().await?.unwrap_or_else(|| "HEAD".into());
        let upstream = git
            .run(&[
                "rev-parse",
                "--abbrev-ref",
                "--symbolic-full-name",
                "@{upstream}",
            ])
            .await
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| config.base.clone());
        let range = format!("{upstream}..HEAD");
        let count = git.run(&["rev-list", "--count", &range]).await?;
        let changes = git.dirty().await?.len();
        Ok(format!(
            "branch {branch} (base {})\npending {} commits ahead of {upstream}\nchanges {changes} files uncommitted\npolicy commit {} push {} dirty {} on base [{}]",
            config.base,
            count.trim(),
            config.commit,
            config.push,
            config.dirty_tree,
            config.on_base.join(", ")
        ))
    }
}

impl Command for GitCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let event = match self.text(cx).await {
                Ok(text) => Event::Text {
                    kind: TextKind::Finding,
                    text,
                    done: true,
                },
                Err(e) => Event::Error {
                    message: e.to_string(),
                },
            };
            let _ = cx.events().send(event).await;
        })
    }
}
