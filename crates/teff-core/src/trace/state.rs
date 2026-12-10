//! The per-turn state row and the prefix fingerprints that make a cache-prefix change visible.

use sha2::{Digest, Sha256};
use teff_store::{Db, now_ms};

use crate::context::Prefix;
use crate::engine::{SessionState, Shared, enum_str};
use crate::git::branch_kind::head_branch;
use crate::protocol::SessionId;
use crate::stats::role_name;

/// One `turn_state` row.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnState {
    pub session: SessionId,
    pub turn: u32,
    pub created_ms: i64,
    pub role: String,
    pub mode: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub output_style: String,
    pub plan_enforce: bool,
    pub git_push: Option<String>,
    pub branch: Option<String>,
    pub context_used: Option<f64>,
    pub prefix_sha: String,
    pub tools_sha: String,
    pub prefix_tokens: u32,
    pub settings_sha: String,
    pub harness: serde_json::Value,
}

// [SOT:turn:prefix-hash] Prefix and tool-schema fingerprints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub prefix_sha: String,
    pub tools_sha: String,
    pub tokens: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Prefix,
    Tools,
    Both,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrefixChange {
    pub turn: u32,
    pub kind: ChangeKind,
}

fn put(hasher: &mut Sha256, text: &str) {
    hasher.update((text.len() as u64).to_le_bytes());
    hasher.update(text.as_bytes());
}

fn hex(hasher: Sha256) -> String {
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

pub fn prefix_fingerprint(prefix: &Prefix) -> Fingerprint {
    let mut blocks = Sha256::new();
    for text in [&prefix.system, &prefix.session, &prefix.project] {
        put(&mut blocks, text);
    }
    let mut tools = Sha256::new();
    for tool in &prefix.tools {
        put(&mut tools, &tool.name);
        put(&mut tools, &tool.description);
        put(&mut tools, &serde_json::to_string(&tool.schema).unwrap_or_default());
    }
    let tokens = prefix.pieces.iter().map(|p| p.tokens).sum::<u64>();
    Fingerprint {
        prefix_sha: hex(blocks),
        tools_sha: hex(tools),
        tokens: u32::try_from(tokens).unwrap_or(u32::MAX),
    }
}

// [SOT:turn:state] Writes the turn's state row through `Db::submit`; never fails the turn.
pub(crate) fn record_turn_state(shared: &Shared, st: &SessionState, turn: u32) {
    let role = st.agent.role();
    let fingerprint = prefix_fingerprint(st.agent.context().prefix());
    let settings = &shared.settings;
    let mut settings_hash = Sha256::new();
    put(&mut settings_hash, &serde_json::to_string(&settings.workflow).unwrap_or_default());
    let row = TurnState {
        session: st.session.clone(),
        turn,
        created_ms: now_ms(),
        role: role_name(role).to_string(),
        mode: shared.mode().as_str().to_string(),
        model: shared.models.current(role).map(|key| key.to_string()),
        effort: shared.models.effort(role).map(|e| e.as_str().to_string()),
        output_style: enum_str(&st.style),
        plan_enforce: settings.config.plan.enforce,
        git_push: Some(settings.workflow.git.push.clone()),
        branch: head_branch(&shared.root),
        context_used: Some(f64::from(st.agent.context_used())),
        prefix_sha: fingerprint.prefix_sha,
        tools_sha: fingerprint.tools_sha,
        prefix_tokens: fingerprint.tokens,
        settings_sha: hex(settings_hash),
        harness: shared.harness.get().overrides(),
    };
    shared.db.submit(move |tx| {
        tx.execute(
            "INSERT OR REPLACE INTO turn_state
               (session_id, turn, created_ms, role, mode, model, effort, output_style,
                plan_enforce, git_push, branch, context_used, prefix_sha, tools_sha,
                prefix_tokens, settings_sha, harness)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            rusqlite::params![
                row.session.0,
                row.turn,
                row.created_ms,
                row.role,
                row.mode,
                row.model,
                row.effort,
                row.output_style,
                row.plan_enforce,
                row.git_push,
                row.branch,
                row.context_used,
                row.prefix_sha,
                row.tools_sha,
                row.prefix_tokens,
                row.settings_sha,
                row.harness.to_string(),
            ],
        )?;
        Ok(())
    });
}

/// The session's rows ordered by turn; an unknown session gives none.
pub fn turn_states(db: &Db, session: &SessionId) -> teff_store::Result<Vec<TurnState>> {
    db.flush()?;
    db.read(|c| {
        let mut stmt = c.prepare(
            "SELECT turn, created_ms, role, mode, model, effort, output_style, plan_enforce,
               git_push, branch, context_used, prefix_sha, tools_sha, prefix_tokens, settings_sha, harness
             FROM turn_state WHERE session_id = ?1 ORDER BY turn",
        )?;
        let rows = stmt
            .query_map([session.0.as_str()], |r| {
                Ok(TurnState {
                    session: session.clone(),
                    turn: r.get(0)?,
                    created_ms: r.get(1)?,
                    role: r.get(2)?,
                    mode: r.get(3)?,
                    model: r.get(4)?,
                    effort: r.get(5)?,
                    output_style: r.get(6)?,
                    plan_enforce: r.get(7)?,
                    git_push: r.get(8)?,
                    branch: r.get(9)?,
                    context_used: r.get(10)?,
                    prefix_sha: r.get(11)?,
                    tools_sha: r.get(12)?,
                    prefix_tokens: r.get(13)?,
                    settings_sha: r.get(14)?,
                    harness: serde_json::from_str(&r.get::<_, String>(15)?).unwrap_or_else(|_| serde_json::json!({})),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })
}

/// Each row compared with the one before it in the slice; the first row never changes.
pub fn prefix_changes(states: &[TurnState]) -> Vec<PrefixChange> {
    states
        .windows(2)
        .filter_map(|pair| {
            let kind = match (
                pair[0].prefix_sha != pair[1].prefix_sha,
                pair[0].tools_sha != pair[1].tools_sha,
            ) {
                (true, true) => ChangeKind::Both,
                (true, false) => ChangeKind::Prefix,
                (false, true) => ChangeKind::Tools,
                (false, false) => return None,
            };
            Some(PrefixChange { turn: pair[1].turn, kind })
        })
        .collect()
}
