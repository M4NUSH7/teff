use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use teff_store::ProjectRef;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use crate::exec::ProcessOwner;

#[derive(Debug, thiserror::Error)]
pub enum GitError {
    #[error("git command refused: {0}")]
    Refused(String),
    #[error("git timed out after 60 seconds")]
    Timeout,
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

const NO_REPO: &str = "This folder is not a git repository";
const NO_COMMIT: &str = "This repository has no commit yet";

impl GitError {
    /// The failure in the form `{what}; next: {step}`; a failure of the command itself keeps its own sentence as `what`.
    pub fn trouble(&self) -> String {
        let text = self.to_string();
        let next = match text.as_str() {
            NO_REPO => "run git init here, or open teff in a git repository",
            NO_COMMIT => "make a first commit, then try again",
            _ if matches!(self, GitError::Timeout) => "try again, or run the git command in a terminal",
            _ => "run git status in a terminal to see what git says",
        };
        crate::trouble::build(&text, "", next)
    }
}

/// One plain sentence for a line of git's own words: no `fatal:` and no `error:`.
fn plain(line: &str) -> String {
    let lower = line.to_ascii_lowercase();
    if lower.contains("not a git repository") {
        return NO_REPO.into();
    }
    if ["does not have any commits", "bad revision 'head'", "ambiguous argument 'head'"].iter().any(|n| lower.contains(n)) {
        return NO_COMMIT.into();
    }
    let line = line.trim();
    let line = line.strip_prefix("fatal:").or_else(|| line.strip_prefix("error:")).unwrap_or(line);
    line.trim().to_string()
}

pub fn branch_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '/', '.'])
        && !name.ends_with(['/', '.'])
        && !name.contains(['\\', '~', '^', ':', '?', '*', '['])
        && !name.contains("..")
        && !name.contains("@{")
        && !name.contains("//")
        && name
            .split('/')
            .all(|p| !p.starts_with('.') && !p.ends_with(".lock"))
        && !name.chars().any(|c| c.is_control() || c.is_whitespace())
}

/// The `origin` remote URL of the checkout at `root`, as git reports it (a worktree and a subfolder resolve it).
pub async fn origin_url_of(root: &Path) -> Option<String> {
    crate::ci::detect::git_out(root, &["remote", "get-url", "origin"]).await
}

pub fn relative(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\0', ':'])
        && !path.starts_with(['/', '\\'])
        && path
            .replace('\\', "/")
            .split('/')
            .all(|p| p != ".." && p != ".git")
        && !Path::new(path).components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
}

/// A merge or squash commit message: one bounded line without control characters.
pub fn merge_message(message: &str) -> bool {
    !message.is_empty()
        && message.chars().count() <= 100
        && !message.starts_with('-')
        && !message.chars().any(char::is_control)
}

/// A worktree path argument: one non-empty line that is not an option.
pub fn worktree_path(path: &str) -> bool {
    !path.is_empty() && !path.starts_with('-') && !path.contains(['\0', '\r', '\n'])
}

