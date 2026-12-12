//! The MCP client on `rmcp` 3.12.1: the version pin, the tool order a server sends, an older
//! revision of the protocol, and the OAuth refusal text.

#[path = "suite/mcp_common/mod.rs"]
mod mcp_common;

use std::path::Path;

use mcp_common::*;
use serde_json::{Value, json};
use teff_core::mcp::ServerState;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

fn root_file(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The version `Cargo.lock` gives the package `name`.
fn locked_version(lock: &str, name: &str) -> Option<String> {
    let lines: Vec<&str> = lock.lines().collect();
    lines
        .windows(2)
        .find(|w| w[0] == format!("name = \"{name}\""))
        .and_then(|w| w[1].strip_prefix("version = \""))
        .and_then(|v| v.strip_suffix('"'))
        .map(str::to_string)
}

/// One request: its method and body.
async fn read_request(s: &mut TcpStream) -> Option<(String, Vec<u8>)> {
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
    let method = head.lines().next()?.split_whitespace().next()?.to_string();
    let len = head
        .lines()
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < len {
        let n = s.read(&mut chunk).await.ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some((method, body))
}

async fn respond(s: &mut TcpStream, status: &str, extra: &str, body: &str) {
    let text = format!("HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let _ = s.write_all(text.as_bytes()).await;
    let _ = s.shutdown().await;
}

/// A streamable HTTP server of the older revision (2025-06-18) that lists `names` in that order; returns its url.
async fn ordered_server(names: &'static [&'static str]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = listener.accept().await else { return };
            tokio::spawn(async move {
                let Some((method, body)) = read_request(&mut s).await else { return };
                if method != "POST" {
                    return respond(&mut s, "405 Method Not Allowed", "", "").await;
                }
                let msg: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let (Some(id), Some(m)) = (msg.get("id"), msg.get("method").and_then(Value::as_str)) else {
                    return respond(&mut s, "202 Accepted", "", "").await;
                };
                let result = match m {
                    "initialize" => json!({
                        "protocolVersion": "2025-06-18",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "ordered", "version": "1.0.0"}
                    }),
                    "tools/list" => {
                        let tools: Vec<Value> = names
                            .iter()
                            .map(|n| json!({"name": n, "description": format!("tool {n}"), "inputSchema": {"type": "object"}}))
                            .collect();
                        json!({"tools": tools})
                    }
                    _ => json!({}),
                };
                let reply = json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string();
                respond(&mut s, "200 OK", "Content-Type: application/json\r\n", &reply).await;
            });
        }
    });
    url
}

fn names_of(hub: &teff_core::mcp::McpHub, server: &str) -> Vec<String> {
    hub.tools(server).into_iter().map(|t| t.name).collect()
}

#[test]
fn rmcp_is_3_12_1_in_the_lock() {
    let lock = root_file("Cargo.lock");
    assert_eq!(locked_version(&lock, "rmcp").as_deref(), Some("3.12.1"), "Cargo.lock holds another rmcp version");
}

#[test]
fn manifest_asks_for_3_12() {
    let manifest = root_file("Cargo.toml");
    let line = manifest.lines().find(|l| l.trim_start().starts_with("rmcp ")).expect("the root manifest has no rmcp line");
    let spec = line.split_once('{').map_or("", |(_, rest)| rest.trim_start());
    assert!(spec.starts_with("version = \"3.12"), "the rmcp line asks for another version: {line}");
}

#[tokio::test(flavor = "multi_thread")]
async fn tool_order_is_the_servers() {
    let url = ordered_server(&["b", "a", "c"]).await;
    let env = Env::new();
    env.write_global(&format!("[mcp.servers.ordered]\nenabled = true\nurl = '{url}'\n"));
    let hub = env.hub();
    hub.connect_enabled().await;
    assert_eq!(hub.state("ordered"), Some(ServerState::Connected { tools: 3 }));
    assert_eq!(names_of(&hub, "ordered"), ["b", "a", "c"]);
    assert_eq!(hub.names("ordered"), Some(vec!["b".to_string(), "a".to_string(), "c".to_string()]));
}

#[tokio::test(flavor = "multi_thread")]
async fn order_survives_reconnect() {
    let url = ordered_server(&["b", "a", "c"]).await;
    let env = Env::new();
    env.write_global(&format!("[mcp.servers.ordered]\nenabled = true\nurl = '{url}'\n"));
    let hub = env.hub();
    hub.connect_enabled().await;
    assert_eq!(names_of(&hub, "ordered"), ["b", "a", "c"]);
    hub.set_enabled("ordered", false).unwrap();
    assert!(hub.tools("ordered").is_empty(), "the tools are dropped with the connection");
    hub.set_enabled("ordered", true).unwrap();
    hub.ready("ordered").await.unwrap();
    assert_eq!(hub.state("ordered"), Some(ServerState::Connected { tools: 3 }));
    assert_eq!(names_of(&hub, "ordered"), ["b", "a", "c"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn old_revision_server_still_connects() {
    // Two HTTP mocks, so the test needs no built example: the shared one and one that answers `initialize` with 2025-06-18 whatever the client offers.
    let shared = HttpServer::start(HttpMode::Serve).await;
    let pinned = ordered_server(&["old"]).await;
    let env = Env::new();
    env.write_global(&format!(
        "[mcp.servers.shared]\nenabled = true\nurl = '{}'\n[mcp.servers.pinned]\nenabled = true\nurl = '{pinned}'\n",
        shared.url
    ));
    let hub = env.hub();
    hub.connect_enabled().await;
    assert_eq!(hub.state("shared"), Some(ServerState::Connected { tools: 1 }));
    assert_eq!(names_of(&hub, "shared"), ["lookup"]);
    assert_eq!(hub.state("pinned"), Some(ServerState::Connected { tools: 1 }));
    assert_eq!(names_of(&hub, "pinned"), ["old"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn auth_required_maps_as_before() {
    let server = HttpServer::start(HttpMode::OAuth).await;
    let env = Env::new();
    env.write_global(&format!("[mcp.servers.secure]\nenabled = true\nurl = '{}'\n", server.url));
    let hub = env.hub();
    hub.connect_enabled().await;
    assert_eq!(
        hub.state("secure"),
        Some(ServerState::Failed { error: "secure requires OAuth, which teff does not support".into() })
    );
}
