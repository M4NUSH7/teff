//! The one `memory` tool the model sees: ask, open and note (47-06a).

use futures_util::future::BoxFuture;
use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use teff_store::Db;

use super::ask::AskRequest;
use super::dedupe::InsertOutcome;
use super::ids;
use super::recall::sources::section_slug;
use super::tagging::tags_by_path;
use super::verify::Verifier;
use super::tools::MemoryTools;
use super::{MemoryStore, MemoryType, NewMemory, Trust};
use crate::facts::{FactKind, Facts};
use crate::links::{self, HeadLink, Origin, Rec};
use crate::protocol::SessionId;
use crate::tool::{Action, ActionError, ActionKind, Tool, ToolCx, ToolDef, ToolOutput};

const DESCRIPTION: &str = "Project memory. ask(question, scope?, since?, exhaustive?) answers from evidence or says no record; open(id, section?) shows one record; note(text) saves one decision with its reason. Example: {\"op\":\"ask\",\"question\":\"why did we drop the local judge?\"}";

/// Which operation an input names, and the field each operation owns.
const FIELDS: [(&str, &str); 7] = [
    ("question", "ask"),
    ("scope", "ask"),
    ("since", "ask"),
    ("exhaustive", "ask"),
    ("id", "open"),
    ("section", "open"),
    ("text", "note"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    Ask,
    Open,
    Note,
}

impl Op {
    fn as_str(self) -> &'static str {
        match self {
            Op::Ask => "ask",
            Op::Open => "open",
            Op::Note => "note",
        }
    }
}

struct Request {
    op: Op,
    question: Option<String>,
    scope: Option<String>,
    since: Option<i64>,
    exhaustive: bool,
    id: Option<String>,
    section: Option<String>,
    text: Option<String>,
}

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "op": {"type": "string", "enum": ["ask", "open", "note"]},
            "question": {"type": "string"},
            "scope": {"type": "string"},
            "since": {"type": "string"},
            "exhaustive": {"type": "boolean"},
            "id": {"type": "string"},
            "section": {"type": "string"},
            "text": {"type": "string"}
        },
        "required": ["op"],
        "additionalProperties": false
    })
}

/// The typed input of one call; every refusal names the next step.
fn parse(input: &Value) -> std::result::Result<Request, String> {
    let Some(object) = input.as_object() else {
        return Err("memory needs op: ask, open or note".into());
    };
    let op = match object.get("op").and_then(Value::as_str) {
        Some("ask") => Op::Ask,
        Some("open") => Op::Open,
        Some("note") => Op::Note,
        _ => return Err("memory needs op: ask, open or note".into()),
    };
    for key in object.keys() {
        if key == "op" {
            continue;
        }
        match FIELDS.iter().find(|f| f.0 == key.as_str()) {
            Some(f) if f.1 == op.as_str() => {}
            Some(f) => return Err(format!("{key} belongs to op {}", f.1)),
            None => return Err(format!("unknown field {key}; memory takes op, question, scope, since, exhaustive, id, section, text")),
        }
    }
    let text_of = |name: &str| {
        object
            .get(name)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    match op {
        Op::Ask => Ok(Request {
            op,
            question: Some(text_of("question").ok_or("memory ask needs a question")?),
            scope: text_of("scope"),
            since: super::tools::date(text_of("since"))?,
            exhaustive: object.get("exhaustive").and_then(Value::as_bool).unwrap_or(false),
            id: None,
            section: None,
            text: None,
        }),
        Op::Open => Ok(Request {
            op,
            question: None,
            scope: None,
            since: None,
            exhaustive: false,
            id: Some(text_of("id").ok_or("memory open needs an id; get ids from ask")?),
            section: text_of("section"),
            text: None,
        }),
        Op::Note => Ok(Request {
            op,
            question: None,
            scope: None,
            since: None,
            exhaustive: false,
            id: None,
            section: None,
            text: Some(text_of("text").ok_or("memory note needs text: the reason for the decision")?),
        }),
    }
}

// [SOT:mem:memory-tool] One tool with the operations ask, open and note.
pub struct MemoryTool {
    def: ToolDef,
    memory: MemoryTools,
}

impl MemoryTool {
    pub fn new(memory: MemoryTools) -> Self {
        MemoryTool {
            def: ToolDef {
                name: "memory".into(),
                description: DESCRIPTION.into(),
                schema: schema(),
                read_only: true,
            },
            memory,
        }
    }
}

impl Tool for MemoryTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        ["id", "question", "text"]
            .into_iter()
            .find_map(|key| input.get(key).and_then(Value::as_str))
            .unwrap_or_default()
            .chars()
            .take(80)
            .collect()
    }

    fn actions(&self, input: &Value, _cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let request = parse(input)?;
        Ok(vec![Action::new(ActionKind::Internal, format!("memory {}", request.op.as_str()))])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let request = match parse(&input) {
                Ok(request) => request,
                Err(message) => return ToolOutput::failed(message),
            };
            let memory = self.memory.clone();
            let session = cx.session.clone();
            let turn = cx.turn;
            let budget = cx.settings.config.context.memory_budget as usize;
            let work = tokio::task::spawn_blocking(move || run(&memory, &session, turn, budget, &request));
            match work.await {
                Ok(Ok(text)) => ToolOutput::ok(text),
                Ok(Err(message)) => ToolOutput::failed(message),
                Err(error) => ToolOutput::failed(error.to_string()),
            }
        })
    }
}