pub fn allowed(args: &[&str]) -> bool {
    if args.iter().any(|s| {
        s.contains('\0')
            || matches!(
                *s,
                "--force"
                    | "-f"
                    | "--force-with-lease"
                    | "--delete"
                    | "-d"
                    | "-D"
                    | "--amend"
                    | "reset"
                    | "rebase"
                    | "filter-branch"
            )
    }) {
        return false;
    }
    match args {
        ["status", "--porcelain=v1", "-z"]
        | ["status", "--porcelain=v1", "-z", "--untracked-files=all"] => true,
        ["rev-parse", "--abbrev-ref", "HEAD"]
        | ["rev-parse", "--verify", "HEAD"]
        | [
            "rev-parse",
            "--abbrev-ref",
            "--symbolic-full-name",
            "@{upstream}",
        ] => true,
        ["branch", "--list", name]
        | ["switch", "-c", name]
        | ["switch", name]
        | ["push", "-u", "origin", name] => branch_name(name),
        // [SOT:git:wave-shapes] the wave flow's exact shapes (22/03): new branch from a base, no-ff or squash merge, lightweight tag, signed commit
        ["switch", "-c", name, base] => branch_name(name) && branch_name(base),
        ["merge", "--no-ff", "--no-edit", "-m", message, name]
        | ["merge", "-S", "--no-ff", "--no-edit", "-m", message, name] => merge_message(message) && branch_name(name),
        ["merge", "--squash", name] | ["tag", name] | ["switch", "--discard-changes", name] => branch_name(name),
        ["merge", "--abort"] => true,
        // The unit worktree shapes (22/06): add on a new branch from the integration branch, remove, list
        ["worktree", "add", path, "-b", name, base] => worktree_path(path) && branch_name(name) && branch_name(base),
        ["worktree", "remove", path] => worktree_path(path),
        ["worktree", "list", "--porcelain"] => true,
        ["stash", "push", "-u", "-m", message] => !message.contains(['\r', '\n']),
        ["add", "--", files @ ..] => !files.is_empty() && files.iter().all(|p| relative(p)),
        ["commit", "-F", file] | ["commit", "-S", "-F", file] => !file.is_empty() && !file.starts_with('-'),
        ["rev-list", "--count", range] => range
            .strip_suffix("..HEAD")
            .is_some_and(|r| branch_name(r) || r == "@{upstream}"),
        ["log", "-1", format] => matches!(*format, "--format=%B" | "--format=%H" | "--format=%s"),
        [
            "log",
            "--no-ext-diff",
            "--no-textconv",
            "--format=%x1e%H%x00%ct%x00%s",
            "--name-only",
            "-z",
            range,
        ] => *range == "HEAD" || range.strip_suffix("..HEAD").is_some_and(commit_id),
        [
            "log",
            "--no-ext-diff",
            "--no-textconv",
            "-n20",
            "--format=%h %cs %s",
            "--name-only",
            since,
            filter,
            "--",
            paths @ ..,
        ] => {
            since_arg(since)
                && (filter
                    .strip_prefix("--grep=")
                    .or_else(|| filter.strip_prefix("-S"))
                    .or_else(|| filter.strip_prefix("-G"))
                    .is_some_and(one_line)
                    || (*filter == "--follow" && paths.len() == 1))
                && paths.len() <= 1
                && paths.iter().all(|p| relative(p))
        }
        [
            "log",
            "--no-ext-diff",
            "--no-textconv",
            "-n20",
            "--format=%h %cs %s",
            since,
            "-L",
            range,
        ] => since_arg(since) && line_range(range),
        ["blame", "-L", range, "--", path] => bounded_lines(range) && relative(path),
        // [SOT:gate:basediff] read-only shapes the review gate's diff check runs
        ["diff", "--name-only", sha] => (7..=64).contains(&sha.len()) && sha.bytes().all(|b| b.is_ascii_hexdigit()),
        ["ls-files", "--others", "--exclude-standard"] => true,
        // the two read-only shapes the index content-hash lookup runs
        ["ls-files", "-s", "-z"] | ["ls-files", "-m", "-z"] => true,
        // [SOT:git:diff-since] the kernel's diff and name-status against a base commit or branch
        ["diff", "--no-color", "--no-ext-diff", "--unified=3", base] | ["diff", "--name-status", "-z", base] => commit_id(base) || branch_name(base),
        // [SOT:git:history-shapes] the history read, a page at a time, and the commits one head reaches
        ["log", "--no-ext-diff", "--no-textconv", "--raw", "--numstat", "-M", "-z", "--no-abbrev", format, page @ ..] => *format == LOG_FORMAT && history_page(page),
        ["rev-list", tip] => tip_commit(tip),
        // [SOT:git:content-shapes] one path between two commits, and the bytes of one blob
        ["diff", "--no-color", "--no-ext-diff", "--unified=3", old, new, "--", path] => commit_id(old) && commit_id(new) && relative(path),
        ["cat-file", "blob", sha] => sha.len() == 40 && commit_id(sha),
        _ => false,
    }
}

/// One record per commit: marker, id, parents, commit time and subject.
pub const LOG_FORMAT: &str = "--format=%x01%H%x00%P%x00%ct%x00%s";

/// Most commits one history read asks for.
pub const LOG_PAGE: u32 = 200;

fn history_page(page: &[&str]) -> bool {
    let number = |arg: &str, flag: &str| arg.strip_prefix(flag).and_then(|n| n.parse::<u32>().ok());
    let count = |arg: &str| number(arg, "--max-count=").is_some_and(|n| (1..=LOG_PAGE).contains(&n));
    match page {
        [max, range] => count(max) && history_range(range),
        [max, skip, range] => count(max) && number(skip, "--skip=").is_some() && history_range(range),
        _ => false,
    }
}

