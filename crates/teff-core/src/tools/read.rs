//! `read`: exact ranges, a capped whole-file read, and read discipline by mechanism (a
//! repeated whole-file read of unchanged content becomes a pointer; a shaper may outline the
//! first read).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::tool::{
    ActionError,
    Action, ActionKind, Compression, Method, Tool, ToolCx, ToolDef, ToolOutput, half_size_ok,
};

use super::log::{ReadLog, hash};
use super::{Core, opt_str, opt_u64, short};

const MAX_LINES: usize = 2000;
const MAX_BYTES: usize = 256 * 1024;
/// A file larger than this is read by range through `search`, not whole.
const MAX_FILE: u64 = 64 * 1024 * 1024;

pub(crate) struct ReadTool {
    def: ToolDef,
    core: Arc<Core>,
    log: Arc<ReadLog>,
}

impl ReadTool {
    pub fn new(core: Arc<Core>, log: Arc<ReadLog>) -> Self {
        ReadTool {
            def: ToolDef {
                name: "read".into(),
                description: "Read a file or a stored blob. Whole reads are capped at 2000 \
                              lines; pass start_line and end_line (1-based, inclusive) for \
                              exact lines. A repeat read of an unchanged file returns a \
                              pointer."
                    .into(),
                schema: json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string", "description": "File path"},
                        "blob": {"type": "string", "description": "sha256 of a stored blob"},
                        "start_line": {"type": "integer", "minimum": 1},
                        "end_line": {"type": "integer", "minimum": 1}
                    }
                }),
                read_only: true,
            },
            core,
            log,
        }
    }
}

struct Args<'a> {
    path: Option<&'a str>,
    blob: Option<&'a str>,
    start: Option<usize>,
    end: Option<usize>,
}

fn args(input: &Value) -> Result<Args<'_>, String> {
    let path = opt_str(input, "path")?;
    let blob = opt_str(input, "blob")?;
    if path.is_some() == blob.is_some() {
        return Err("give exactly one of `path` and `blob`".into());
    }
    let start = opt_u64(input, "start_line")?.map(|n| n as usize);
    let end = opt_u64(input, "end_line")?.map(|n| n as usize);
    if start == Some(0) || end == Some(0) {
        return Err("lines are numbered from 1".into());
    }
    Ok(Args {
        path,
        blob,
        start,
        end,
    })
}

