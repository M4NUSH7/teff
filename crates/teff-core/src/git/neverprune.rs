//! Neverprune marks in local git config (`branch.<name>.teffNeverprune`) and the
//! `/neverprune-true` and `/neverprune-false` commands.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures_util::future::BoxFuture;

use super::runner::{Git, GitError, branch_name};
use crate::commands::{Command, CommandSpec};
use crate::engine::CommandCx;
use crate::protocol::{Event, TextKind};

const HOURS_USAGE: &str = "usage: /neverprune-true-<hours>h, hours 1-8760";
const TRUE_USAGE: &str = "usage: /neverprune-true[-<hours>h] [branch]";
const FALSE_USAGE: &str = "usage: /neverprune-false [branch]";
const MARKS: &str = r"^branch\..*\.teffneverprune$";

// [SOT:git:neverprune] a branch pinned against pruning: forever or until a Unix time
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Forever,
    /// Unix seconds, UTC.
    Until(i64),
}

impl Mark {
    /// `true` or decimal digits.
    pub fn parse(v: &str) -> Option<Mark> {
        if v == "true" {
            return Some(Mark::Forever);
        }
        if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        v.parse().ok().map(Mark::Until)
    }

    pub fn render(&self) -> String {
        match self {
            Mark::Forever => "true".into(),
            Mark::Until(secs) => secs.to_string(),
        }
    }

    pub fn active(&self, now: i64) -> bool {
        match self {
            Mark::Forever => true,
            Mark::Until(secs) => now < *secs,
        }
    }

    pub fn expires(&self) -> Option<i64> {
        match self {
            Mark::Forever => None,
            Mark::Until(secs) => Some(*secs),
        }
    }
}

/// `24h` is 24; only `[1-9][0-9]*h` within 1 to 8760.
pub fn parse_hours(s: &str) -> Result<u32, String> {
    let digits = s
        .strip_suffix('h')
        .filter(|d| !d.is_empty() && !d.starts_with('0') && d.bytes().all(|b| b.is_ascii_digit()));
    match digits.and_then(|d| d.parse::<u32>().ok()) {
        Some(hours) if (1..=8760).contains(&hours) => Ok(hours),
        _ => Err(HOURS_USAGE.into()),
    }
}

fn key(branch: &str) -> String {
    format!("branch.{branch}.teffNeverprune")
}

/// Every stored mark, expired ones included.
async fn stored(git: &Git) -> Result<BTreeMap<String, Mark>, GitError> {
    let out = match git.run_admin(&["config", "--local", "--get-regexp", MARKS]).await {
        Ok(out) => out,
        Err(GitError::Failed(line)) if line == "git failed" => return Ok(BTreeMap::new()),
        Err(e) => return Err(e),
    };
    let mut found = BTreeMap::new();
    for line in out.lines() {
        let Some((variable, value)) = line.split_once(' ') else {
            continue;
        };
        let name = variable
            .strip_prefix("branch.")
            .and_then(|v| v.strip_suffix(".teffneverprune"));
        if let (Some(name), Some(mark)) = (name, Mark::parse(value.trim())) {
            found.insert(name.to_string(), mark);
        }
    }
    Ok(found)
}

async fn unset(git: &Git, branch: &str) -> Result<(), GitError> {
    git.run_admin(&["config", "--local", "--unset", &key(branch)])
        .await
        .map(|_| ())
}

/// The active marks by branch name.
pub async fn marks(git: &Git, now: i64) -> Result<BTreeMap<String, Mark>, GitError> {
    let mut found = stored(git).await?;
    found.retain(|_, mark| mark.active(now));
    Ok(found)
}

pub async fn get(git: &Git, branch: &str, now: i64) -> Result<Option<Mark>, GitError> {
    Ok(marks(git, now).await?.remove(branch))
}

/// The branch must be a valid local branch other than `base`.
async fn ensure_local(git: &Git, branch: &str, base: &str) -> Result<(), GitError> {
    if !branch_name(branch) {
        return Err(GitError::Refused(format!("invalid branch name {branch}; next: use a name that git accepts as a branch")));
    }
    if branch == base {
        return Err(GitError::Refused(format!(
            "neverprune is refused on the default branch {base}; next: pick a branch other than {base}"
        )));
    }
    let reference = format!("refs/heads/{branch}");
    match git
        .run_admin(&["rev-parse", "--verify", "--quiet", &reference])
        .await
    {
        Ok(_) => Ok(()),
        Err(GitError::Failed(_)) => Err(GitError::Refused(format!("no local branch {branch}"))),
        Err(e) => Err(e),
    }
}

/// Replaces any earlier mark on `branch`.
pub async fn set(git: &Git, branch: &str, mark: Mark, base: &str) -> Result<(), GitError> {
    ensure_local(git, branch, base).await?;
    git.run_admin(&["config", "--local", &key(branch), &mark.render()])
        .await
        .map(|_| ())
}