/// `<tip>` or `<watermark>..<tip>`.
fn history_range(range: &str) -> bool {
    match range.split_once("..") {
        Some((from, tip)) => commit_id(from) && tip_commit(tip),
        None => tip_commit(range),
    }
}

fn tip_commit(value: &str) -> bool {
    value == "HEAD" || commit_id(value)
}

fn one_line(value: &str) -> bool {
    !value.is_empty() && !value.chars().any(char::is_control)
}

fn commit_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn since_arg(value: &str) -> bool {
    value.strip_prefix("--since=").is_some_and(one_line)
}

fn bounded_lines(value: &str) -> bool {
    value.split_once(',').is_some_and(|(start, end)| {
        start
            .parse::<u32>()
            .ok()
            .zip(end.parse::<u32>().ok())
            .is_some_and(|(start, end)| start > 0 && end >= start && end - start < 20)
    })
}

fn line_range(value: &str) -> bool {
    value.rsplit_once(':').is_some_and(|(range, path)| {
        relative(path)
            && (bounded_lines(range)
                || range.strip_prefix(':').is_some_and(|symbol| {
                    one_line(symbol) && symbol.chars().all(|c| c.is_alphanumeric() || c == '_')
                }))
    })
}

fn config_key(key: &str) -> Option<(&str, &str)> {
    let rest = key.strip_prefix("branch.")?;
    let (name, var) = rest.rsplit_once('.')?;
    (branch_name(name) && matches!(var, "teffNeverprune" | "teffOwner")).then_some((name, var))
}

fn config_value(var: &str, value: &str) -> bool {
    match var {
        "teffNeverprune" => value == "true" || (!value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())),
        _ => {
            (1..=80).contains(&value.len())
                && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-'))
        }
    }
}

/// The literal prefix of the default `git.unit_branch` template; `branch -D` reaches only branches under it.
pub const UNIT_BRANCH_PREFIX: &str = "u/";

// [SOT:git:admin-runner] the extra git shapes `Git::run_admin` accepts; `branch -d`, and `branch -D` of one unit branch; never `--delete` or a remote
pub fn allowed_admin(args: &[&str]) -> bool {
    if args.iter().any(|s| s.contains('\0')) {
        return false;
    }
    match args {
        ["config", "--local", "--get-regexp", pattern] => {
            matches!(*pattern, r"^branch\..*\.teffneverprune$" | r"^branch\..*\.teffowner$")
        }
        ["config", "--local", "--unset", key] => config_key(key).is_some(),
        ["config", "--local", key, value] => config_key(key).is_some_and(|(_, var)| config_value(var, value)),
        [
            "for-each-ref",
            "--format=%(refname:short)%09%(objectname:short)%09%(committerdate:unix)%09%(subject)",
            "refs/heads/",
        ] => true,
        ["worktree", "list", "--porcelain"] => true,
        // `prune` removes a failed unit's worktree even when it holds changes
        ["worktree", "remove", "--force", path] => worktree_path(path),
        // A detached worktree of a commit, for the revert run
        ["worktree", "add", "--detach", path, sha] => worktree_path(path) && commit_id(sha),
        ["rev-list", "--left-right", "--count", range] => {
            range.split_once("...").is_some_and(|(a, b)| branch_name(a) && branch_name(b))
        }
        ["branch", "--merged", target, "--format=%(refname:short)"] => branch_name(target),
        ["rev-parse", "--verify", "--quiet", reference] => {
            reference.strip_prefix("refs/heads/").is_some_and(branch_name)
        }
        ["branch", "-d", name] => branch_name(name),
        // A failed unit's discarded branch: unmerged, so `-d` refuses it; only a `u/...` name, never main, an integ branch or a user's own
        ["branch", "-D", name] => branch_name(name) && name.len() > UNIT_BRANCH_PREFIX.len() && name.starts_with(UNIT_BRANCH_PREFIX),
        _ => false,
    }
}

#[derive(Clone)]
pub struct Git {
    root: PathBuf,
    owner: Arc<ProcessOwner>,
}

impl Git {
    pub fn open(root: &Path, project: &ProjectRef) -> Option<Self> {
        project.is_git.then(|| Self {
            root: root.to_path_buf(),
            owner: Arc::new(ProcessOwner::new("git").expect("process owner")),
        })
    }

    pub async fn run(&self, args: &[&str]) -> Result<String, GitError> {
        if !allowed(args) {
            return Err(GitError::Refused(args.join(" ")));
        }
        self.exec(args).await
    }

