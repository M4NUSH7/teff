//! The verify stage: a verifier in a fresh context reviews the diff and returns typed findings.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use crate::agent::{Agent, AgentSpec};
use crate::engine::Turn;
use crate::git::Git;
use crate::protocol::{Event, Role};
use crate::tool::{AgentInfo, Tool};

use super::cites::{self, Cite};
use super::types::{Finding, KernelState, Milestone, PauseReason, Severity, VerifyOutcome};

/// The verifier's answer after parsing: kept findings and what was left out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub approved: bool,
    pub findings: Vec<Finding>,
    /// Findings without a file, a line or a claim.
    pub dropped: usize,
    /// Findings already shown in an earlier round.
    pub repeats: usize,
}

/// What proves a finding wrong: a command result or a quoted line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rejection {
    Command { command: String, exit_code: i32, sha256: String },
    Quote { file: String, line: u32, text: String },
}

/// One recorded rejection: the finding key and its proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected {
    pub key: String,
    pub why: Rejection,
}

/// The file `<root>/.teff/plans/<session>.verify.json`: keys already shown, hunks already reviewed, open findings and rejections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sidecar {
    pub seen: Vec<String>,
    pub hunks: Vec<String>,
    pub open: Vec<Finding>,
    pub rejected: Vec<Rejected>,
}

fn sidecar_path(root: &Path, session: &str) -> Result<PathBuf, String> {
    if session.is_empty() || session.contains(['/', '\\']) || session.contains("..") {
        return Err(format!("bad session id `{session}`"));
    }
    Ok(root.join(".teff").join("plans").join(format!("{session}.verify.json")))
}

fn untracked_path(root: &Path, session: &str) -> Result<PathBuf, String> {
    let sidecar = sidecar_path(root, session)?;
    Ok(sidecar.with_file_name(format!("{session}.untracked.json")))
}

/// Saves the paths that were untracked when the milestone began, as a JSON array beside the sidecar.
pub fn save_untracked(root: &Path, session: &str, paths: &[String]) -> Result<(), String> {
    let path = untracked_path(root, session)?;
    let dir = root.join(".teff").join("plans");
    let temp = dir.join(format!("{session}.untracked.json.tmp"));
    std::fs::create_dir_all(&dir)
        .and_then(|()| std::fs::write(&temp, json!(paths).to_string()))
        .and_then(|()| std::fs::rename(&temp, &path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            format!("write {}: {e}", path.display())
        })
}

/// The saved list, or `None` when there is none or it cannot be read (an older session).
pub fn load_untracked(root: &Path, session: &str) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(untracked_path(root, session).ok()?).ok()?;
    let value: Value = serde_json::from_str(&text).ok()?;
    Some(value.as_array()?.iter().filter_map(Value::as_str).map(str::to_string).collect())
}

fn finding_value(finding: &Finding) -> Value {
    json!({
        "severity": finding.severity.as_str(),
        "file": finding.file,
        "line": finding.line,
        "claim": finding.claim,
        "evidence": finding.evidence,
    })
}

fn finding_from(value: &Value) -> Option<Finding> {
    let object = value.as_object()?;
    Some(Finding {
        severity: Severity::parse(object.get("severity")?.as_str()?)?,
        file: object.get("file")?.as_str()?.to_string(),
        line: u32::try_from(object.get("line")?.as_u64()?).ok()?,
        claim: object.get("claim")?.as_str()?.to_string(),
        evidence: object.get("evidence").and_then(Value::as_str).unwrap_or_default().to_string(),
    })
}

fn rejection_value(why: &Rejection) -> Value {
    match why {
        Rejection::Command { command, exit_code, sha256 } => {
            json!({"kind": "command", "command": command, "exit_code": exit_code, "sha256": sha256})
        }
        Rejection::Quote { file, line, text } => {
            json!({"kind": "quote", "file": file, "line": line, "text": text})
        }
    }
}

fn rejection_from(value: &Value) -> Option<Rejection> {
    let object = value.as_object()?;
    match object.get("kind")?.as_str()? {
        "command" => Some(Rejection::Command {
            command: object.get("command")?.as_str()?.to_string(),
            exit_code: i32::try_from(object.get("exit_code")?.as_i64()?).ok()?,
            sha256: object.get("sha256")?.as_str()?.to_string(),
        }),
        "quote" => Some(Rejection::Quote {
            file: object.get("file")?.as_str()?.to_string(),
            line: u32::try_from(object.get("line")?.as_u64()?).ok()?,
            text: object.get("text")?.as_str()?.to_string(),
        }),
        _ => None,
    }
}

