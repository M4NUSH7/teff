//! Typed evidence ids: parse, display and resolve (47-01).

use teff_store::Db;

use super::{MemoryError, Result};
use crate::links::agent;

// [SOT:ids:typed] The typed id kinds the reader accepts.
/// One evidence id of a question's gold list, by form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypedId {
    Mem(String),
    Dec(String),
    Turn { session: String, n: u32 },
    Commit(String),
    Adr(String),
    Learn(u32),
    Run(String),
    Msg(i64),
    Md { path: String, anchor: Option<String> },
    Sym(String),
    Blob(String),
    File(String),
    Src(String),
    Tag(String),
    Agent { name: String, short: String },
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// [SOT:mem:ids] Reads a typed id; `None` for any other text.
pub fn parse(s: &str) -> Option<TypedId> {
    let text = s.trim();
    let (prefix, rest) = text.split_once(':')?;
    if rest.is_empty() {
        return None;
    }
    match prefix {
        "mem" => Some(TypedId::Mem(rest.to_string())),
        "dec" => Some(TypedId::Dec(rest.to_string())),
        "run" => Some(TypedId::Run(rest.to_string())),
        "sym" => Some(TypedId::Sym(rest.to_string())),
        "turn" => {
            let (session, n) = rest.rsplit_once(':')?;
            if session.is_empty() || !digits(n) {
                return None;
            }
            Some(TypedId::Turn { session: session.to_string(), n: n.parse().ok()? })
        }
        "commit" | "c" => {
            if !(7..=64).contains(&rest.len()) || !hex(rest) {
                return None;
            }
            Some(TypedId::Commit(rest.to_string()))
        }
        "b" => {
            if !(4..=64).contains(&rest.len()) || !hex(rest) {
                return None;
            }
            Some(TypedId::Blob(rest.to_string()))
        }
        "f" => Some(TypedId::File(rest.to_string())),
        "src" => Some(TypedId::Src(rest.to_string())),
        "tag" => Some(TypedId::Tag(rest.to_string())),
        "agent" => {
            let (name, short) = rest.rsplit_once(':')?;
            if name.is_empty() || short.len() < 8 || !hex(short) {
                return None;
            }
            Some(TypedId::Agent { name: name.to_string(), short: short.to_string() })
        }
        "adr" => digits(rest).then(|| TypedId::Adr(rest.to_string())),
        "learn" => {
            if !digits(rest) {
                return None;
            }
            rest.parse().ok().map(TypedId::Learn)
        }
        "msg" => {
            if !digits(rest) {
                return None;
            }
            rest.parse().ok().map(TypedId::Msg)
        }
        "md" => {
            let (path, anchor) = match rest.split_once('#') {
                Some((path, anchor)) => (path, Some(anchor.to_string())),
                None => (rest, None),
            };
            if path.is_empty() {
                return None;
            }
            Some(TypedId::Md { path: path.to_string(), anchor })
        }
        _ => None,
    }
}

/// `mem:YYYYMMDD-LAST6`: the UTC date of creation and the last six characters of the stored id.
pub fn mem_display(id: &str, created_at_ms: i64) -> String {
    let day = chrono::DateTime::from_timestamp_millis(created_at_ms)
        .map(|date| date.format("%Y%m%d").to_string())
        .unwrap_or_default();
    let count = id.chars().count();
    let tail: String = id.chars().skip(count.saturating_sub(6)).collect();
    format!("mem:{day}-{tail}")
}

fn exists(db: &Db, sql: &str, arg: &str) -> Result<bool> {
    let arg = arg.to_string();
    Ok(db.read(move |c| Ok(c.query_row(sql, [&arg], |r| r.get::<_, i64>(0))? > 0))?)
}

