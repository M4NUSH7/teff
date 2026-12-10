//! Streamable HTTP connections to a local fake server: static headers, OAuth refusal.

use crate::mcp_common;

use mcp_common::*;
use serde_json::json;
use teff_core::mcp::ServerState;

#[tokio::test(flavor = "multi_thread")]
async fn http_connects_with_static_headers_expanded() {
    let server = HttpServer::start(HttpMode::Serve).await;
    let env = Env::new();
    env.write_global(&format!(
        "[mcp.servers.web]\nenabled = true\nurl = '{}'\nheaders = {{ X-Team = 'core', X-Path = '${{PATH}}' }}\n",
        server.url
    ));
    let hub = env.hub();
    hub.connect_enabled().await;
    assert_eq!(hub.state("web"), Some(ServerState::Connected { tools: 1 }));
    let r = hub
        .call("web", "lookup", json!({}), tokio::sync::watch::channel(false).1)
        .await
        .unwrap();
    assert_eq!(r.raw["content"][0]["text"], "looked up");
    let seen = server.seen.lock().unwrap().clone();
    assert!(!seen.is_empty());
    let path = std::env::var("PATH").unwrap();
    for headers in &seen {
        let get = |k: &str| headers.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("x-team").as_deref(), Some("core"));
        assert_eq!(get("x-path"), Some(path.clone()), "a ${{VAR}} header is expanded");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_oauth_challenge_is_refused_with_the_stated_error() {
    let server = HttpServer::start(HttpMode::OAuth).await;
    let env = Env::new();
    env.write_global(&format!("[mcp.servers.secure]\nenabled = true\nurl = '{}'\n", server.url));
    let hub = env.hub();
    hub.connect_enabled().await;
    assert_eq!(
        hub.state("secure"),
        Some(ServerState::Failed {
            error: "secure requires OAuth, which teff does not support".into()
        })
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_header_variable_is_a_connect_error() {
    let server = HttpServer::start(HttpMode::Serve).await;
    let env = Env::new();
    env.write_global(&format!(
        "[mcp.servers.web]\nenabled = true\nurl = '{}'\nheaders = {{ Authorization = 'Bearer ${{TEFF_TEST_NO_SUCH_TOKEN}}' }}\n",
        server.url
    ));
    let hub = env.hub();
    hub.connect_enabled().await;
    assert_eq!(
        hub.state("web"),
        Some(ServerState::Failed {
            error: "environment variable TEFF_TEST_NO_SUCH_TOKEN is not set".into()
        })
    );
    assert!(server.seen.lock().unwrap().is_empty(), "nothing was sent");
}