fn run(
    memory: &MemoryTools,
    session: &SessionId,
    turn: u32,
    budget: usize,
    request: &Request,
) -> std::result::Result<String, String> {
    match request.op {
        Op::Ask => ask(memory, session, turn, budget, request),
        Op::Open => open(memory, session, request),
        Op::Note => note(memory, session, turn, request),
    }
}

fn ask(
    memory: &MemoryTools,
    session: &SessionId,
    turn: u32,
    budget: usize,
    request: &Request,
) -> std::result::Result<String, String> {
    let Some(pipeline) = memory.pipeline.clone() else {
        return Err("memory ask is not available in this session".into());
    };
    let ask = AskRequest {
        question: request.question.clone().unwrap_or_default(),
        scope: request.scope.clone(),
        since: request.since,
        exhaustive: request.exhaustive,
    };
    let answer = pipeline.ask(&ask, budget)?;
    if let Some(log) = &memory.log {
        log.record(session, turn, answer.packet.clone());
    }
    Ok(answer.text)
}

fn open(memory: &MemoryTools, session: &SessionId, request: &Request) -> std::result::Result<String, String> {
    let typed = request.id.clone().unwrap_or_default();
    let typed = match short_agent_id(memory, session, &typed)? {
        Some(stable) => stable,
        None => typed,
    };
    let id = match &request.section {
        Some(section) => format!("{typed}#{}", section_slug(section)),
        None => typed.clone(),
    };
    let Some(resolved) = ids::resolve(&memory.db, &id).map_err(|e| e.to_string())? else {
        return Err(format!("no record for {typed}; use ask to find it"));
    };
    if resolved.starts_with("agent:") {
        return agent_card(memory, &resolved);
    }
    let mut out = memory.show(&resolved, false).map_err(|e| e.to_string())?;
    if let Some(raw) = resolved.strip_prefix("mem:") {
        let store = MemoryStore::new(memory.db.clone());
        if let Some(row) = store.get(raw).map_err(|e| e.to_string())? {
            let verifier = Verifier::new(memory.db.clone(), memory.root.clone());
            let state = verifier.cite_state_of(&row);
            out.push_str(&format!("cite: {}\n", state.as_str()));
        }
    }
    Ok(out)
}