fn lookup(db: &Db, sql: &str, arg: &str) -> Result<Vec<String>> {
    let arg = arg.to_string();
    Ok(db.read(move |c| {
        let mut stmt = c.prepare(sql)?;
        let rows = stmt.query_map([&arg], |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    })?)
}

fn single(mut ids: Vec<String>) -> Option<String> {
    if ids.len() == 1 { ids.pop() } else { None }
}

/// The `YYYYMMDD` day and 6-character suffix of a `mem:` display form.
fn display_form(raw: &str) -> Option<(&str, &str)> {
    let (day, suffix) = raw.split_once('-')?;
    (day.len() == 8 && digits(day) && suffix.len() == 6).then_some((day, suffix))
}

fn recall_id(db: &Db, id: &str) -> Result<Option<String>> {
    Ok(exists(db, "SELECT count(*) FROM recall_rows WHERE id = ?1", id)?.then(|| id.to_string()))
}

fn resolve_mem(db: &Db, raw: &str) -> Result<Option<String>> {
    if exists(db, "SELECT count(*) FROM memories WHERE id = ?1 AND deleted_at IS NULL", raw)? {
        return Ok(Some(format!("mem:{raw}")));
    }
    if let Some((day, suffix)) = display_form(raw) {
        let start = chrono::NaiveDate::parse_from_str(day, "%Y%m%d")
            .ok()
            .and_then(|date| date.and_hms_opt(0, 0, 0))
            .map(|date| date.and_utc().timestamp_millis());
        let Some(start) = start else { return Ok(None) };
        let (suffix, end) = (suffix.to_string(), start + 86_400_000);
        let found: Vec<String> = db.read(move |c| {
            let mut stmt = c.prepare(
                "SELECT id FROM memories WHERE substr(id, -6) = ?1 AND created_at >= ?2 AND created_at < ?3 AND deleted_at IS NULL",
            )?;
            let rows = stmt.query_map(rusqlite::params![suffix, start, end], |r| r.get(0))?;
            Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
        })?;
        return Ok(single(found).map(|id| format!("mem:{id}")));
    }
    if raw.chars().count() == 8 {
        let found = lookup(db, "SELECT id FROM memories WHERE substr(id, -8) = ?1 AND deleted_at IS NULL", raw)?;
        return Ok(single(found).map(|id| format!("mem:{id}")));
    }
    Ok(None)
}

/// The one helper `agent:<name>:<prefix>` names, as its recorded id and its session.
pub(crate) fn helper(db: &Db, name: &str, short: &str) -> Result<Option<(String, String)>> {
    db.flush()?;
    let (wanted, prefix) = (name.to_string(), short.to_string());
    let (sessions, hex) = db.read(move |c| {
        let sessions = agent::matches(c, &wanted, &prefix)?;
        let hex = match sessions.as_slice() {
            [one] => agent::recorded(c, &wanted, one)?,
            _ => None,
        };
        Ok((sessions, hex))
    })?;
    match sessions.as_slice() {
        [] => Ok(None),
        [session] => {
            let hex = hex.unwrap_or_else(|| short.to_string());
            Ok(Some((format!("agent:{name}:{hex}"), session.clone())))
        }
        many => Err(MemoryError::Invalid(agent::names_many(&format!("agent:{name}:{short}"), many.len()))),
    }
}

/// The recorded id of a helper session, or its first 8 characters when none was recorded.
pub(crate) fn recorded_id(db: &Db, name: &str, session: &str) -> Result<String> {
    let (wanted, helper_session) = (name.to_string(), session.to_string());
    let hex = db.read(move |c| Ok(agent::recorded(c, &wanted, &helper_session)?))?;
    let hex = hex.unwrap_or_else(|| session.chars().take(8).collect());
    Ok(format!("agent:{name}:{hex}"))
}

fn resolve_agent(db: &Db, name: &str, short: &str) -> Result<Option<String>> {
    Ok(helper(db, name, short)?.map(|(id, _)| id))
}

fn resolve_commit(db: &Db, sha: &str) -> Result<Option<String>> {
    let sha = sha.to_ascii_lowercase();
    if sha.len() >= 8 {
        let id = format!("commit:{}", &sha[..8]);
        return Ok(exists(db, "SELECT count(*) FROM recall_rows WHERE id = ?1", &id)?.then_some(id));
    }
    let found = lookup(db, "SELECT id FROM recall_rows WHERE id LIKE ?1", &format!("commit:{sha}%"))?;
    Ok(single(found))
}

fn resolve_md(db: &Db, path: &str, anchor: Option<&str>) -> Result<Option<String>> {
    if let Some(anchor) = anchor {
        let id = format!("md:{path}#{anchor}");
        return Ok(exists(db, "SELECT count(*) FROM recall_rows WHERE id = ?1", &id)?.then_some(id));
    }
    let id = format!("md:{path}");
    if exists(db, "SELECT count(*) FROM recall_rows WHERE id = ?1", &id)? {
        return Ok(Some(id));
    }
    // `_` and `%` of a path are text, not wildcards.
    let literal = path.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
    let found = lookup(
        db,
        "SELECT id FROM recall_rows WHERE id LIKE ?1 ESCAPE '\\' ORDER BY id LIMIT 1",
        &format!("md:{literal}#%"),
    )?;
    Ok(found.into_iter().next())
}

/// The id of the row a typed id names, or `None`.
pub fn resolve(db: &Db, id: &str) -> Result<Option<String>> {
    let Some(id) = parse(id) else { return Ok(None) };
    db.flush()?;
    match id {
        TypedId::Mem(raw) => resolve_mem(db, &raw),
        TypedId::Dec(raw) => recall_id(db, &format!("dec:{raw}")),
        TypedId::Turn { session, n } => recall_id(db, &format!("turn:{session}:{n}")),
        TypedId::Commit(sha) => resolve_commit(db, &sha),
        TypedId::Adr(n) => recall_id(db, &format!("adr:{n}")),
        TypedId::Learn(n) => recall_id(db, &format!("learn:{n}")),
        TypedId::Run(path) => recall_id(db, &format!("run:{path}")),
        TypedId::Msg(n) => Ok(exists(db, "SELECT count(*) FROM messages WHERE rowid = ?1", &n.to_string())?
            .then(|| format!("msg:{n}"))),
        TypedId::Md { path, anchor } => resolve_md(db, &path, anchor.as_deref()),
        TypedId::Sym(raw) => Ok(exists(db, "SELECT count(*) FROM cited_symbols WHERE symbol_id = ?1", &raw)?
            .then(|| format!("sym:{raw}"))),
        TypedId::Blob(raw) => recall_id(db, &format!("b:{raw}")),
        TypedId::File(raw) => recall_id(db, &format!("f:{raw}")),
        TypedId::Src(raw) => recall_id(db, &format!("src:{raw}")),
        TypedId::Tag(raw) => recall_id(db, &format!("tag:{raw}")),
        TypedId::Agent { name, short } => resolve_agent(db, &name, &short),
    }
}
