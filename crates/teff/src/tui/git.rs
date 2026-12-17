//! The git state for the welcome box, read once at start. Absent git, a folder outside a
//! repository or a git slower than the timeout give no git state.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// How long the whole read may take.
pub const TIMEOUT: Duration = Duration::from_secs(2);
/// Characters of the commit shown in place of a branch.
const COMMIT_SHOWN: usize = 7;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitState {
    /// The branch, or `HEAD` when detached.
    pub branch: String,
    /// Commits ahead of and behind `main`, or the upstream when there is no `main` or the
    /// branch is `main`; `None` when there is nothing to compare with.
    pub ahead_behind: Option<(u32, u32)>,
    /// Files changed, staged or untracked.
    pub changed: u32,
}

/// Reads the git state of `dir` within `TIMEOUT`.
pub fn read(dir: &Path) -> Option<GitState> {
    let deadline = Instant::now() + TIMEOUT;
    let status = run(dir, &["status", "--porcelain=v2", "--branch"], deadline)?;
    let mut state = parse_status(&status)?;
    if state.branch != "main" && state.branch != "HEAD" {
        let counts = run(
            dir,
            &["rev-list", "--left-right", "--count", "HEAD...main", "--"],
            deadline,
        );
        if let Some(pair) = counts.as_deref().and_then(parse_counts) {
            state.ahead_behind = Some(pair);
        }
    }
    // no branch: the first characters of the commit stand in its place
    if state.branch == "HEAD"
        && let Some(oid) = commit_of(&status)
    {
        state.branch = oid.chars().take(COMMIT_SHOWN).collect();
    }
    Some(state)
}

/// The commit `git status --porcelain=v2 --branch` names, `None` before the first commit.
fn commit_of(out: &str) -> Option<&str> {
    out.lines().find_map(|line| line.strip_prefix("# branch.oid ")).filter(|oid| *oid != "(initial)")
}

/// The branch, the upstream's `+a -b` and the changed-file count of `git status --porcelain=v2
/// --branch`.
pub fn parse_status(out: &str) -> Option<GitState> {
    let mut state = GitState::default();
    let mut seen_head = false;
    for line in out.lines() {
        if let Some(head) = line.strip_prefix("# branch.head ") {
            seen_head = true;
            state.branch = if head == "(detached)" {
                "HEAD".to_owned()
            } else {
                head.to_owned()
            };
        } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
            let mut parts = ab.split_whitespace();
            let ahead = parts.next().and_then(|a| a.strip_prefix('+')?.parse().ok());
            let behind = parts.next().and_then(|b| b.strip_prefix('-')?.parse().ok());
            if let (Some(a), Some(b)) = (ahead, behind) {
                state.ahead_behind = Some((a, b));
            }
        } else if !line.starts_with('#') && !line.trim().is_empty() {
            state.changed += 1;
        }
    }
    seen_head.then_some(state)
}

/// `{ahead}\t{behind}` of `git rev-list --left-right --count HEAD...main`.
pub fn parse_counts(out: &str) -> Option<(u32, u32)> {
    let mut parts = out.split_whitespace();
    let ahead = parts.next()?.parse().ok()?;
    let behind = parts.next()?.parse().ok()?;
    Some((ahead, behind))
}

/// Runs `git args` in `dir`; its stdout when it exits 0 before `deadline`, else `None` (a
/// late git is killed).
fn run(dir: &Path, args: &[&str], deadline: Instant) -> Option<String> {
    let mut child = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    // read on a thread so a full pipe cannot stall the child past the deadline
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        stdout.read_to_string(&mut buf).ok().map(|_| buf)
    });
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().ok().flatten()?;
                return status.success().then_some(out);
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}