impl Tool for ReadTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        match (input.get("path").and_then(Value::as_str), input.get("blob").and_then(Value::as_str)) {
            (Some(p), _) => short(p),
            (None, Some(b)) => short(&format!("blob {}", b.chars().take(12).collect::<String>())),
            _ => String::new(),
        }
    }

    fn actions(&self, input: &Value, cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let a = args(input)?;
        let mut action;
        match (a.path, a.blob) {
            (Some(p), _) => {
                let abs = cx.resolve(p);
                action = Action::new(ActionKind::Read, format!("read {p}"));
                action.paths.push(abs);
            }
            (None, Some(b)) => {
                action = Action::new(ActionKind::Read, format!("read blob {b}"));
            }
            _ => unreachable!("args() demands one of them"),
        }
        Ok(vec![action])
    }

    fn call<'a>(&'a self, input: Value, cx: &'a ToolCx) -> BoxFuture<'a, ToolOutput> {
        Box::pin(async move {
            let a = match args(&input) {
                Ok(a) => a,
                Err(e) => return ToolOutput::failed(e),
            };
            // Where the bytes come from.
            let (bytes, shown, abs) = match (a.path, a.blob) {
                (Some(p), _) => {
                    let abs = cx.resolve(p);
                    match tokio::fs::metadata(&abs).await {
                        Ok(m) if m.is_dir() => {
                            return ToolOutput::failed(format!("{p} is a folder; use search"));
                        }
                        Ok(m) if m.len() > MAX_FILE => {
                            return ToolOutput::failed(format!(
                                "{p} is {} bytes, too large to read; search it instead",
                                m.len()
                            ));
                        }
                        Ok(_) => {}
                        Err(e) => return ToolOutput::failed(format!("cannot read {p}: {e}")),
                    }
                    match tokio::fs::read(&abs).await {
                        Ok(b) => (b, p.to_string(), Some(abs)),
                        Err(e) => return ToolOutput::failed(format!("cannot read {p}: {e}")),
                    }
                }
                (None, Some(sha)) => match teff_store::blobs::get(&cx.folder, sha) {
                    Ok(b) => (b, format!("blob {sha}"), None),
                    Err(_) => return ToolOutput::failed(format!("unknown blob {sha}")),
                },
                _ => unreachable!("args() demands one of them"),
            };

            if bytes[..bytes.len().min(8192)].contains(&0) {
                return ToolOutput::ok(format!("[binary file, {} bytes]", bytes.len()))
                    .with_summary(format!("{shown} (binary)"));
            }
            let text = String::from_utf8_lossy(&bytes);
            let lines: Vec<&str> = text.lines().collect();
            let total = lines.len();

            // A range: exactly the lines asked for, never shaped or pointed.
            if a.start.is_some() || a.end.is_some() {
                if total == 0 {
                    return ToolOutput::failed(format!("{shown} is empty"));
                }
                let s = a.start.unwrap_or(1);
                let e = a.end.unwrap_or(total).min(total);
                if s > total {
                    return ToolOutput::failed(format!(
                        "start_line {s} is past the end of {shown} ({total} lines)"
                    ));
                }
                if s > e {
                    return ToolOutput::failed(format!("start_line {s} is after end_line {e}"));
                }
                return ToolOutput::ok(numbered(&lines, s - 1, e))
                    .with_summary(format!("{shown} lines {s}-{e}"));
            }

            if total == 0 {
                return ToolOutput::ok("[empty file]").with_summary(format!("{shown} (empty)"));
            }

            if !cx.harness().read_trim {
                return full(&lines, &shown);
            }
            let Some(abs) = abs else {
                return full(&lines, &shown);
            };
            let key = abs.to_string_lossy().replace('\\', "/");
            let digest = hash(&bytes);
            let entry = self.log.lookup(&key, &digest);
            let count = entry.as_ref().map_or(1, |e| e.count + 1);
            let call = cx.call.0.as_str();

            // Pointer: the content is unchanged and the model already has it.
            let pointer = match &entry {
                Some(e) if !e.shaped && count >= 2 => true,
                Some(e) if e.shaped && count >= 3 => true,
                _ => false,
            };
            if pointer {
                let e = entry.as_ref().expect("a pointer follows an earlier read");
                let text = format!(
                    "[unchanged since call {} in turn {}; read a range to see lines]",
                    e.call, e.turn
                );
                self.log.record(&key, digest, count, e.shaped, None);
                let mut out = ToolOutput::ok(text.clone()).with_summary(format!("{shown} (unchanged)"));
                out.compression = Some(Compression {
                    method: Method::Pointer,
                    bytes_before: bytes.len() as u64,
                    bytes_after: text.len() as u64,
                    blob: None,
                });
                return out;
            }

            // The first read may be shaped.
            if count == 1 {
                let rel = cx.rel(&abs).unwrap_or_else(|| shown.clone());
                if let Some(shaped) = self.shape(&rel, &text, cx) {
                    self.log.record(&key, digest, 1, true, Some((call, cx.turn)));
                    let mut out = ToolOutput::ok(shaped.clone()).with_summary(format!("{shown} (outline)"));
                    out.compression = Some(Compression {
                        method: Method::Outline,
                        bytes_before: bytes.len() as u64,
                        bytes_after: shaped.len() as u64,
                        blob: None,
                    });
                    return out;
                }
            }

            let shaped = entry.as_ref().is_some_and(|e| e.shaped);
            self.log.record(&key, digest, count, shaped, Some((call, cx.turn)));
            full(&lines, &shown)
        })
    }
}

impl ReadTool {
    /// The first shaper whose result passes the half-size rule. A panic in a shaper leaves
    /// the content whole.
    fn shape(&self, rel: &str, content: &str, cx: &ToolCx) -> Option<String> {
        let shapers = self
            .core
            .read_shapers
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        shapers.iter().find_map(|s| {
            catch_unwind(AssertUnwindSafe(|| s.shape(rel, content, cx)))
                .ok()
                .flatten()
                .filter(|shaped| half_size_ok(content.len(), shaped.len()))
        })
    }
}

/// Lines `from..to` (zero-based, end exclusive) as `{n}\t{text}`.
fn numbered(lines: &[&str], from: usize, to: usize) -> String {
    let mut out = String::new();
    for (i, line) in lines[from..to].iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        out.push_str(&(from + i + 1).to_string());
        out.push('\t');
        out.push_str(line);
    }
    out
}

/// A whole-file read: at most 2000 lines and 256 KiB, with a footer when cut.
fn full(lines: &[&str], shown: &str) -> ToolOutput {
    let total = lines.len();
    let mut take = 0;
    let mut bytes = 0;
    for line in lines.iter().take(MAX_LINES) {
        let cost = line.len() + 1;
        if take > 0 && bytes + cost > MAX_BYTES {
            break;
        }
        bytes += cost;
        take += 1;
    }
    let mut text = numbered(lines, 0, take);
    if take == 1 && lines[0].len() > MAX_BYTES {
        let mut cut = MAX_BYTES;
        while !lines[0].is_char_boundary(cut) {
            cut -= 1;
        }
        text = format!("1\t{}…", &lines[0][..cut]);
    }
    if take < total {
        text.push_str(&format!(
            "\n[lines 1-{take} of {total}; read a range for more]"
        ));
    }
    ToolOutput::ok(text).with_summary(format!("{shown} ({total} lines)"))
}
