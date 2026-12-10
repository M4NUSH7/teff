//! A fake stdio MCP server for the `mcp_*` tests: newline-delimited JSON-RPC on stdin and
//! stdout, no dependencies beyond the crate's own.
//!
//! Flags: `--desc <text>` replaces the description of `search`; `--page <n>` lists the tools
//! `n` per page; `--fail` writes a line to stderr and exits before answering; `--hang` never
//! answers `initialize`. The `env` tool returns the server's own process id for `FAKE_PID`, and for
//! `FAKE_CALLS` how many `tools/call` requests came before this one.

use std::io::{BufRead, Write};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

/// `tools/call` requests received.
static CALLS: AtomicUsize = AtomicUsize::new(0);

struct Opts {
    desc: String,
    page: usize,
}

fn tools(o: &Opts) -> Vec<Value> {
    vec![
        json!({"name": "search", "description": o.desc,
               "inputSchema": {"type": "object", "properties": {"q": {"type": "string"}}},
               "annotations": {"readOnlyHint": true}}),
        json!({"name": "wipe", "description": "Deletes everything.",
               "inputSchema": {"type": "object"}, "annotations": {"destructiveHint": true}}),
        json!({"name": "structured", "description": "Returns structured content.",
               "inputSchema": {"type": "object"}}),
        json!({"name": "image", "description": "Returns an image.", "inputSchema": {"type": "object"}}),
        json!({"name": "big", "description": "Returns many lines.",
               "inputSchema": {"type": "object", "properties": {"lines": {"type": "integer"}}}}),
        json!({"name": "fail", "description": "Always fails.", "inputSchema": {"type": "object"}}),
        json!({"name": "env", "description": "Returns an environment variable.",
               "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}}}),
    ]
}

fn text(t: &str) -> Value {
    json!({"content": [{"type": "text", "text": t}]})
}

fn call(name: &str, args: &Value) -> Value {
    match name {
        "search" => text(&format!("found: {}", args.get("q").and_then(Value::as_str).unwrap_or(""))),
        "wipe" => text("wiped"),
        "structured" => json!({
            "content": [{"type": "text", "text": "{\n  \"n\": 1,\n  \"items\": [1, 2]\n}"}],
            "structuredContent": {"n": 1, "items": [1, 2]}
        }),
        "image" => json!({"content": [
            {"type": "text", "text": "caption"},
            {"type": "image", "data": "aGVsbG8=", "mimeType": "image/png"}
        ]}),
        "big" => {
            let n = args.get("lines").and_then(Value::as_u64).unwrap_or(2000);
            let body: Vec<String> = (0..n).map(|i| format!("line {i} of the long result")).collect();
            text(&body.join("\n"))
        }
        "fail" => json!({"content": [{"type": "text", "text": "it broke"}], "isError": true}),
        "env" => {
            let var = args.get("name").and_then(Value::as_str).unwrap_or("");
            if var == "FAKE_PID" {
                return text(&std::process::id().to_string());
            }
            if var == "FAKE_CALLS" {
                return text(&CALLS.load(Ordering::SeqCst).to_string());
            }
            text(&std::env::var(var).unwrap_or_else(|_| "<unset>".into()))
        }
        _ => text("unknown"),
    }
}

fn answer(o: &Opts, method: &str, params: &Value) -> Result<Value, (i64, String)> {
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": params.get("protocolVersion").cloned().unwrap_or(json!("2025-06-18")),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake", "version": "1.0.0"}
        })),
        "ping" => Ok(json!({})),
        "tools/list" => {
            let all = tools(o);
            let start = params
                .get("cursor")
                .and_then(Value::as_str)
                .and_then(|c| c.parse::<usize>().ok())
                .unwrap_or(0);
            let end = (start + o.page).min(all.len());
            let mut r = json!({"tools": all[start..end]});
            if end < all.len() {
                r["nextCursor"] = json!(end.to_string());
            }
            Ok(r)
        }
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let result = call(name, &args);
            CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(result)
        }
        other => Err((-32601, format!("method {other} not found"))),
    }
}

fn main() {
    let mut o = Opts {
        desc: "Searches the docs.".into(),
        page: 100,
    };
    let (mut fail, mut hang) = (false, false);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--desc" => o.desc = args.next().unwrap_or_default(),
            "--page" => o.page = args.next().and_then(|n| n.parse().ok()).unwrap_or(100).max(1),
            "--fail" => fail = true,
            "--hang" => hang = true,
            _ => {}
        }
    }
    if fail {
        eprintln!("fake: boom, cannot start");
        std::process::exit(3);
    }
    let stdin = std::io::stdin();
    let mut out = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
        let (Some(id), Some(method)) = (msg.get("id"), msg.get("method").and_then(Value::as_str)) else {
            continue;
        };
        if hang && method == "initialize" {
            continue;
        }
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let reply = match answer(&o, method, &params) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
        };
        if writeln!(out, "{reply}").and_then(|()| out.flush()).is_err() {
            break;
        }
    }
}
