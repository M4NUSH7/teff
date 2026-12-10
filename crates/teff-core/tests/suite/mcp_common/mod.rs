//! Shared setup for the `mcp_*` tests: a temporary project and home, the fake stdio server
//! (the `fake_mcp` example), a fake streamable HTTP server on a local `TcpListener`, and
//! event helpers.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use teff_core::mcp::McpHub;
use teff_core::protocol::{Event, FrontEnd, Op};
use teff_core::session::{Prepared, prepare_in};
use teff_store::{Db, TeffHome};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

pub struct Env {
    pub tmp: TempDir,
    pub root: PathBuf,
}

impl Default for Env {
    fn default() -> Self {
        Self::new()
    }
}

impl Env {
    pub fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        Env { tmp, root }
    }

    pub fn home(&self) -> PathBuf {
        teff_core::testing::test_home(&self.root)
    }

    pub fn teff_home(&self) -> TeffHome {
        TeffHome::at(self.home())
    }

    pub fn global_config(&self) -> PathBuf {
        self.home().join("config.toml")
    }

    pub fn write_global(&self, text: &str) {
        std::fs::create_dir_all(self.home()).unwrap();
        std::fs::write(self.global_config(), text).unwrap();
    }

    pub fn write_project(&self, rel: &str, text: &str) {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    pub fn prepare(&self) -> Prepared {
        prepare_in(self.teff_home(), &self.root).expect("prepare")
    }

    /// A hub over the files as they are now, with the project's own `teff.db`.
    pub fn hub(&self) -> Arc<McpHub> {
        hub_of(&self.prepare())
    }
}

pub fn hub_of(p: &Prepared) -> Arc<McpHub> {
    let db = Arc::new(Db::open(&p.folder.join("teff.db")).unwrap());
    McpHub::new(&p.settings, &p.home, &p.project.root, db)
}

/// The fake stdio server built by `cargo test` as the `fake_mcp` example.
pub fn fake_exe() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let target = exe.parent().and_then(Path::parent).unwrap();
    let fake = target.join("examples").join(format!("fake_mcp{}", std::env::consts::EXE_SUFFIX));
    assert!(fake.exists(), "{} is missing; run cargo build -p teff-core --examples first", fake.display());
    fake
}

/// A TOML string literal for a path.
pub fn lit(p: &Path) -> String {
    format!("'{}'", p.display())
}

/// `[mcp.servers.<name>]` for the fake stdio server with `args`.
pub fn stdio_server(name: &str, enabled: bool, args: &[&str]) -> String {
    let args: Vec<String> = args.iter().map(|a| format!("'{a}'")).collect();
    format!(
        "[mcp.servers.{name}]\nenabled = {enabled}\ncommand = {}\nargs = [{}]\n",
        lit(&fake_exe()),
        args.join(", ")
    )
}

// ---------------------------------------------------------------------------------------
// Fake streamable HTTP server

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpMode {
    Serve,
    /// 401 with an OAuth `Bearer` challenge naming resource metadata.
    OAuth,
}

pub type SeenHeaders = Arc<Mutex<Vec<Vec<(String, String)>>>>;

pub struct HttpServer {
    pub url: String,
    /// Every request's headers, lowercased names.
    pub seen: SeenHeaders,
}

fn rpc(method: &str, params: &Value) -> Value {
    match method {
        "initialize" => json!({
            "protocolVersion": params.get("protocolVersion").cloned().unwrap_or(json!("2025-06-18")),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake-http", "version": "1.0.0"}
        }),
        "tools/list" => json!({"tools": [
            {"name": "lookup", "description": "Looks things up.", "inputSchema": {"type": "object"}}
        ]}),
        "tools/call" => json!({"content": [{"type": "text", "text": "looked up"}]}),
        _ => json!({}),
    }
}