fn sidecar_value(side: &Sidecar) -> Value {
    json!({
        "seen": side.seen,
        "hunks": side.hunks,
        "open": side.open.iter().map(finding_value).collect::<Vec<Value>>(),
        "rejected": side.rejected.iter().map(|r| json!({"key": r.key, "why": rejection_value(&r.why)})).collect::<Vec<Value>>(),
    })
}

fn strings(object: &serde_json::Map<String, Value>, key: &str) -> Vec<String> {
    object
        .get(key)
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

impl Sidecar {
    /// The sidecar of the session; a missing file is an empty one.
    pub fn load(root: &Path, session: &str) -> Result<Sidecar, String> {
        let path = sidecar_path(root, session)?;
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Sidecar::default()),
            Err(e) => return Err(format!("read {}: {e}", path.display())),
        };
        let value: Value = serde_json::from_str(&text).map_err(|e| format!("read {}: {e}", path.display()))?;
        let object = value.as_object().ok_or_else(|| format!("read {}: not a JSON object", path.display()))?;
        Ok(Sidecar {
            seen: strings(object, "seen"),
            hunks: strings(object, "hunks"),
            open: object
                .get("open")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(finding_from).collect())
                .unwrap_or_default(),
            rejected: object
                .get("rejected")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|item| {
                            let object = item.as_object()?;
                            let key = object.get("key")?.as_str()?.to_string();
                            Some(Rejected { key, why: rejection_from(object.get("why")?)? })
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    /// Writes the sidecar next to the plan file.
    pub fn save(&self, root: &Path, session: &str) -> Result<(), String> {
        let path = sidecar_path(root, session)?;
        let dir = root.join(".teff").join("plans");
        let temp = dir.join(format!("{session}.verify.json.tmp"));
        std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&temp, sidecar_value(self).to_string()))
            .and_then(|()| std::fs::rename(&temp, &path))
            .map_err(|e| {
                let _ = std::fs::remove_file(&temp);
                format!("write {}: {e}", path.display())
            })
    }

    /// Removes the findings whose key is already in `seen` (counted in `repeats`) and adds the new keys.
    pub fn filter(&mut self, mut reply: Reply) -> Reply {
        let mut kept = Vec::new();
        for finding in reply.findings.drain(..) {
            let key = finding_key(&finding.file, &finding.claim);
            if self.seen.contains(&key) {
                reply.repeats += 1;
            } else {
                self.seen.push(key);
                kept.push(finding);
            }
        }
        reply.findings = kept;
        reply
    }
}

// A fenced reply unwrapped.
fn unwrap_fence(text: &str) -> &str {
    let t = text.trim();
    let Some(rest) = t.strip_prefix("```") else { return t };
    let body = rest.split_once('\n').map_or("", |(_, body)| body);
    body.trim_end().strip_suffix("```").unwrap_or(body).trim()
}

// [SOT:kernel:verify] Reads the verifier JSON; a bad finding is dropped and counted, a bad reply is an `Err`.
pub fn parse_reply(text: &str) -> Result<Reply, String> {
    let value: Value = serde_json::from_str(unwrap_fence(text)).map_err(|e| format!("not a JSON object: {e}"))?;
    let object = value.as_object().ok_or("not a JSON object")?;
    let approved = object.get("approved").and_then(Value::as_bool).ok_or("no `approved`")?;
    let mut findings = Vec::new();
    let mut dropped = 0;
    if let Some(items) = object.get("findings").and_then(Value::as_array) {
        for item in items {
            let Some(entry) = item.as_object() else { continue };
            let Some(severity) = entry.get("severity").and_then(Value::as_str).and_then(Severity::parse) else {
                continue;
            };
            let file = entry.get("file").and_then(Value::as_str).unwrap_or_default();
            let line = entry.get("line").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
            let claim = entry.get("claim").and_then(Value::as_str).unwrap_or_default();
            if file.is_empty() || line == 0 || claim.is_empty() {
                dropped += 1;
                continue;
            }
            findings.push(Finding {
                severity,
                file: file.to_string(),
                line,
                claim: claim.to_string(),
                evidence: entry.get("evidence").and_then(Value::as_str).unwrap_or_default().to_string(),
            });
        }
    }
    Ok(Reply { approved, findings, dropped, repeats: 0 })
}

