//! `read`: exact ranges, a capped whole-file read, and read discipline by mechanism (a
//! repeated whole-file read of unchanged content becomes a pointer; a shaper may outline the
//! first read).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::index::{CodeIndex, Symbol, SymbolId, shown, strip};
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
    nav_tools: bool,
}

impl ReadTool {
    pub fn new(core: Arc<Core>, log: Arc<ReadLog>) -> Self {
        let nav_tools = core.nav_tools.load(Ordering::Relaxed);
        let mut def = ToolDef {
            name: "read".into(),
            description: "Read a file or a stored blob; pass start_line and end_line for \
                          exact lines. Example: {\"path\": \"src/lib.rs\", \"start_line\": \
                          1, \"end_line\": 40}."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string", "description": "File path"},
                    "blob": {"type": "string", "description": "sha256 of a stored blob"},
                    "start_line": {"type": "integer", "minimum": 1,
                                   "description": "First line, 1-based and inclusive; a whole read is capped at 2000 lines and a repeat read of an unchanged file returns a pointer"},
                    "end_line": {"type": "integer", "minimum": 1,
                                 "description": "Last line, 1-based and inclusive"}
                }
            }),
            read_only: true,
        };
        if nav_tools {
            def.description.push_str(
                " Pass `symbol` (a name or an id) instead of `path` to read one symbol's lines.",
            );
            def.schema["properties"]["symbol"] = json!({"type": "string", "description": "symbol name, qualified name or id (a sym: prefix is allowed); path narrows it"});
        }
        ReadTool {
            def,
            core,
            log,
            nav_tools,
        }
    }
}

struct Args<'a> {
    path: Option<&'a str>,
    blob: Option<&'a str>,
    symbol: Option<&'a str>,
    start: Option<usize>,
    end: Option<usize>,
}

fn args(input: &Value, nav_tools: bool) -> Result<Args<'_>, String> {
    if !nav_tools && input.get("symbol").is_some() {
        return Err("give exactly one of `path` and `blob`".into());
    }
    let path = opt_str(input, "path")?;
    let blob = opt_str(input, "blob")?;
    let symbol = opt_str(input, "symbol")?;
    if let Some(symbol) = symbol {
        if blob.is_some() {
            return Err("give symbol or blob, not both".into());
        }
        if input.get("start_line").is_some_and(|v| !v.is_null())
            || input.get("end_line").is_some_and(|v| !v.is_null())
        {
            return Err("a symbol read takes no start_line or end_line".into());
        }
        return Ok(Args {
            path,
            blob,
            symbol: Some(symbol),
            start: None,
            end: None,
        });
    }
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
        symbol: None,
        start,
        end,
    })
}

impl Tool for ReadTool {
    fn def(&self) -> &ToolDef {
        &self.def
    }

    fn target(&self, input: &Value) -> String {
        if self.nav_tools
            && input.get("path").is_none()
            && input.get("blob").is_none()
            && let Some(s) = input.get("symbol").and_then(Value::as_str)
        {
            return short(&format!("symbol {s}"));
        }
        match (input.get("path").and_then(Value::as_str), input.get("blob").and_then(Value::as_str)) {
            (Some(p), _) => short(p),
            (None, Some(b)) => short(&format!("blob {}", b.chars().take(12).collect::<String>())),
            _ => String::new(),
        }
    }

