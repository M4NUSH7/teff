//! The pre-task version of a file and the diff of findings against it.

use std::{collections::HashMap, path::Path, time::Duration};

use super::external::{ProcessSpawn, Spawn, tool_path};
use crate::srule::Finding;

// The review runs before the per-task commit (workflow/runner.rs, then git task_done), so HEAD is the state before the task.
const BASE: &str = "HEAD";
const GIT_TIMEOUT: Duration = Duration::from_secs(20);

type Key = (String, String);

/// `git show HEAD:./<rel>` from `root`; `None` outside a repository, for a new or untracked file, or on any git failure.
pub(super) fn head_source(root: &Path, rel: &str) -> Option<String> {
    let git = tool_path("git")?;
    let args = ["show".to_owned(), format!("{BASE}:./{rel}")];
    match ProcessSpawn.run(&git, &args, root, GIT_TIMEOUT) {
        Ok((0, text)) => Some(text),
        _ => None,
    }
}

pub(super) fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(super) fn key(finding: &Finding) -> Key {
    (finding.rule_id.clone(), collapse(&finding.text))
}

/// Findings of `current` that exceed the count `head_count` reports for their key; the latest lines are kept.
pub(super) fn surplus_by(
    current: Vec<Finding>,
    head_count: impl Fn(&Key) -> usize,
) -> Vec<Finding> {
    let mut keep: HashMap<Key, usize> = HashMap::new();
    for finding in &current {
        *keep.entry(key(finding)).or_default() += 1;
    }
    for (key, count) in &mut keep {
        *count = count.saturating_sub(head_count(key));
    }
    let mut fresh = Vec::new();
    for finding in current.into_iter().rev() {
        if let Some(left) = keep.get_mut(&key(&finding)).filter(|left| **left > 0) {
            *left -= 1;
            fresh.push(finding);
        }
    }
    fresh.reverse();
    fresh
}

/// Built-in findings new against the `HEAD` source; without one every finding is new.
pub(super) fn new_findings(
    current: Vec<Finding>,
    head: Option<&str>,
    scan: impl Fn(&str) -> Vec<Finding>,
) -> Vec<Finding> {
    let Some(head) = head else { return current };
    let mut counts: HashMap<Key, usize> = HashMap::new();
    for finding in scan(head) {
        *counts.entry(key(&finding)).or_default() += 1;
    }
    surplus_by(current, |key| counts.get(key).copied().unwrap_or(0))
}