// Every file the diff names, on either side of a `diff --git` line.
fn diff_files(diff: &str) -> Vec<String> {
    let mut files = Vec::new();
    for line in diff.lines() {
        let Some(rest) = line.strip_prefix("diff --git a/") else { continue };
        if let Some((from, to)) = rest.split_once(" b/") {
            files.push(from.to_string());
            files.push(to.to_string());
        }
    }
    files
}

/// Drops the findings of `reply` whose file or line does not exist under `root`, unless the diff names the file; returns their `file:line`.
pub fn drop_unfound(root: &Path, reply: &mut Reply, diff: &str) -> Vec<String> {
    let named = diff_files(diff);
    let mut bad = Vec::new();
    reply.findings.retain(|finding| {
        let line = usize::try_from(finding.line).ok();
        match cites::check(root, &finding.file, line) {
            Cite::Ok => return true,
            Cite::NoFile if named.contains(&finding.file) => return true,
            _ => {}
        }
        bad.push(format!("{}:{}", finding.file, finding.line));
        false
    });
    reply.dropped += bad.len();
    bad
}

// [SOT:kernel:finding-key] SHA-256 hex of the file, a newline and the claim lowercased with whitespace collapsed.
pub fn finding_key(file: &str, claim: &str) -> String {
    let claim = claim.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
    teff_store::evidence::output_sha256(format!("{file}\n{claim}").as_bytes())
}

/// The hunks of `diff` whose hash is not in `previous`, and the hashes of every hunk of `diff`.
pub fn hunks_to_review(diff: &str, previous: &[String]) -> (Vec<String>, Vec<String>) {
    let mut hunks: Vec<String> = Vec::new();
    let mut header = String::new();
    let mut current: Option<String> = None;
    for line in diff.lines() {
        if line.starts_with("diff --git") {
            if let Some(hunk) = current.take() {
                hunks.push(hunk);
            }
            header.clear();
            header.push_str(line);
            header.push('\n');
        } else if line.starts_with("@@") {
            if let Some(hunk) = current.take() {
                hunks.push(hunk);
            }
            let mut hunk = header.clone();
            hunk.push_str(line);
            hunk.push('\n');
            current = Some(hunk);
        } else if let Some(hunk) = current.as_mut() {
            hunk.push_str(line);
            hunk.push('\n');
        } else {
            header.push_str(line);
            header.push('\n');
        }
    }
    if let Some(hunk) = current {
        hunks.push(hunk);
    }
    let hashes: Vec<String> = hunks.iter().map(|hunk| teff_store::evidence::output_sha256(hunk.as_bytes())).collect();
    let fresh = hunks
        .into_iter()
        .zip(hashes.iter())
        .filter(|(_, hash)| !previous.contains(hash))
        .map(|(hunk, _)| hunk)
        .collect();
    (fresh, hashes)
}

/// Per-file evidence size, the cap of one new file in the reviewed text.
const FILE_CAP: usize = 64 * 1024;