async fn read_request(s: &mut tokio::net::TcpStream) -> Option<(String, Vec<(String, String)>, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let n = s.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let method = lines.next()?.split_whitespace().next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let len = headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = s.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some((method, headers, body))
}

async fn respond(s: &mut tokio::net::TcpStream, status: &str, extra: &str, body: &str) {
    let text = format!(
        "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.write_all(text.as_bytes()).await;
    let _ = s.shutdown().await;
}

impl HttpServer {
    pub async fn start(mode: HttpMode) -> HttpServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/mcp", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let meta = format!("{}/.well-known/oauth-protected-resource", url.trim_end_matches("/mcp"));
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = listener.accept().await else { return };
                let log = log.clone();
                let meta = meta.clone();
                tokio::spawn(async move {
                    let Some((method, headers, body)) = read_request(&mut s).await else { return };
                    log.lock().unwrap().push(headers);
                    if mode == HttpMode::OAuth {
                        let challenge = format!("WWW-Authenticate: Bearer resource_metadata=\"{meta}\"\r\n");
                        return respond(&mut s, "401 Unauthorized", &challenge, "").await;
                    }
                    if method != "POST" {
                        return respond(&mut s, "405 Method Not Allowed", "", "").await;
                    }
                    let msg: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let (Some(id), Some(m)) = (msg.get("id"), msg.get("method").and_then(Value::as_str)) else {
                        return respond(&mut s, "202 Accepted", "", "").await;
                    };
                    let params = msg.get("params").cloned().unwrap_or(json!({}));
                    let reply = json!({"jsonrpc": "2.0", "id": id, "result": rpc(m, &params)}).to_string();
                    respond(&mut s, "200 OK", "Content-Type: application/json\r\n", &reply).await;
                });
            }
        });
        HttpServer { url, seen }
    }
}

// ---------------------------------------------------------------------------------------
// Events

const WAIT: Duration = Duration::from_secs(30);

pub async fn next(front: &mut FrontEnd) -> Event {
    tokio::time::timeout(WAIT, front.events.recv())
        .await
        .expect("timed out waiting for an event")
        .expect("the event channel closed")
}

pub async fn until(front: &mut FrontEnd, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut out = Vec::new();
    loop {
        let e = next(front).await;
        let done = stop(&e);
        out.push(e);
        if done {
            return out;
        }
    }
}

/// `SessionStarted` through the `CommandList` after it.
pub async fn start(front: &mut FrontEnd) -> Vec<Event> {
    until(front, |e| matches!(e, Event::CommandList { .. })).await
}

pub async fn send(front: &mut FrontEnd, op: Op) {
    front.ops.send(op).await.unwrap();
}

/// Marks the end of a command's output with an unknown command's error.
pub async fn fence(front: &mut FrontEnd) -> Vec<Event> {
    send(
        front,
        Op::SlashCommand {
            name: "zz-sentinel".into(),
            args: String::new(),
        },
    )
    .await;
    let mut events =
        until(front, |e| matches!(e, Event::Error { message } if message.contains("zz-sentinel"))).await;
    events.pop();
    events
}

pub async fn command(front: &mut FrontEnd, name: &str) -> Vec<Event> {
    send(
        front,
        Op::SlashCommand {
            name: name.into(),
            args: String::new(),
        },
    )
    .await;
    fence(front).await
}

pub async fn menu_action(front: &mut FrontEnd, menu: &str, row: Option<&str>, key: &str) -> Vec<Event> {
    send(
        front,
        Op::MenuAction {
            menu: menu.into(),
            row: row.map(str::to_owned),
            key: key.into(),
            input: None,
        },
    )
    .await;
    fence(front).await
}

pub fn findings(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

pub async fn finish(mut front: FrontEnd, handle: teff_core::session::SessionHandle) {
    send(&mut front, Op::Shutdown).await;
    until(&mut front, |e| matches!(e, Event::SessionEnded)).await;
    handle.wait().await.unwrap();
}
