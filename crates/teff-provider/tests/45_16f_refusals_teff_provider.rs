//! Provider refusals end with `; next: <step>` and keep their reason, status mapping and error kinds.

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::json;
use support::{Reply, Server};
use teff_provider::catalogue::Catalogue;
use teff_provider::decisions::{DecisionsClient, DecisionsRequest, WireQuestion};
use teff_provider::keys::{KeyVault, OsVault, Secret};
use teff_provider::model_list::{self, ListFile};
use teff_provider::{ProviderEntry, ProviderError, Registry};

const REQUEST: &str = include_str!("fixtures/decisions/request.json");

const EMPTY_KEY_NEXT: &str = "enter the key again, or set it in an environment variable";
const UNSAFE_ID_NEXT: &str = "use an id of letters, digits, - and _";
const DECISIONS_NEXT: &str = "check the judge model and base URL in the provider settings, then retry";

fn catalogue(base: &str) -> Catalogue {
    serde_json::from_value(json!({"source":"fixture","providers":[{
        "id":"fixture","name":"Fixture","base_url":base,"key_env":[],"format":"chat_completions","local":true,
        "models":[{"id":"judge","context":8000,"max_output":100,"output_modalities":["decisions"]}]
    }]})).unwrap()
}

fn entry(base: &str) -> ProviderEntry {
    Registry::from_catalogue(&catalogue(base), &BTreeMap::new())
        .unwrap()
        .provider("fixture")
        .unwrap()
        .clone()
}

fn request() -> DecisionsRequest {
    let value: serde_json::Value = serde_json::from_str(REQUEST).unwrap();
    let mut questions = Vec::new();
    for name in ["q0", "q1", "q2"] {
        let q = &value["questions"][name];
        questions.push(WireQuestion {
            name: name.into(),
            kind: serde_json::from_value(q["type"].clone()).unwrap(),
            instructions: q["instructions"].as_str().unwrap().into(),
            criteria: q["criteria"]
                .as_object()
                .map(|c| c.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap().into())).collect())
                .unwrap_or_default(),
        });
    }
    DecisionsRequest {
        model: "judge".into(),
        state: vec![("card".into(), "The change is small.".into()), ("context".into(), "project: fixture".into())],
        questions,
    }
}

/// A folder under the system temp dir, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("teff-refusals-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The error a decisions request meets when the server answers `status`.
async fn failure(status: u16) -> ProviderError {
    let server = Server::start(vec![Reply::status(status, "{}")]).await;
    let client = DecisionsClient::new(Duration::from_secs(5)).unwrap();
    let url = format!("{}/decisions", server.base);
    match client.decide(&entry(&server.base), None, &url, &request()).await {
        Err(error) => error,
        Ok(_) => panic!("the request for status {status} succeeded"),
    }
}

fn empty_key_error() -> String {
    let scratch = Scratch::new();
    let vault = OsVault::new(scratch.path().join("credentials.json"));
    vault.set("p", &Secret::new("  ")).unwrap_err()
}

fn unsafe_id_error() -> std::io::Error {
    let scratch = Scratch::new();
    let file = ListFile { fetched_at: 1, models: vec!["m".into()] };
    model_list::write(scratch.path(), "a/b", &file).unwrap_err()
}

fn bad_request_message(error: ProviderError) -> String {
    match error {
        ProviderError::BadRequest { message } => message,
        other => panic!("expected a bad request, got {other:?}"),
    }
}

#[test]
fn an_empty_key_names_a_next_step() {
    let text = empty_key_error();
    assert!(text.ends_with(&format!("; next: {EMPTY_KEY_NEXT}")), "{text}");
}

#[test]
fn an_unsafe_provider_id_names_a_next_step() {
    let error = unsafe_id_error();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    let text = error.to_string();
    assert!(text.ends_with(&format!("; next: {UNSAFE_ID_NEXT}")), "{text}");
}

#[tokio::test]
async fn a_refused_decisions_request_names_a_next_step() {
    let message = bad_request_message(failure(400).await);
    assert!(message.ends_with(&format!("; next: {DECISIONS_NEXT}")), "{message}");
}

#[tokio::test]
async fn the_reason_before_next_is_unchanged() {
    let empty = empty_key_error();
    let unsafe_id = unsafe_id_error().to_string();
    let refused = bad_request_message(failure(400).await);
    for (text, reason, step) in [
        (empty, "the key is empty", EMPTY_KEY_NEXT),
        (unsafe_id, "provider id is not a file name", UNSAFE_ID_NEXT),
        (refused, "decisions request refused", DECISIONS_NEXT),
    ] {
        let (before, after) = text.split_once("; next: ").unwrap_or_else(|| panic!("no next step in `{text}`"));
        assert_eq!(before, reason);
        assert_eq!(after, step);
        assert!(after.chars().count() <= 160, "{after}");
        assert!(!text.contains('\n'), "{text}");
    }
}

#[tokio::test]
async fn other_provider_errors_are_unchanged() {
    assert_eq!(failure(401).await, ProviderError::Auth);
    assert!(matches!(failure(429).await, ProviderError::RateLimited { .. }));
    assert_eq!(failure(500).await, ProviderError::Server { status: 500 });
}
