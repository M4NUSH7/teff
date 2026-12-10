use std::path::Path;

use rusqlite::OptionalExtension;

use super::super::{Keys, RecallIndex, RecallKind, RecallRow};
use crate::memory::Result;
use crate::memory::dig::git_output;
use crate::memory::store::{Trust, VerifyState};

pub(crate) const HISTORY_FORMAT: &str = "--format=%x1e%H%x00%ct%x00%s";

pub(crate) struct Commit {
    pub sha: String,
    pub at: i64,
    pub subject: String,
    pub paths: Vec<String>,
}

pub(crate) fn parse_history(output: &str) -> Vec<Commit> {
    output
        .split('\u{1e}')
        .filter_map(|record| {
            let mut fields = record.splitn(4, '\0');
            let sha = fields.next()?;
            if !matches!(sha.len(), 40 | 64) || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            let at = fields.next()?.parse::<i64>().ok()?.checked_mul(1000)?;
            let subject = fields.next()?.to_string();
            let paths = fields
                .next()
                .unwrap_or_default()
                .trim_start_matches('\n')
                .split('\0')
                .filter(|p| !p.is_empty())
                .map(str::to_string)
                .collect();
            Some(Commit {
                sha: sha.into(),
                at,
                subject,
                paths,
            })
        })
        .collect()
}

pub(super) fn index(index: &RecallIndex, root: &Path, full: bool) -> Result<usize> {
    if !root.join(".git").exists() {
        return Ok(0);
    }
    let head = match git_output(root, &["rev-parse", "--verify", "HEAD"]) {
        Ok(head) => head.trim().to_string(),
        Err(error) if error.to_string().contains("Needed a single revision") => return Ok(0),
        Err(error) => return Err(error),
    };
    index.db.flush()?;
    let previous: Option<String> = index.db.read(|c| {
        Ok(c.query_row(
            "SELECT source FROM recall_meta WHERE source GLOB 'git:*' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?)
    })?;
    let range = previous
        .as_deref()
        .and_then(|s| s.strip_prefix("git:"))
        .filter(|_| !full)
        .map_or_else(|| "HEAD".into(), |sha| format!("{sha}..HEAD"));
    let read = |range: &str| {
        git_output(
            root,
            &[
                "log",
                "--no-ext-diff",
                "--no-textconv",
                HISTORY_FORMAT,
                "--name-only",
                "-z",
                range,
            ],
        )
    };
    let output = match read(&range) {
        Ok(output) => output,
        Err(_) if range != "HEAD" => read("HEAD")?,
        Err(error) => return Err(error),
    };
    let commits = parse_history(&output);
    for commit in &commits {
        let id = format!("commit:{}", &commit.sha[..8]);
        index.upsert(&RecallRow {
            id,
            kind: RecallKind::Commit,
            at: commit.at,
            line: commit.subject.chars().take(200).collect(),
            body: String::new(),
            keys: Keys {
                path: commit.paths.join(" "),
                meta: format!("{} commit {}", super::date_keys(commit.at), commit.sha),
                ..Keys::default()
            },
            trust: Trust::Harness,
            verify: VerifyState::Unchecked,
            source_ref: format!("commit:{}", commit.sha),
            valid_from: Some(commit.at),
            valid_to: None,
        })?;
    }
    enrich(index)?;
    index.db.write(move |tx| {
        tx.execute("DELETE FROM recall_meta WHERE source GLOB 'git:*'", [])?;
        tx.execute(
            "INSERT INTO recall_meta (source, watermark) VALUES (?1, 0)",
            [format!("git:{head}")],
        )?;
        Ok(())
    })?;
    Ok(commits.len())
}

fn enrich(index: &RecallIndex) -> Result<()> {
    index.db.flush()?;
    let enriched: Vec<RecallRow> = index.db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT r.id, r.at, r.line, r.body, r.keys_path, r.keys_symbol, r.keys_tag, r.keys_meta,
                    r.valid_from, r.valid_to, r.trust, r.verify, c.sha,
                    coalesce(' run:' || c.run_id, '') || coalesce(' agent:' || c.session_id, '')
                    || coalesce(' role:' || s.role, '') || coalesce(' branch:' || c.branch, '')
             FROM commits c JOIN recall_rows r ON r.id = 'commit:' || substr(c.sha, 1, 8)
             LEFT JOIN sessions s ON s.id = c.session_id")?;
        Ok(stmt
            .query_map([], |r| {
                let meta: String = r.get(7)?;
                let mut meta = meta
                    .split_whitespace()
                    .filter(|token| {
                        !["run:", "agent:", "role:", "branch:"]
                            .iter()
                            .any(|prefix| token.starts_with(prefix))
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                meta.push_str(&r.get::<_, String>(13)?);
                Ok(RecallRow {
                    id: r.get(0)?,
                    kind: RecallKind::Commit,
                    at: r.get(1)?,
                    line: r.get(2)?,
                    body: r.get(3)?,
                    keys: Keys {
                        path: r.get(4)?,
                        symbol: r.get(5)?,
                        tag: r.get(6)?,
                        meta,
                    },
                    valid_from: r.get(8)?,
                    valid_to: r.get(9)?,
                    trust: Trust::parse(&r.get::<_, String>(10)?).unwrap_or_default(),
                    verify: VerifyState::parse(&r.get::<_, String>(11)?).unwrap_or_default(),
                    source_ref: format!("commit:{}", r.get::<_, String>(12)?),
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    })?;
    for row in enriched {
        index.upsert(&row)?;
    }
    Ok(())
}
