//! Shell templates for repositories without a built-in REST provider.

use super::*;
use crate::config::layers::Span;
use crate::config::vars::{Shell, Template};
use std::process::Stdio;

pub(super) struct CommandRepo {
    open_pr: String,
    pr_status: String,
    token_env: String,
    vars: RepoVars,
}

impl CommandRepo {
    pub(super) fn new(cfg: &RepoCfg, vars: RepoVars) -> Self {
        Self {
            open_pr: cfg.command.open_pr.clone(),
            pr_status: cfg.command.pr_status.clone(),
            token_env: cfg.token_env.clone(),
            vars,
        }
    }

    async fn run(
        &self,
        template: &str,
        vars: &(dyn VarSource + Sync),
    ) -> Result<String, RepoError> {
        let secret = if self.token_env.is_empty() {
            None
        } else {
            Some(Secret::new(
                std::env::var(&self.token_env)
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| RepoError::MissingToken(self.token_env.clone()))?,
            ))
        };
        if template.trim().is_empty() {
            return Err(RepoError::Command("command template is empty".into()));
        }
        let shell = if cfg!(windows) {
            Shell::PowerShell
        } else {
            Shell::Posix
        };
        let command = Template::parse(template, Span::default())
            .and_then(|t| t.render(vars, shell))
            .map_err(|_| RepoError::Command("invalid command template".into()))?;
        let mut child = if cfg!(windows) {
            let mut child = tokio::process::Command::new("powershell");
            child.args(["-NoProfile", "-NonInteractive", "-Command", &command]);
            child
        } else {
            let mut child = tokio::process::Command::new("sh");
            child.args(["-c", &command]);
            child
        };
        child
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(30), child.output())
            .await
            .map_err(|_| RepoError::Command("timed out after 30 seconds".into()))?
            .map_err(|_| RepoError::Command("could not execute command".into()))?;
        if !output.status.success() {
            return Err(RepoError::Command(format!("exit {}", output.status)));
        }
        let text = String::from_utf8(output.stdout)
            .map_err(|_| RepoError::Command("stdout is not UTF-8".into()))?;
        let line = text.lines().next().unwrap_or("").trim();
        if line.is_empty() {
            return Err(RepoError::Command("first stdout line is empty".into()));
        }
        if secret
            .as_ref()
            .is_some_and(|secret| line.contains(secret.expose()))
        {
            return Err(RepoError::Command(
                "stdout contains the repository token".into(),
            ));
        }
        Ok(line.into())
    }
}

impl RepoClient for CommandRepo {
    fn provider(&self) -> &str {
        "command"
    }

    fn open_pr<'a>(&'a self, req: &'a PrRequest) -> BoxFuture<'a, Result<PrRef, RepoError>> {
        Box::pin(async move {
            let vars = RequestVars {
                repo: &self.vars,
                request: req,
            };
            let line = self.run(&self.open_pr, &vars).await?;
            if let Ok(number) = line.parse::<u64>() {
                if number == 0 {
                    return Err(RepoError::Command("request id must be positive".into()));
                }
                return Ok(PrRef {
                    number,
                    url: String::new(),
                });
            }
            if !line.starts_with("https://") && !line.starts_with("http://") {
                return Err(RepoError::Command(
                    "first stdout line must be a URL or numeric id".into(),
                ));
            }
            let number = line
                .trim_end_matches('/')
                .rsplit('/')
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            Ok(PrRef { number, url: line })
        })
    }

    fn pr_status<'a>(&'a self, pr: &'a PrRef) -> BoxFuture<'a, Result<PrState, RepoError>> {
        Box::pin(async move {
            let mut vars = self.vars.clone();
            vars.pr_number = Some(pr.number);
            match self
                .run(&self.pr_status, &vars)
                .await?
                .to_ascii_lowercase()
                .as_str()
            {
                "open" => Ok(PrState::Open),
                "merged" => Ok(PrState::Merged),
                "closed" => Ok(PrState::Closed),
                _ => Err(RepoError::Command(
                    "first status line must be open, merged or closed".into(),
                )),
            }
        })
    }
}

struct RequestVars<'a> {
    repo: &'a RepoVars,
    request: &'a PrRequest,
}

impl VarSource for RequestVars<'_> {
    fn get(&self, name: &str) -> Option<VarValue> {
        match name {
            "git.branch" => Some(VarValue::Str(self.request.head.clone())),
            "git.default_branch" => Some(VarValue::Str(self.request.base.clone())),
            _ => self.repo.get(name),
        }
    }
}
