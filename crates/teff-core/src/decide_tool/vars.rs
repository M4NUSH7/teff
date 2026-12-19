//! Checks the model's `decide` input against the open template and builds its card fields.

use std::path::Path;
use std::sync::Arc;

use rusqlite::OptionalExtension;
use serde_json::{Map, Value};
use teff_gate::card::Counter;
use teff_gate::templates::{self, TemplateId, Vars};
use teff_store::Db;

use crate::links::{self, Rec, header};
use crate::memory::{MemoryStore, Staleness, ids};

const CLAIM_CHARS: usize = 300;
const GOAL_CHARS: usize = 300;
const OPTION_CHARS: usize = 80;
const RECORDS_MAX: usize = 6;

/// A checked call ready to render: the open template, its vars and the record ids it names.
pub struct Prepared {
    pub template: TemplateId,
    pub vars: Vars,
    pub records: Vec<String>,
}

// [SOT:judge:decide-refusal] Only an open template and exactly its declared variables reach the card.
pub fn prepare(input: &Value, count: Counter, db: &Arc<Db>, root: &Path) -> Result<Prepared, String> {
    let Some(obj) = input.as_object() else {
        return Err("the input must be an object".into());
    };
    for key in obj.keys() {
        if key != "template" && key != "vars" {
            return Err(format!("unknown field `{key}`"));
        }
    }
    let name = obj.get("template").and_then(Value::as_str).ok_or_else(|| "template must be a string".to_string())?;
    let id = open_id(name)?;
    let Some(vars) = obj.get("vars").and_then(Value::as_object) else {
        return Err("vars must be an object".into());
    };
    let declared: Vec<&str> = templates::template(id).fields.iter().map(|f| f.label).collect();
    for key in vars.keys() {
        if !declared.contains(&key.as_str()) {
            return Err(format!("unknown variable `{key}` for {name}"));
        }
    }
    for want in &declared {
        if !vars.contains_key(*want) {
            return Err(format!("missing variable `{want}` for {name}"));
        }
    }
    let mut records = Vec::new();
    let mut record_lines = Vec::new();
    if let Some(value) = vars.get("records") {
        records = check_records(value, db, root)?;
        for record in &records {
            record_lines.push(record_line(db, root, record));
        }
    }
    let mut built = Vars::new(count).list("records", record_lines);
    match id {
        TemplateId::DecideCheck => {
            let claim = text_var(vars, "claim", CLAIM_CHARS, name)?;
            built = built.set("claim", claim);
        }
        TemplateId::DecideChoice => {
            let goal = text_var(vars, "goal", GOAL_CHARS, name)?;
            let options = options_var(vars, name)?;
            built = built.set("goal", goal).list("options", options);
        }
        _ => return Err(format!("template `{name}` is not open to the model")),
    }
    Ok(Prepared { template: id, vars: built, records })
}

fn open_id(name: &str) -> Result<TemplateId, String> {
    if let Some(id) = templates::open_to_model().into_iter().find(|id| format!("{id:?}") == name) {
        return Ok(id);
    }
    if TemplateId::ALL.into_iter().any(|id| format!("{id:?}") == name) {
        return Err(format!("template `{name}` is not open to the model"));
    }
    Err(format!("unknown template `{name}`"))
}

fn text_var(vars: &Map<String, Value>, key: &str, max: usize, template: &str) -> Result<String, String> {
    let Some(value) = vars.get(key).and_then(Value::as_str) else {
        return Err(format!("variable `{key}` of {template} must be a string"));
    };
    Ok(value.chars().take(max).collect())
}

fn options_var(vars: &Map<String, Value>, template: &str) -> Result<Vec<String>, String> {
    let Some(items) = vars.get("options").and_then(Value::as_array) else {
        return Err(format!("variable `options` of {template} must be a list"));
    };
    if !(2..=4).contains(&items.len()) {
        return Err(format!("options takes 2 to 4 values, got {}", items.len()));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(text) = item.as_str() else {
            return Err(format!("each option of {template} must be a string"));
        };
        out.push(text.chars().take(OPTION_CHARS).collect());
    }
    Ok(out)
}

fn check_records(value: &Value, db: &Arc<Db>, root: &Path) -> Result<Vec<String>, String> {
    let Some(items) = value.as_array() else {
        return Err("records must be a list of ids".into());
    };
    if items.is_empty() || items.len() > RECORDS_MAX {
        return Err(format!("records takes 1 to {RECORDS_MAX} ids, got {}", items.len()));
    }
    let mut out = Vec::new();
    for item in items {
        let Some(raw) = item.as_str() else {
            return Err("records must be a list of ids".into());
        };
        if ids::parse(raw).is_none() {
            return Err(format!("not a record id: {raw}"));
        }
        let found = links::resolve(db, root, raw).map_err(|e| format!("cannot resolve {raw}: {e}"))?;
        match found.as_slice() {
            [one] => out.push(one.clone()),
            [] => return Err(format!("no record found for {raw}")),
            _ => return Err(format!("record id is ambiguous: {raw}")),
        }
    }
    Ok(out)
}

fn record_line(db: &Arc<Db>, root: &Path, id: &str) -> String {
    if let Some(raw) = id.strip_prefix("mem:")
        && let Some(memory) = MemoryStore::new(db.clone()).with_root(root.to_path_buf()).get(raw).ok().flatten()
    {
        let rec = Rec {
            id: id.to_string(),
            kind: "memory".into(),
            at: Some(memory.created_at),
            summary: memory.content.clone(),
            links: Vec::new(),
            stale: memory.staleness == Staleness::Stale,
        };
        return with_text(rec, Some(memory.content));
    }
    if let Some((kind, at, line, body)) = stored(db, id) {
        let text = if body.trim().is_empty() { line.clone() } else { body };
        let rec = Rec { id: id.to_string(), kind, at: Some(at), summary: line, links: Vec::new(), stale: false };
        return with_text(rec, Some(text));
    }
    let kind = if id.starts_with("src:") { "source".to_string() } else { "record".to_string() };
    header(&Rec { id: id.to_string(), kind, ..Rec::default() })
}

fn with_text(rec: Rec, text: Option<String>) -> String {
    let head = header(&rec);
    match text.filter(|t| !t.trim().is_empty()) {
        Some(text) => format!("{head}\n{text}"),
        None => head,
    }
}

type StoredRow = (String, i64, String, String);

fn stored(db: &Arc<Db>, id: &str) -> Option<StoredRow> {
    let id = id.to_string();
    db.read(move |c| {
        Ok(c.query_row(
            "SELECT kind, at, line, body FROM recall_rows WHERE id = ?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?)
    })
    .ok()
    .flatten()
}