    /// The admin shapes of `allowed_admin`; `run` keeps refusing them.
    pub async fn run_admin(&self, args: &[&str]) -> Result<String, GitError> {
        if !allowed_admin(args) {
            return Err(GitError::Refused(args.join(" ")));
        }
        self.exec(args).await
    }

    async fn exec(&self, args: &[&str]) -> Result<String, GitError> {
        let mut cmd = Command::new("git");
        cmd.arg("-C")
            .arg(&self.root)
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if args.first() == Some(&"add") {
            cmd.env("GIT_LITERAL_PATHSPECS", "1");
        }
        let mut child = self.owner.spawn(cmd)?;
        let mut stdout = child.child_mut().stdout.take().expect("stdout pipe");
        let mut stderr = child.child_mut().stderr.take().expect("stderr pipe");
        let mut out = Vec::new();
        let mut err = Vec::new();
        let result = tokio::time::timeout(Duration::from_secs(60), async {
            tokio::join!(
                child.wait(),
                stdout.read_to_end(&mut out),
                stderr.read_to_end(&mut err)
            )
        })
        .await;
        match result {
            Err(_) => {
                child.kill_tree().await;
                Err(GitError::Timeout)
            }
            Ok((status, read_out, read_err)) => {
                read_out?;
                read_err?;
                if !status?.success() {
                    let error = String::from_utf8_lossy(&err);
                    let line = error
                        .lines()
                        .find(|l| l.starts_with("error:") || l.starts_with("fatal:") || l.starts_with(" ! "))
                        .or_else(|| error.lines().next())
                        .unwrap_or("git failed");
                    return Err(GitError::Failed(plain(line)));
                }
                Ok(String::from_utf8_lossy(&out).into_owned())
            }
        }
    }

    pub async fn current_branch(&self) -> Result<Option<String>, GitError> {
        let name = self.run(&["rev-parse", "--abbrev-ref", "HEAD"]).await?;
        let name = name.trim();
        Ok((name != "HEAD").then(|| name.to_string()))
    }