    fn actions(&self, input: &Value, cx: &ToolCx) -> Result<Vec<Action>, ActionError> {
        let a = args(input, self.nav_tools)?;
        if let Some(symbol) = a.symbol {
            let path = match a.path {
                Some(p) => cx.resolve(p),
                None => match cx.index.as_ref() {
                    Some(index) => match resolve_symbol(index, symbol, None) {
                        Ok(Found::One(s)) => cx.resolve(&s.file),
                        _ => cx.root.clone(),
                    },
                    None => cx.root.clone(),
                },
            };
            let mut action = Action::new(ActionKind::Read, format!("read symbol {symbol}"));
            action.paths.push(path);
            return Ok(vec![action]);
        }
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
            let a = match args(&input, self.nav_tools) {
                Ok(a) => a,
                Err(e) => return ToolOutput::failed(e),
            };
            if let Some(symbol) = a.symbol {
                return self.read_symbol(symbol, a.path, cx).await;
            }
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
            // The file is indexed before anything shapes the answer.
            if let Some(index) = cx.index.clone()
                && let Some(rel) = abs.as_deref().and_then(|a| cx.rel(a))
            {
                let _ = tokio::task::spawn_blocking(move || index.touch_logged(&rel)).await;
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

    // [SOT:nav:read-symbol] A symbol read is a range read: never shaped, pointed or logged.
    async fn read_symbol(&self, symbol: &str, path: Option<&str>, cx: &ToolCx) -> ToolOutput {
        let Some(index) = cx.index.clone() else {
            return ToolOutput::failed("code index unavailable; give start_line and end_line");
        };
        let rel = match path {
            Some(p) => match cx.rel(&cx.resolve(p)) {
                Some(r) => Some(r),
                None => return ToolOutput::failed(format!("{p} is outside the project")),
            },
            None => None,
        };
        let symbol = symbol.to_string();
        let ran = tokio::task::spawn_blocking(move || {
            match &rel {
                Some(r) => index.touch_logged(r),
                None => {
                    if let Ok(Found::One(s)) = resolve_symbol(&index, &symbol, None) {
                        index.touch_logged(&s.file);
                    }
                }
            }
            symbol_text(&index, &symbol, rel.as_deref())
        })
        .await;
        match ran {
            Ok(Ok((text, summary))) => ToolOutput::ok(text).with_summary(summary),
            Ok(Err(e)) => ToolOutput::failed(e),
            Err(e) => ToolOutput::failed(format!("read failed: {e}")),
        }
    }
}

enum Found {
    One(Symbol),
    /// The candidates listed (at most 8) and the number that matched.
    Many(Vec<Symbol>, usize),
}

fn index_err(e: impl std::fmt::Display) -> String {
    format!("code index error: {e}")
}

fn resolve_symbol(index: &CodeIndex, symbol: &str, rel: Option<&str>) -> Result<Found, String> {
    let name = strip(symbol);
    let mut found = match index.symbol(&SymbolId(name.to_string())).map_err(index_err)? {
        Some(s) => vec![s],
        None => index.resolve_name(name).map_err(index_err)?,
    };
    if let Some(rel) = rel {
        found.retain(|s| s.file == rel);
    }
    match found.len() {
        0 => Err(format!("no symbol named {name}")),
        1 => Ok(Found::One(found.remove(0))),
        total => {
            found.truncate(8);
            Ok(Found::Many(found, total))
        }
    }
}

/// The text and the summary of a symbol read.
fn symbol_text(index: &CodeIndex, symbol: &str, rel: Option<&str>) -> Result<(String, String), String> {
    match resolve_symbol(index, symbol, rel)? {
        Found::One(s) => {
            let source = index.source(&s.id).map_err(index_err)?.unwrap_or_default();
            if source.is_empty() {
                return Err(format!("{} changed since it was indexed; give start_line and end_line", s.file));
            }
            let mut text = format!("{}:{}-{} {}", s.file, s.start_line, s.end_line, s.qualified);
            for (i, line) in source.lines().enumerate() {
                text.push_str(&format!("\n{}\t{line}", s.start_line as usize + i));
            }
            Ok((text, format!("{} lines {}-{}", s.file, s.start_line, s.end_line)))
        }
        Found::Many(list, total) => {
            let typed = index.typed_ids();
            let mut text = String::new();
            for s in &list {
                let signature = s.signature.split_whitespace().collect::<Vec<_>>().join(" ");
                text.push_str(&format!("{}  {}  {}  {}\n", s.file, s.kind.as_str(), signature, shown(&s.id, typed)));
            }
            if total > list.len() {
                text.push_str(&format!("{} more not shown\n", total - list.len()));
            }
            text.push_str("pass path or id to choose one");
            Ok((text, format!("{total} symbols named {}", strip(symbol))))
        }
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