/// The stable id of the helper `<name>-<n>` started in the calling session.
fn short_agent_id(
    memory: &MemoryTools,
    session: &SessionId,
    typed: &str,
) -> std::result::Result<Option<String>, String> {
    if typed.contains(':') {
        return Ok(None);
    }
    memory.db.flush().map_err(|e| e.to_string())?;
    let (caller, agent_id) = (session.0.clone(), typed.to_string());
    let found: Option<String> = memory
        .db
        .read(move |c| {
            Ok(c.query_row(
                "SELECT session_id FROM subagent_runs
                 WHERE (parent_session = ?1 OR session_id = ?1) AND agent_id = ?2 ORDER BY rowid DESC LIMIT 1",
                rusqlite::params![caller, agent_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
        })
        .map_err(|e| e.to_string())?;
    let Some(helper_session) = found else { return Ok(None) };
    let name = typed.rsplit_once('-').map_or(typed, |(name, _)| name);
    let hex: String = helper_session.chars().take(8).collect();
    Ok(Some(format!("agent:{name}:{hex}")))
}

/// The card of a helper: its header line, then its return text once it has ended.
fn agent_card(memory: &MemoryTools, id: &str) -> std::result::Result<String, String> {
    let Some(rest) = id.strip_prefix("agent:") else {
        return Err(format!("no record for {id}; use ask to find it"));
    };
    let Some((name, short)) = rest.rsplit_once(':') else {
        return Err(format!("no record for {id}; use ask to find it"));
    };
    let (wanted_name, wanted_short) = (name.to_string(), short.to_string());
    let row: Option<(String, String, Option<i64>, Option<String>)> = memory
        .db
        .read(move |c| {
            let mut stmt = c.prepare("SELECT agent_id, session_id, brief, started_at, ret FROM subagent_runs")?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            })?;
            for row in rows {
                let (agent_id, session, brief, started_at, ret) = row?;
                let label = agent_id.rsplit_once('-').map_or(agent_id.as_str(), |(label, _)| label);
                if label == wanted_name
                    && session.get(..wanted_short.len()).is_some_and(|p| p.eq_ignore_ascii_case(&wanted_short))
                {
                    return Ok(Some((session, brief, started_at, ret)));
                }
            }
            Ok(None)
        })
        .map_err(|e| e.to_string())?;
    let Some((session, brief, started_at, ret)) = row else {
        return Err(format!("no record for {id}; use ask to find it"));
    };
    let summary = brief.lines().next().unwrap_or_default().to_string();
    let turn = format!("turn:{session}:");
    let changes: Vec<String> = memory
        .db
        .read({
            let session = session.clone();
            move |c| {
                let mut stmt = c.prepare("SELECT id FROM changes WHERE session_id = ?1")?;
                let rows = stmt.query_map([&session], |r| r.get::<_, String>(0))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            }
        })
        .map_err(|e| e.to_string())?;
    let inside = |end: &str| end == id || end.starts_with(&turn) || changes.iter().any(|c| c == end);
    let mut heads: Vec<HeadLink> = Vec::new();
    for link in links::of(&memory.db, id).map_err(|e| e.to_string())? {
        let other = match (inside(&link.from), inside(&link.to)) {
            (true, false) => link.to,
            (false, true) => link.from,
            _ => continue,
        };
        let head = HeadLink {
            rel: Some(link.rel),
            id: other,
            inferred: matches!(link.origin, Origin::Inferred(_)),
        };
        if !heads.contains(&head) {
            heads.push(head);
        }
    }
    let rec = Rec {
        id: id.to_string(),
        kind: "agent".to_string(),
        at: started_at,
        summary,
        links: heads,
        stale: false,
    };
    let mut out = links::header(&rec);
    if let Some(text) = ret.filter(|r| !r.is_empty()) {
        out.push('\n');
        out.push_str(&text);
    }
    Ok(out)
}

fn note(
    memory: &MemoryTools,
    session: &SessionId,
    turn: u32,
    request: &Request,
) -> std::result::Result<String, String> {
    let text = request.text.clone().unwrap_or_default();
    let length = text.chars().count();
    if length > 200 {
        return Err(format!("a note is at most 200 characters; this one has {length}: shorten it to the reason alone"));
    }
    let mut paths: Vec<String> = Vec::new();
    for stored in Facts::new(memory.db.clone()).for_turn(session, turn).map_err(|e| e.to_string())? {
        if stored.fact.kind != FactKind::Tool {
            continue;
        }
        for path in stored.fact.paths {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths.truncate(10);
    let mut sources = vec![format!("turn:{}:{turn}", session.0)];
    sources.extend(paths.iter().cloned());
    if let Some(sha) = newest_commit(&memory.db, session)? {
        sources.push(format!("commit:{}", &sha[..sha.len().min(8)]));
    }
    let sot_tags = match &memory.sot {
        Some(sot) => tags_by_path(&sot.snapshot(), &paths),
        None => Vec::new(),
    };
    let mut row = NewMemory::new(&text, MemoryType::Decision).by(super::ledger::Writer::Tool);
    row.why = Some(text);
    row.sources = sources;
    row.sot_tags = sot_tags;
    row.trust = Trust::Model;
    let store = MemoryStore::new(memory.db.clone()).with_root(memory.root.clone());
    let outcome = store.insert_unique(row).map_err(|e| e.to_string())?;
    match outcome {
        InsertOutcome::Created(id) => Ok(format!("noted {}", display(&store, &id)?)),
        InsertOutcome::Duplicate { existing, .. } => {
            Ok(format!("already noted as {}", display(&store, &existing)?))
        }
    }
}

fn display(store: &MemoryStore, id: &str) -> std::result::Result<String, String> {
    Ok(match store.get(id).map_err(|e| e.to_string())? {
        Some(row) => ids::mem_display(&row.id, row.created_at),
        None => id.to_string(),
    })
}

fn newest_commit(db: &Db, session: &SessionId) -> std::result::Result<Option<String>, String> {
    let session = session.0.clone();
    db.read(move |c| {
        Ok(c.query_row(
            "SELECT sha FROM commits WHERE session_id = ?1 ORDER BY at DESC, sha DESC LIMIT 1",
            [&session],
            |r| r.get::<_, String>(0),
        )
        .optional()?)
    })
    .map_err(|e| e.to_string())
}