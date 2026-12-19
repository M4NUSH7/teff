//! The fact writer's API: mechanical per-turn facts (`turn_facts`) and the three-field
//! summaries the turn compiler writes (`turn_summaries`), plus the message codec.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::Value;
use teff_store::{Db, now_ms};

use crate::protocol::{CallId, SessionId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FactKind {
    Tool,
    Model,
    Hook,
    Turn,
}

impl FactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FactKind::Tool => "tool",
            FactKind::Model => "model",
            FactKind::Hook => "hook",
            FactKind::Turn => "turn",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "tool" => FactKind::Tool,
            "model" => FactKind::Model,
            "hook" => FactKind::Hook,
            "turn" => FactKind::Turn,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fact {
    pub kind: FactKind,
    pub tool: Option<String>,
    pub call: Option<CallId>,
    pub paths: Vec<String>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub tokens_in: Option<u64>,
    pub tokens_out: Option<u64>,
    pub bytes_before: Option<u64>,
    pub bytes_after: Option<u64>,
    pub compression: Option<String>,
    pub detail: Option<Value>,
}

impl Fact {
    pub fn new(kind: FactKind) -> Self {
        Fact {
            kind,
            tool: None,
            call: None,
            paths: Vec::new(),
            exit_code: None,
            error: None,
            tokens_in: None,
            tokens_out: None,
            bytes_before: None,
            bytes_after: None,
            compression: None,
            detail: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StoredFact {
    pub session: SessionId,
    pub turn: u32,
    pub seq: u32,
    pub fact: Fact,
    pub created_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnSummary {
    pub session: SessionId,
    pub turn: u32,
    /// `INFO`, `SUCCESS`, `FAILURE` or `PARTIAL`.
    pub status: String,
    /// At most 200 characters; the database rejects longer text.
    pub summary: String,
    pub sot_tags: Vec<String>,
    pub model: Option<String>,
}

pub struct Facts {
    db: Arc<Db>,
    seqs: Mutex<HashMap<(String, u32), u32>>,
}

impl Facts {
    pub fn new(db: Arc<Db>) -> Self {
        // Writes an earlier writer queued must be visible to the first read of a counter; a failed flush only loses that.
        let _ = db.flush();
        Facts {
            db,
            seqs: Mutex::new(HashMap::new()),
        }
    }

    /// The highest seq stored for this session and turn, 0 when there is none or it cannot be read.
    fn stored_seq(&self, session: &SessionId, turn: u32) -> u32 {
        self.db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT coalesce(MAX(seq), 0) FROM turn_facts WHERE session_id = ?1 AND turn = ?2",
                    (session.0.as_str(), turn),
                    |r| r.get(0),
                )?)
            })
            .unwrap_or(0)
    }

    /// Queues the write; waits for none.
    pub fn record(&self, session: &SessionId, turn: u32, fact: Fact) {
        let seq = {
            let mut seqs = self.seqs.lock().unwrap_or_else(|p| p.into_inner());
            // [SOT:facts:seq-after-resume] A counter starts at the highest stored seq, read on the first use of its turn.
            let n = seqs.entry((session.0.clone(), turn)).or_insert_with(|| self.stored_seq(session, turn));
            *n += 1;
            *n
        };
        let session = session.0.clone();
        let created = now_ms();
        self.db.submit(move |tx| {
            tx.execute(
                "INSERT INTO turn_facts (id, session_id, turn, seq, kind, tool, call_id, paths,
                   exit_code, error, tokens_in, tokens_out, bytes_before, bytes_after,
                   compression, detail, created_at)
                 VALUES (lower(hex(randomblob(16))), ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                   ?11, ?12, ?13, ?14, ?15, ?16)",
                (
                    session,
                    turn,
                    seq,
                    fact.kind.as_str(),
                    fact.tool,
                    fact.call.map(|c| c.0),
                    serde_json::to_string(&fact.paths).unwrap_or_else(|_| "[]".into()),
                    fact.exit_code,
                    fact.error,
                    fact.tokens_in.map(|v| v as i64),
                    fact.tokens_out.map(|v| v as i64),
                    fact.bytes_before.map(|v| v as i64),
                    fact.bytes_after.map(|v| v as i64),
                    fact.compression,
                    fact.detail.map(|d| d.to_string()),
                    created,
                ),
            )?;
            Ok(())
        });
    }

    pub fn for_turn(&self, session: &SessionId, turn: u32) -> teff_store::Result<Vec<StoredFact>> {
        self.query(session, Some(turn))
    }

    pub fn for_session(&self, session: &SessionId) -> teff_store::Result<Vec<StoredFact>> {
        self.query(session, None)
    }

    fn query(&self, session: &SessionId, turn: Option<u32>) -> teff_store::Result<Vec<StoredFact>> {
        // Read your own writes: wait for the queued inserts.
        self.db.flush()?;
        self.db.read(|c| {
            let mut stmt = c.prepare(
                "SELECT turn, seq, kind, tool, call_id, paths, exit_code, error, tokens_in,
                   tokens_out, bytes_before, bytes_after, compression, detail, created_at
                 FROM turn_facts WHERE session_id = ?1 AND (?2 IS NULL OR turn = ?2)
                 ORDER BY turn, seq",
            )?;
            let rows = stmt
                .query_map((session.0.as_str(), turn), |r| {
                    let kind: String = r.get(2)?;
                    let paths: String = r.get(5)?;
                    let detail: Option<String> = r.get(13)?;
                    let call: Option<String> = r.get(4)?;
                    Ok(StoredFact {
                        session: session.clone(),
                        turn: r.get(0)?,
                        seq: r.get(1)?,
                        created_at: r.get(14)?,
                        fact: Fact {
                            kind: FactKind::parse(&kind).unwrap_or(FactKind::Hook),
                            tool: r.get(3)?,
                            call: call.map(CallId),
                            paths: serde_json::from_str(&paths).unwrap_or_default(),
                            exit_code: r.get(6)?,
                            error: r.get(7)?,
                            tokens_in: r.get::<_, Option<i64>>(8)?.map(|v| v as u64),
                            tokens_out: r.get::<_, Option<i64>>(9)?.map(|v| v as u64),
                            bytes_before: r.get::<_, Option<i64>>(10)?.map(|v| v as u64),
                            bytes_after: r.get::<_, Option<i64>>(11)?.map(|v| v as u64),
                            compression: r.get(12)?,
                            detail: detail.and_then(|d| serde_json::from_str(&d).ok()),
                        },
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        })
    }

    /// The turn compiler writes here. A summary over 200 characters is rejected.
    pub fn put_summary(&self, s: &TurnSummary) -> teff_store::Result<()> {
        let s = s.clone();
        self.db.write(move |tx| {
            tx.execute(
                "INSERT OR REPLACE INTO turn_summaries
                   (session_id, turn, status, summary, sot_tags, model, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                (
                    s.session.0,
                    s.turn,
                    s.status,
                    s.summary,
                    serde_json::to_string(&s.sot_tags).unwrap_or_else(|_| "[]".into()),
                    s.model,
                    now_ms(),
                ),
            )?;
            Ok(())
        })
    }

    pub fn summary(
        &self,
        session: &SessionId,
        turn: u32,
    ) -> teff_store::Result<Option<TurnSummary>> {
        self.db.flush()?;
        self.db.read(|c| {
            let mut stmt = c.prepare(
                "SELECT status, summary, sot_tags, model FROM turn_summaries
                 WHERE session_id = ?1 AND turn = ?2",
            )?;
            let mut rows = stmt.query((session.0.as_str(), turn))?;
            let Some(r) = rows.next()? else {
                return Ok(None);
            };
            let tags: String = r.get(2)?;
            Ok(Some(TurnSummary {
                session: session.clone(),
                turn,
                status: r.get(0)?,
                summary: r.get(1)?,
                sot_tags: serde_json::from_str(&tags).unwrap_or_default(),
                model: r.get(3)?,
            }))
        })
    }
}

/// History to and from `messages.blocks` JSON, for resume and export.
pub mod codec {
    use serde_json::{Value, json};
    use teff_provider::{Image, ImageType, Opaque, Part, WireFormat};
    use std::path::Path;

    /// `[{"t":"text","v"}, {"t":"call","id","name","args"}, {"t":"result","id","content","err"},
    /// {"t":"thinking","text","opaque":{"format","raw"}}]`.
    pub fn to_blocks(parts: &[Part]) -> String {
        let blocks: Vec<Value> = parts
            .iter()
            .map(|p| match p {
                Part::Text(v) => json!({"t": "text", "v": v}),
                Part::Image(image) => json!({"type": "image", "kind": image.kind,
                    "sha256": image.sha256, "width": image.width, "height": image.height}),
                Part::ToolCall { id, name, args } => {
                    json!({"t": "call", "id": id, "name": name, "args": args})
                }
                Part::ToolResult {
                    id,
                    content,
                    is_error,
                } => json!({"t": "result", "id": id, "content": content, "err": is_error}),
                Part::Thinking { text, opaque } => json!({
                    "t": "thinking",
                    "text": text,
                    "opaque": opaque.as_ref().map(|o| json!({
                        "format": serde_json::to_value(o.format).unwrap_or(Value::Null),
                        "raw": o.raw,
                    })),
                }),
            })
            .collect();
        Value::Array(blocks).to_string()
    }

    pub fn from_blocks(json: &str, folder: &Path) -> Result<Vec<Part>, String> {
        let value: Value = serde_json::from_str(json).map_err(|e| e.to_string())?;
        let items = value.as_array().ok_or("blocks is not an array")?;
        items.iter().map(|b| block(b, folder)).collect()
    }

    fn str_field(b: &Value, key: &str) -> Result<String, String> {
        b.get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| format!("block is missing `{key}`"))
    }

    fn block(b: &Value, folder: &Path) -> Result<Part, String> {
        match b.get("type").or_else(|| b.get("t")).and_then(Value::as_str) {
            Some("image") => {
                let sha256 = str_field(b, "sha256")?;
                let kind: ImageType = serde_json::from_value(b.get("kind").cloned().unwrap_or(Value::Null))
                    .map_err(|e| e.to_string())?;
                let dimension = |key| b.get(key).and_then(Value::as_u64)
                    .and_then(|n| u32::try_from(n).ok()).ok_or_else(|| format!("invalid image {key}"));
                let (width, height) = (dimension("width")?, dimension("height")?);
                match teff_store::blobs::get(folder, &sha256) {
                    Ok(data) => Ok(Part::Image(Image { kind, data: data.into(), sha256, width, height })),
                    Err(_) => Ok(Part::Text(format!("[image {} missing]", sha256.chars().take(8).collect::<String>()))),
                }
            }
            Some("text") => Ok(Part::Text(str_field(b, "v")?)),
            Some("call") => Ok(Part::ToolCall {
                id: str_field(b, "id")?,
                name: str_field(b, "name")?,
                args: b.get("args").cloned().unwrap_or(Value::Null),
            }),
            Some("result") => Ok(Part::ToolResult {
                id: str_field(b, "id")?,
                content: str_field(b, "content")?,
                is_error: b.get("err").and_then(Value::as_bool).unwrap_or(false),
            }),
            Some("thinking") => {
                let opaque = match b.get("opaque") {
                    Some(o) if !o.is_null() => {
                        let format: WireFormat = serde_json::from_value(
                            o.get("format").cloned().unwrap_or(Value::Null),
                        )
                        .map_err(|e| e.to_string())?;
                        Some(Opaque {
                            format,
                            raw: str_field(o, "raw")?,
                        })
                    }
                    _ => None,
                };
                Ok(Part::Thinking {
                    text: b.get("text").and_then(Value::as_str).map(str::to_owned),
                    opaque,
                })
            }
            other => Err(format!("unknown block type {other:?}")),
        }
    }
}
