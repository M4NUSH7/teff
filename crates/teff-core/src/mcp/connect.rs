//! One connection over `rmcp`: a stdio server spawned through a [`ProcessOwner`], or a
//! streamable HTTP server with static headers. OAuth is not supported (plan 15, 22).

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

// [SOT:mcp:rmcp-3-12] the MCP client seam: rmcp 3.12.1, default client capabilities (no Tasks extension)
use rmcp::model::Tool as ListedTool;
use rmcp::service::{ClientInitializeError, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::{AuthRequiredError, StreamableHttpClientTransportConfig};
use rmcp::{RoleClient, serve_client};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, BufReader};

use super::catalogue::ToolInfo;
use super::defs::{ServerDef, expand_vars};
use crate::exec::{OwnedChild, ProcessOwner};

/// Lines of a stdio server's stderr kept for the error message.
const STDERR_LINES: usize = 20;

pub(crate) type Service = RunningService<RoleClient, ()>;

/// A live connection and what keeps it alive.
pub(crate) struct Connection {
    pub service: Service,
    /// The stdio server; dropping it kills the process tree.
    pub _child: Option<OwnedChild>,
    pub stderr: Arc<Mutex<VecDeque<String>>>,
}

fn env_lookup(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The last stderr lines, joined, for an error message.
pub(crate) fn tail(stderr: &Mutex<VecDeque<String>>) -> String {
    let lines = stderr.lock().unwrap_or_else(|p| p.into_inner());
    lines.iter().cloned().collect::<Vec<_>>().join("\n")
}

fn with_tail(message: String, stderr: &Mutex<VecDeque<String>>) -> String {
    let t = tail(stderr);
    if t.trim().is_empty() {
        message
    } else {
        format!("{message}\nstderr:\n{t}")
    }
}

/// Connects, initializes and lists every tool page. Errors are one message for the user.
pub(crate) async fn connect(
    def: &ServerDef,
    root: &Path,
    owner: &ProcessOwner,
) -> Result<(Connection, Vec<ToolInfo>), String> {
    let conn = match (&def.command, &def.url) {
        (Some(command), _) => stdio(def, command, root, owner).await?,
        (None, Some(url)) => http(def, url).await?,
        (None, None) => return Err("neither `command` nor `url` is set".into()),
    };
    let listed = conn
        .service
        .peer()
        .list_all_tools()
        .await
        .map_err(|e| with_tail(format!("tools/list failed: {e}"), &conn.stderr))?;
    let tools = listed.iter().filter_map(listed_info).collect();
    Ok((conn, tools))
}

fn listed_info(t: &ListedTool) -> Option<ToolInfo> {
    ToolInfo::from_listed(&serde_json::to_value(t).ok()?)
}

fn command_for(program: &str, args: &[String], root: &Path, env: &[(String, String)]) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .current_dir(root)
        .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

async fn stdio(def: &ServerDef, command: &str, root: &Path, owner: &ProcessOwner) -> Result<Connection, String> {
    let mut env = Vec::new();
    for (k, v) in &def.env {
        env.push((k.clone(), expand_vars(v, env_lookup)?));
    }
    let spawned = owner.spawn(command_for(command, &def.args, root, &env));
    // A script launcher (`npx`, a `.cmd`) is not an executable to CreateProcess.
    #[cfg(windows)]
    let spawned = match spawned {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && Path::new(command).extension().is_none() => {
            let mut args = vec!["/C".to_string(), command.to_string()];
            args.extend(def.args.iter().cloned());
            owner.spawn(command_for("cmd", &args, root, &env)).map_err(|_| e)
        }
        other => other,
    };
    let mut child = spawned.map_err(|e| format!("cannot start `{command}`: {e}"))?;
    let proc = child.child_mut();
    let (Some(stdin), Some(stdout)) = (proc.stdin.take(), proc.stdout.take()) else {
        return Err("the server's pipes are not available".into());
    };
    let stderr = Arc::new(Mutex::new(VecDeque::new()));
    if let Some(err) = proc.stderr.take() {
        let keep = stderr.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut k = keep.lock().unwrap_or_else(|p| p.into_inner());
                if k.len() == STDERR_LINES {
                    k.pop_front();
                }
                k.push_back(line);
            }
        });
    }
    match serve_client((), (stdout, stdin)).await {
        Ok(service) => Ok(Connection {
            service,
            _child: Some(child),
            stderr,
        }),
        Err(e) => {
            // Give the server a moment to finish writing why it stopped.
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            Err(with_tail(format!("initialize failed: {e}"), &stderr))
        }
    }
}

async fn http(def: &ServerDef, url: &str) -> Result<Connection, String> {
    let mut headers = HashMap::new();
    for (k, v) in &def.headers {
        let value = expand_vars(v, env_lookup)?;
        headers.insert(
            k.parse().map_err(|e| format!("header {k}: {e}"))?,
            value.parse().map_err(|e| format!("header {k}: {e}"))?,
        );
    }
    let config = StreamableHttpClientTransportConfig::with_uri(url).custom_headers(headers);
    let transport = StreamableHttpClientTransport::from_config(config);
    match serve_client((), transport).await {
        Ok(service) => Ok(Connection {
            service,
            _child: None,
            stderr: Arc::new(Mutex::new(VecDeque::new())),
        }),
        Err(e) => Err(http_error(&def.name, &e)),
    }
}

/// The `WWW-Authenticate` challenge of a 401, wherever it sits in the error.
fn auth_challenge(e: &ClientInitializeError) -> Option<String> {
    if let ClientInitializeError::TransportError { error, .. } = e {
        let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(error.error.as_ref());
        while let Some(err) = cur {
            if let Some(auth) = err.downcast_ref::<AuthRequiredError>() {
                return Some(auth.www_authenticate_header.clone());
            }
            cur = err.source();
        }
    }
    let text = e.to_string();
    let at = text.find("authorization required: ")?;
    Some(text[at + "authorization required: ".len()..].to_string())
}

/// A `Bearer` challenge naming resource metadata or an authorization server is OAuth.
pub(crate) fn is_oauth(challenge: &str) -> bool {
    let c = challenge.to_ascii_lowercase();
    c.contains("bearer") && ["resource_metadata", "authorization_uri", "as_uri"].iter().any(|k| c.contains(k))
}

fn http_error(server: &str, e: &ClientInitializeError) -> String {
    match auth_challenge(e) {
        Some(c) if is_oauth(&c) => format!("{server} requires OAuth, which teff does not support"),
        Some(c) => format!("{server} refused the request (401, {c}); check its headers"),
        None => format!("initialize failed: {e}"),
    }
}

/// The JSON of a call result, for [`super::wrap`].
pub(crate) fn result_json(r: &rmcp::model::CallToolResult) -> Value {
    serde_json::to_value(r).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    #[test]
    fn oauth_needs_a_bearer_challenge_with_metadata() {
        assert!(super::is_oauth(
            "Bearer resource_metadata=\"https://x/.well-known/oauth-protected-resource\""
        ));
        assert!(!super::is_oauth("Bearer realm=\"x\""));
        assert!(!super::is_oauth("Basic realm=\"x\""));
    }
}