/// A new file as a diff that adds every line; cut at 64 KiB with a `(truncated)` line.
fn added_file_diff(root: &Path, path: &str) -> Option<String> {
    let bytes = std::fs::read(root.join(path)).ok()?;
    let cut = bytes.len() > FILE_CAP;
    let mut text = String::from_utf8_lossy(&bytes[..bytes.len().min(FILE_CAP)]).into_owned();
    if cut {
        text = text.trim_end_matches('\u{FFFD}').to_string();
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut out = format!("diff --git a/{path} b/{path}\nnew file mode 100644\n--- /dev/null\n+++ b/{path}\n@@ -0,0 +1,{} @@\n", lines.len());
    for line in lines {
        out.push('+');
        out.push_str(line);
        out.push('\n');
    }
    if cut {
        out.push_str("(truncated)\n");
    }
    Some(out)
}

/// The file of each hunk of `hunks`, from its `diff --git a/<file> b/<file>` line.
fn hunk_files(hunks: &[String]) -> Vec<String> {
    hunks
        .iter()
        .filter_map(|hunk| hunk.lines().next()?.strip_prefix("diff --git a/")?.split(" b/").next().map(str::to_string))
        .collect()
}

// [SOT:kernel:verify] One review round: the diff since `base` goes to a verifier with no write tool; a fourth round is a pause.
pub async fn run(t: &mut Turn<'_>, st: &mut KernelState, milestone: &Milestone, base: &str, evidence_text: &str) -> VerifyOutcome {
    let session = t.session().0.clone();
    let root = t.shared().root.clone();
    let mut side = Sidecar::load(&root, &session).unwrap_or_default();
    let max = t.settings().workflow.kernel.verify_rounds;
    if st.verify_round >= max && side.open.iter().any(|finding| finding.severity != Severity::Minor) {
        return VerifyOutcome::Pause { reason: PauseReason::VerifyRounds, open: side.open };
    }
    let project = teff_store::ProjectRef { id: String::new(), name: String::new(), root: root.clone(), is_git: true };
    let mut diff = String::new();
    let mut listed: Option<Vec<String>> = None;
    if let Some(git) = Git::open(&root, &project) {
        diff = match git.diff_since(base).await {
            Ok(diff) => diff,
            Err(e) => {
                let text = format!("verify: git diff failed: {e}");
                let _ = t.io().emit(Event::StatusNote { key: "verify".into(), text }).await;
                return VerifyOutcome::Pause { reason: PauseReason::Failure, open: std::mem::take(&mut side.open) };
            }
        };
        let before = load_untracked(&root, &session).unwrap_or_default();
        let changed = match git.changed_since(base).await {
            Ok(changed) => changed,
            Err(e) => {
                let text = format!("verify: git status failed: {e}");
                let _ = t.io().emit(Event::StatusNote { key: "verify".into(), text }).await;
                return VerifyOutcome::Pause { reason: PauseReason::Failure, open: std::mem::take(&mut side.open) };
            }
        };
        listed = Some(changed.iter().map(|(_, path)| path.clone()).collect());
        for (status, path) in changed {
            let shown = diff.contains(&format!("+++ b/{path}"));
            if status != 'A' || shown || before.contains(&path) || path.starts_with(".teff/") {
                continue;
            }
            if let Some(added) = added_file_diff(&root, &path) {
                diff.push_str(&added);
            }
        }
    }
    st.next_verify_round();
    let (fresh, hashes) = hunks_to_review(&diff, &side.hunks);
    if !side.hunks.is_empty() {
        let changed = hunk_files(&fresh);
        let (gone, keep): (Vec<Finding>, Vec<Finding>) = side
            .open
            .drain(..)
            .partition(|finding| changed.contains(&finding.file) || listed.as_ref().is_some_and(|paths| !paths.contains(&finding.file)));
        for finding in gone {
            let key = finding_key(&finding.file, &finding.claim);
            side.seen.retain(|seen| *seen != key);
        }
        side.open = keep;
    }
    if !fresh.is_empty() {
        let mut brief = format!("Verify milestone {}: {}\nGoal: {}\n", milestone.id, milestone.title, milestone.goal);
        if !milestone.write_set.is_empty() {
            brief.push_str(&format!("May change only: {}\n", milestone.write_set.join(", ")));
        }
        if !milestone.commands.is_empty() {
            brief.push_str(&format!("Accepted by: {}\n", milestone.commands.join("; ")));
        }
        brief.push_str("\nCheck evidence:\n");
        brief.push_str(evidence_text.trim_end());
        brief.push_str("\n\nReview only these hunks:\n");
        for hunk in &fresh {
            brief.push('\n');
            brief.push_str(hunk);
        }
        brief.push_str(
            "\nReply with JSON only: {\"approved\": true or false, \"findings\": [\
             {\"severity\": \"blocker\" or \"major\" or \"minor\", \"file\": \"path\", \"line\": 1, \
             \"claim\": \"what is wrong\", \"evidence\": \"why it is wrong\"}]}. \
             Every finding needs a file, a line above 0 and a claim.\n",
        );
        let mut asked = brief.clone();
        let mut asked_again = false;
        let (outcome, reply, approved, all_dropped) = loop {
            let info = AgentInfo { role: Role::Reviewer, depth: 1, writes: false, mcp: Vec::new(), skills: None };
            let shared = t.shared().clone();
            let (tools, _) = shared.tools_for(&info);
            let tools: Vec<Arc<dyn Tool>> = tools.into_iter().filter(|tool| tool.def().read_only).collect();
            let spec = AgentSpec { role: Role::Reviewer, info, session: t.session().clone(), agent: None, write_set: None };
            let prefix = t.agent().context().prefix().clone();
            let mut agent = Agent::new(spec, prefix, tools, shared.clone());
            if let Some(key) = shared.models.current(Role::Implementor) {
                agent.avoid_model(key);
            }
            agent.continue_seq_from(t.agent());
            let ran = agent.run(asked.clone(), t.io()).await;
            t.agent().continue_seq_from(&agent);
            let Ok(outcome) = ran else {
                return VerifyOutcome::Pause { reason: PauseReason::Failure, open: std::mem::take(&mut side.open) };
            };
            let Ok(mut reply) = parse_reply(&outcome.text) else {
                return VerifyOutcome::Pause { reason: PauseReason::Failure, open: std::mem::take(&mut side.open) };
            };
            let parsed_dropped = reply.dropped;
            let all_dropped = parsed_dropped > 0 && reply.findings.is_empty();
            let mut approved = reply.approved;
            let bad = drop_unfound(&root, &mut reply, &diff);
            if parsed_dropped > 0 {
                let text = format!("{parsed_dropped} finding(s) dropped: no file, line or claim");
                let _ = t.io().emit(Event::StatusNote { key: "verify".into(), text }).await;
            }
            if !bad.is_empty() {
                let text = format!("{} finding(s) dropped: {} not found", bad.len(), bad.join(", "));
                let _ = t.io().emit(Event::StatusNote { key: "verify".into(), text }).await;
            }
            let only_unfound = !bad.is_empty() && parsed_dropped == 0 && reply.findings.is_empty() && !approved && !outcome.cancelled;
            if only_unfound && !asked_again {
                asked_again = true;
                asked = format!(
                    "{brief}\nYour last answer named places that do not exist: {}. Check the files and answer again, citing only lines you have read.\n",
                    bad.join(", ")
                );
                continue;
            }
            if only_unfound {
                approved = true;
                let text = "verify: approved with a note: every finding named a place that was not found".to_string();
                let _ = t.io().emit(Event::StatusNote { key: "verify".into(), text }).await;
            }
            break (outcome, reply, approved, all_dropped);
        };
        let reply = side.filter(reply);
        if !outcome.cancelled {
            side.open.extend(reply.findings);
        }
        let blocking = side.open.iter().any(|finding| finding.severity != Severity::Minor);
        if all_dropped || (!approved && !blocking) {
            let text = "the verifier did not approve and gave no usable finding".to_string();
            let _ = t.io().emit(Event::StatusNote { key: "verify".into(), text }).await;
            let _ = side.save(&root, &session);
            return VerifyOutcome::Pause { reason: PauseReason::Failure, open: std::mem::take(&mut side.open) };
        }
    }
    side.hunks = hashes;
    let open = std::mem::take(&mut side.open);
    let (minor, blocking): (Vec<Finding>, Vec<Finding>) = open.into_iter().partition(|finding| finding.severity == Severity::Minor);
    side.open = blocking.clone();
    let _ = side.save(&root, &session);
    if blocking.is_empty() {
        VerifyOutcome::Approved { minor }
    } else {
        VerifyOutcome::Findings(blocking)
    }
}

/// Records a rejection and removes `finding` from `open`; a rejection without evidence is an `Err`.
pub fn reject(root: &Path, session: &str, open: &mut Vec<Finding>, finding: &Finding, why: Rejection) -> Result<(), String> {
    let has_evidence = match &why {
        Rejection::Command { command, .. } => !command.trim().is_empty(),
        Rejection::Quote { text, .. } => !text.trim().is_empty(),
    };
    if !has_evidence {
        return Err("rejection needs evidence".to_string());
    }
    let mut side = Sidecar::load(root, session)?;
    let key = finding_key(&finding.file, &finding.claim);
    side.rejected.push(Rejected { key: key.clone(), why });
    side.save(root, session)?;
    open.retain(|item| finding_key(&item.file, &item.claim) != key);
    Ok(())
}
