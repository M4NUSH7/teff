//! Records real Chat Completions streams as fixtures. Does nothing unless `TEFF_RECORD=1`.
//!
//! `TEFF_RECORD=1 [TEFF_RECORD_PROVIDER=openrouter] [TEFF_RECORD_MODEL=<id>]
//!  cargo test -p teff-provider --test record` with the provider's key in the environment.
//! Files land in `tests/fixtures/chat/recorded/`, with the key stripped.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::json;
use teff_provider::catalogue::embedded;
use teff_provider::{ChatCompletions, ChatRequest, Message, Registry, ToolSpec, keys};

#[tokio::test]
async fn record() {
    if std::env::var("TEFF_RECORD").as_deref() != Ok("1") {
        return;
    }
    let provider = std::env::var("TEFF_RECORD_PROVIDER").unwrap_or_else(|_| "openrouter".into());
    let model =
        std::env::var("TEFF_RECORD_MODEL").unwrap_or_else(|_| "anthropic/claude-haiku-4.5".into());
    let registry = Registry::from_catalogue(embedded(), &BTreeMap::new()).unwrap();
    let entry = registry
        .provider(&provider)
        .expect("provider in the catalogue")
        .clone();
    let (key, _) =
        keys::lookup(&provider, &entry.key_env).expect("a key in the environment or keychain");
    let adapter = ChatCompletions::new(entry, Some(key.clone())).unwrap();
    let client = teff_provider::http::client().unwrap();

    let tool = |name: &str| ToolSpec {
        name: name.into(),
        description: format!("{name} a path"),
        schema: json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
    };
    let cases = [
        (
            "text",
            ChatRequest {
                messages: vec![Message::user("Say hello in three words.")],
                ..Default::default()
            },
        ),
        (
            "tool_call",
            ChatRequest {
                messages: vec![Message::user("Read src/main.rs.")],
                tools: vec![tool("read")],
                ..Default::default()
            },
        ),
        (
            "parallel_tools",
            ChatRequest {
                messages: vec![Message::user("Read a.rs and b.rs at the same time.")],
                tools: vec![tool("read")],
                parallel_tools: Some(true),
                ..Default::default()
            },
        ),
    ];
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/chat/recorded");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, mut req) in cases {
        req.model = model.clone();
        let body = adapter.body(&req).unwrap();
        let resp = client
            .execute(adapter.build_request(&req, &body).unwrap())
            .await
            .unwrap();
        let text = key.redact(&resp.text().await.unwrap());
        std::fs::write(dir.join(format!("{name}.sse")), text).unwrap();
    }
}
