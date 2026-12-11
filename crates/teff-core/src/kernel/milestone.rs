//! The work stage of one milestone: a fresh context, the one writer under the kernel lease.

use std::cmp::Reverse;
use std::collections::BTreeSet;

use teff_provider::{Message, Part, StopReason};

use crate::agent::Agent;
use crate::engine::Turn;
use crate::git::Git;

use super::types::{CheckpointRecord, KernelState, Milestone, WorkDone};

/// How many earlier records one brief carries.
const MAX_POINTERS: usize = 8;

// [SOT:kernel:brief] The text a milestone starts from: request, plan, contract, pointers and the last checkpoint.
pub fn brief(request: &str, plan_text: &str, milestone: &Milestone, pointers: &[String], last_checkpoint: Option<&str>) -> String {
    let mut out = String::new();
    out.push_str("# Plan\n");
    out.push_str(plan_text.trim_end());
    out.push_str("\n\nRequest: ");
    out.push_str(request);
    out.push_str("\n\n## This milestone\n");
    out.push_str(&format!("- id: {}\n", milestone.id));
    out.push_str(&format!("- title: {}\n", milestone.title));
    out.push_str(&format!("- goal: {}\n", milestone.goal));
    out.push_str(&format!("- write: {}\n", milestone.write_set.join(", ")));
    for command in &milestone.commands {
        out.push_str(&format!("- check: {command}\n"));
    }
    out.push_str("\n## Earlier work in these paths\n");
    if pointers.is_empty() {
        out.push_str("none\n");
    }
    for pointer in pointers {
        out.push_str("- ");
        out.push_str(pointer);
        out.push('\n');
    }
    out.push_str("\n## Last checkpoint\n");
    out.push_str(last_checkpoint.unwrap_or("none"));
    out.push('\n');
    out
}

/// One line per earlier record whose milestone shares a path with `current`; `records[i].milestone` indexes `milestones`; newest first, at most 8.
pub fn pointers(records: &[CheckpointRecord], milestones: &[Milestone], current: &Milestone) -> Vec<String> {
    let shares = |milestone: &Milestone| milestone.write_set.iter().any(|path| current.write_set.contains(path));
    let mut lines: Vec<(u32, String)> = records
        .iter()
        .filter_map(|record| {
            let milestone = milestones.get(record.milestone as usize)?;
            shares(milestone).then(|| {
                let commit = record.commit.as_deref().unwrap_or("none");
                (record.milestone, format!("{} {commit}: {}", milestone.id, milestone.title))
            })
        })
        .collect();
    lines.sort_by_key(|(index, _)| Reverse(*index));
    lines.into_iter().take(MAX_POINTERS).map(|(_, line)| line).collect()
}

/// Replaces the agent history with the brief; the prefix is not touched.
pub fn start(agent: &mut Agent, brief: &str) {
    agent.context_mut().replace_history(vec![Message::user(brief)]);
}

/// First line of the stored brief row; a rebuild from the log starts at the latest such row and drops this line.
pub const BRIEF_MARK: &str = "<!-- teff:brief -->\n";

/// `start` and one user message row of the session holding the brief, so a rebuild from the log starts there.
pub fn start_in(t: &mut Turn<'_>, brief: &str) -> Result<(), String> {
    let turn = t.number();
    let agent = t.agent();
    agent.push_message(turn, Message::user(format!("{BRIEF_MARK}{brief}"))).map_err(|e| e.to_string())?;
    start(agent, brief);
    Ok(())
}

// [SOT:kernel:work] Runs the writer under the lease; feedback goes into the same context; the lease is released on every exit.
pub async fn work(t: &mut Turn<'_>, st: &mut KernelState, _milestone: &Milestone, feedback: Option<&str>) -> Result<WorkDone, String> {
    st.acquire_lease("writer")?;
    let db = t.db().clone();
    super::lease::record(&db, &st.session, "writer")?;
    st.save(&db)?;
    let root = t.shared().root.clone();
    let git = teff_store::project::discover(&root)
        .ok()
        .and_then(|project| Git::open(&root, &project));
    if feedback.is_none()
        && let Some(git) = &git
        && let Ok(listed) = git.run(&["ls-files", "--others", "--exclude-standard"]).await
    {
        let paths: Vec<String> = listed.lines().map(str::trim).filter(|p| !p.is_empty()).map(str::to_string).collect();
        let _ = super::verify::save_untracked(&root, &t.session().0, &paths);
    }
    let before = match &git {
        Some(git) => git.dirty().await.unwrap_or_default(),
        None => Vec::new(),
    };
    let seen = t.agent().context().history().len();
    let prompt = feedback.unwrap_or("begin").to_string();
    let outcome = {
        let (agent, io) = t.split();
        agent.run(prompt, io).await
    };
    let files_written = match &git {
        Some(git) => {
            let after = git.dirty().await.unwrap_or_default();
            after.iter().filter(|path| !before.contains(*path)).count()
        }
        None => written_from_history(t.agent().context().history().get(seen..).unwrap_or_default()),
    };
    st.release_lease();
    super::lease::clear(&db, &st.session)?;
    // A pause saved during the run is not in `st`; take it so this save keeps it.
    if st.paused.is_none() {
        st.paused = KernelState::load(&db, &st.session)?.and_then(|stored| stored.paused);
    }
    st.save(&db)?;
    let outcome = outcome.map_err(|e| e.to_string())?;
    if matches!(&outcome.stop, StopReason::Other(reason) if reason == "error") {
        return Err("the model failed".to_string());
    }
    Ok(WorkDone { files_written })
}

/// Distinct `path` values of the `write` calls a turn made; used when the project is not a repository.
fn written_from_history(messages: &[Message]) -> usize {
    let mut paths = BTreeSet::new();
    for message in messages {
        for part in &message.parts {
            let Part::ToolCall { name, args, .. } = part else {
                continue;
            };
            if name != "write" {
                continue;
            }
            if let Some(path) = args.get("path").and_then(|value| value.as_str()) {
                paths.insert(path);
            }
        }
    }
    paths.len()
}