    async fn entries(&self) -> Result<Vec<Entry>, GitError> {
        let status = self
            .run(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])
            .await?;
        let mut chunks = status.split('\0').filter(|s| !s.is_empty());
        let mut entries = Vec::new();
        while let Some(row) = chunks.next() {
            if row.len() < 4 || row.as_bytes()[2] != b' ' {
                return Err(GitError::Failed("invalid git status record".into()));
            }
            let staged = !matches!(row.as_bytes()[0], b' ' | b'?');
            entries.push(Entry {
                path: row[3..].into(),
                staged,
                untracked: row.starts_with("??"),
            });
            if (row.as_bytes()[0..2])
                .iter()
                .any(|b| matches!(b, b'R' | b'C'))
            {
                let old = chunks
                    .next()
                    .ok_or_else(|| GitError::Failed("missing rename source".into()))?;
                entries.push(Entry {
                    path: old.into(),
                    staged,
                    untracked: false,
                });
            }
        }
        Ok(entries)
    }

    pub async fn dirty(&self) -> Result<Vec<String>, GitError> {
        let entries = self.entries().await?.into_iter();
        Ok(entries.filter(|e| !self.own_ignore(e)).map(|e| e.path).collect())
    }

    // The untracked `.teff/.gitignore` that opening a session writes is not the user's change.
    fn own_ignore(&self, entry: &Entry) -> bool {
        entry.untracked
            && entry.path == ".teff/.gitignore"
            && std::fs::read(self.root.join(&entry.path)).is_ok_and(|c| c == b"state/\n")
    }

    pub async fn changed(&self, paths: &[String]) -> Result<Vec<String>, GitError> {
        if paths.iter().any(|p| !relative(p)) {
            return Err(GitError::Refused(
                "write set must contain project-relative paths".into(),
            ));
        }
        let mut changed: Vec<_> = self
            .entries()
            .await?
            .into_iter()
            .filter(|e| teff_gate::plan::inside(&e.path, paths))
            .map(|e| e.path)
            .collect();
        changed.sort();
        changed.dedup();
        Ok(changed)
    }

    pub async fn commit(&self, files: &[String], message: &str) -> Result<String, GitError> {
        self.commit_with(files, message, false).await
    }

    /// Like `commit`; `sign` adds `-S` (`git.sign_commits`).
    pub async fn commit_with(&self, files: &[String], message: &str, sign: bool) -> Result<String, GitError> {
        if files.is_empty()
            || files.iter().any(|p| !relative(p))
            || !super::subject::valid(message, &[])
        {
            return Err(GitError::Refused("invalid commit paths or subject".into()));
        }
        if self
            .entries()
            .await?
            .iter()
            .any(|e| e.staged && !teff_gate::plan::inside(&e.path, files))
        {
            return Err(GitError::Refused(
                "unrelated files are already staged".into(),
            ));
        }
        let file = self.message_file(message)?;
        let mut args = vec!["add", "--"];
        args.extend(files.iter().map(String::as_str));
        self.run(&args).await?;
        self.commit_file(&file, sign).await
    }

    /// Commits what is already staged (a squash merge) with `message`.
    pub async fn commit_staged(&self, message: &str, sign: bool) -> Result<String, GitError> {
        if !merge_message(message) {
            return Err(GitError::Refused("invalid commit message".into()));
        }
        let file = self.message_file(message)?;
        self.commit_file(&file, sign).await
    }

    fn message_file(&self, message: &str) -> Result<MessageFile, GitError> {
        let file = MessageFile(
            self.root
                .join(format!(".teff-message-{}", teff_store::new_id())),
        );
        use std::io::Write;
        let mut handle = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file.0)?;
        handle.write_all(message.as_bytes())?;
        handle.write_all(b"\n")?;
        Ok(file)
    }

    async fn commit_file(&self, file: &MessageFile, sign: bool) -> Result<String, GitError> {
        let path = file.0.to_string_lossy();
        if sign {
            self.run(&["commit", "-S", "-F", &path]).await?;
        } else {
            self.run(&["commit", "-F", &path]).await?;
        }
        let sha = self.run(&["rev-parse", "--verify", "HEAD"]).await?;
        Ok(sha.trim().to_string())
    }

    /// The unified diff of the working tree against `base` (a commit id or a branch).
    pub async fn diff_since(&self, base: &str) -> Result<String, GitError> {
        self.run(&["diff", "--no-color", "--no-ext-diff", "--unified=3", base]).await
    }

    /// The files that differ from `base` as `(status letter, path)`; a rename or copy is its new path.
    pub async fn changed_since(&self, base: &str) -> Result<Vec<(char, String)>, GitError> {
        let out = self.run(&["diff", "--name-status", "-z", base]).await?;
        let mut parts = out.split('\0').filter(|s| !s.is_empty());
        let mut changed = Vec::new();
        while let Some(status) = parts.next() {
            let letter = status.chars().next().unwrap_or('?');
            let first = parts.next().ok_or_else(|| GitError::Failed("invalid git name-status record".into()))?;
            let path = if matches!(letter, 'R' | 'C') {
                parts.next().ok_or_else(|| GitError::Failed("missing rename target".into()))?
            } else {
                first
            };
            changed.push((letter, path.to_string()));
        }
        // A file the writer created and never staged is not in the diff: it counts as added.
        let untracked = self.run(&["ls-files", "--others", "--exclude-standard"]).await?;
        for path in untracked.lines().map(str::trim).filter(|p| !p.is_empty()) {
            if !changed.iter().any(|(_, p)| p == path) {
                changed.push(('A', path.to_string()));
            }
        }
        Ok(changed)
    }

    /// The index entries as `<mode> <blob> <stage>\t<path>` records, NUL-separated (`ls-files -s -z`).
    pub async fn ls_files_staged(&self) -> Result<String, GitError> {
        self.run(&["ls-files", "-s", "-z"]).await
    }

    /// The tracked paths whose working copy differs from the index, NUL-separated (`ls-files -m -z`).
    pub async fn ls_files_modified(&self) -> Result<String, GitError> {
        self.run(&["ls-files", "-m", "-z"]).await
    }

    /// A worktree of `sha` at `path` on a detached HEAD; remove it with `worktree remove --force`.
    pub async fn detached_worktree(&self, path: &Path, sha: &str) -> Result<(), GitError> {
        let path = path.to_string_lossy();
        self.run_admin(&["worktree", "add", "--detach", &path, sha]).await.map(|_| ())
    }

    pub async fn push(&self, branch: &str) -> Result<(), GitError> {
        self.run(&["push", "-u", "origin", branch])
            .await
            .map(|_| ())
    }
}

struct Entry {
    path: String,
    staged: bool,
    untracked: bool,
}

struct MessageFile(PathBuf);

impl Drop for MessageFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