/// False when there was no mark.
pub async fn clear(git: &Git, branch: &str) -> Result<bool, GitError> {
    if !branch_name(branch) {
        return Err(GitError::Refused(format!("invalid branch name {branch}")));
    }
    if !stored(git).await?.contains_key(branch) {
        return Ok(false);
    }
    unset(git, branch).await?;
    Ok(true)
}

/// Unsets the expired marks and returns their branch names.
pub async fn sweep(git: &Git, now: i64) -> Result<Vec<String>, GitError> {
    let mut swept = Vec::new();
    for (name, mark) in stored(git).await? {
        if !mark.active(now) {
            unset(git, &name).await?;
            swept.push(name);
        }
    }
    Ok(swept)
}

/// `24`, `24h`, `0h` and `24d` read as a duration; anything else is a branch.
fn duration_like(word: &str) -> bool {
    let digits = word.strip_suffix(|c: char| c.is_ascii_alphabetic()).unwrap_or(word);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn message(e: GitError) -> String {
    match e {
        GitError::Refused(text) => text,
        other => other.to_string(),
    }
}

async fn current_or(git: &Git, named: Option<&str>) -> Result<String, String> {
    match named {
        Some(branch) => Ok(branch.to_string()),
        None => git
            .current_branch()
            .await
            .map_err(message)?
            .ok_or_else(|| "detached HEAD; name a branch".to_string()),
    }
}

async fn send(cx: &mut CommandCx<'_>, outcome: Result<String, String>) {
    let event = match outcome {
        Ok(text) => Event::Text {
            kind: TextKind::Finding,
            text,
            done: true,
        },
        Err(message) => Event::Error { message },
    };
    let _ = cx.events().send(event).await;
}

pub struct NeverpruneTrue {
    spec: CommandSpec,
    git: Option<Arc<Git>>,
}

impl NeverpruneTrue {
    pub fn new(git: Option<Arc<Git>>) -> Self {
        Self {
            spec: CommandSpec::new(
                "neverprune-true",
                "Keep a branch from pruning, until cleared or for N hours",
                "/neverprune-true[-<N>h] [branch]",
            )
            .with_dash_args(),
            git,
        }
    }

    async fn mark(&self, args: &str, base: &str) -> Result<String, String> {
        let Some(git) = &self.git else {
            return Err("not a git repository".into());
        };
        let mut words = args.split_whitespace().peekable();
        let hours = match words.next_if(|w| duration_like(w)) {
            Some(word) => Some(parse_hours(word)?),
            None => None,
        };
        let rest: Vec<&str> = words.collect();
        if rest.len() > 1 || rest.first().is_some_and(|b| !branch_name(b)) {
            return Err(TRUE_USAGE.into());
        }
        let branch = current_or(git, rest.first().copied()).await?;
        let now = chrono::Utc::now().timestamp();
        let (mark, until) = match hours {
            None => (Mark::Forever, "kept until cleared".to_string()),
            Some(h) => {
                let expiry = now + i64::from(h) * 3600;
                let when = chrono::DateTime::from_timestamp(expiry, 0)
                    .map(|t| t.format("%Y-%m-%d %H:%M").to_string())
                    .unwrap_or_default();
                (Mark::Until(expiry), format!("kept until {when} UTC ({h}h)"))
            }
        };
        set(git, &branch, mark, base).await.map_err(message)?;
        Ok(format!("neverprune  {branch}  {until}"))
    }
}

impl Command for NeverpruneTrue {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let base = cx.settings().workflow.git.base.clone();
            let outcome = self.mark(args, &base).await;
            send(cx, outcome).await;
        })
    }
}

pub struct NeverpruneFalse {
    spec: CommandSpec,
    git: Option<Arc<Git>>,
}

impl NeverpruneFalse {
    pub fn new(git: Option<Arc<Git>>) -> Self {
        Self {
            spec: CommandSpec::new(
                "neverprune-false",
                "Clear a branch's neverprune mark",
                "/neverprune-false [branch]",
            ),
            git,
        }
    }

    async fn unmark(&self, args: &str, base: &str) -> Result<String, String> {
        let Some(git) = &self.git else {
            return Err("not a git repository".into());
        };
        let words: Vec<&str> = args.split_whitespace().collect();
        if words.len() > 1 || words.first().is_some_and(|b| !branch_name(b)) {
            return Err(FALSE_USAGE.into());
        }
        let branch = current_or(git, words.first().copied()).await?;
        ensure_local(git, &branch, base).await.map_err(message)?;
        let was = clear(git, &branch).await.map_err(message)?;
        let state = if was { "cleared" } else { "no mark" };
        Ok(format!("neverprune  {branch}  {state}"))
    }
}

impl Command for NeverpruneFalse {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let base = cx.settings().workflow.git.base.clone();
            let outcome = self.unmark(args, &base).await;
            send(cx, outcome).await;
        })
    }
}
