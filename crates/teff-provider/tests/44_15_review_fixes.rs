mod support;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;
use support::{Reply, Server};
use teff_provider::catalogue::Catalogue;
use teff_provider::gemini_decision::*;
use teff_provider::keys::{KeyStore, KeyVault, KeychainBackend, OsVault};
use teff_provider::{ProviderEntry, Registry, Secret};

const K1: &str = "sk-fixture-first-key-0001";
const K2: &str = "sk-fixture-second-key-0002";

/// A keychain in memory; `block` is created as a folder on every write, so the file cannot be written there.
#[derive(Clone, Default)]
struct FakeKeychain {
    entries: Arc<Mutex<BTreeMap<String, String>>>,
    block: Option<PathBuf>,
}

impl FakeKeychain {
    fn accounts(&self) -> Vec<String> {
        self.entries.lock().unwrap().keys().cloned().collect()
    }
}

impl KeychainBackend for FakeKeychain {
    fn get(&self, account: &str) -> Option<String> {
        self.entries.lock().unwrap().get(account).cloned()
    }

    fn set(&self, account: &str, key: &str) -> Result<(), String> {
        if let Some(path) = &self.block {
            std::fs::create_dir_all(path).unwrap();
        }
        self.entries.lock().unwrap().insert(account.into(), key.into());
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<bool, String> {
        Ok(self.entries.lock().unwrap().remove(account).is_some())
    }
}

/// A folder under the system temp dir, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("teff-review-fixes-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn file(&self) -> PathBuf {
        self.0.join("home").join("credentials.json")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn vault(scratch: &Scratch, keychain: &FakeKeychain) -> OsVault {
    OsVault::with_keychain(scratch.file(), Box::new(keychain.clone()))
}

/// `p:default` and `p:work` stored, then the index overwritten with text that is not JSON.
fn damaged(scratch: &Scratch, keychain: &FakeKeychain) -> OsVault {
    let vault = vault(scratch, keychain);
    vault.set_named("p", "default", &Secret::new(K1)).unwrap();
    vault.set_named("p", "work", &Secret::new(K2)).unwrap();
    std::fs::create_dir_all(vault.names_file().parent().unwrap()).unwrap();
    std::fs::write(vault.names_file(), "not json").unwrap();
    vault
}

#[test]
fn damaged_index_keeps_the_key_on_delete_named() {
    let scratch = Scratch::new();
    let keychain = FakeKeychain::default();
    let vault = damaged(&scratch, &keychain);
    assert!(vault.delete_named("p", "work").is_err());
    assert_eq!(keychain.accounts(), ["p:default", "p:work"]);
}

#[test]
fn damaged_index_gives_no_key() {
    let scratch = Scratch::new();
    let vault = damaged(&scratch, &FakeKeychain::default());
    assert_eq!(KeyStore::get(&vault, "p"), None);
}

#[test]
fn failed_index_write_removes_the_new_key() {
    let scratch = Scratch::new();
    let index = vault(&scratch, &FakeKeychain::default()).names_file();
    let keychain = FakeKeychain { block: Some(index), ..Default::default() };
    let vault = vault(&scratch, &keychain);
    let error = vault.set_named("p", "default", &Secret::new(K1)).unwrap_err();
    assert!(error.starts_with("writing "), "{error}");
    assert!(keychain.accounts().is_empty(), "{:?}", keychain.accounts());
}

fn entry(base: &str) -> ProviderEntry {
    let catalogue: Catalogue = serde_json::from_value(json!({"source":"fixture","providers":[{
        "id":"fixture","name":"Fixture","base_url":base,"key_env":[],"format":"gemini","local":true,"models":[]
    }]}))
    .unwrap();
    Registry::from_catalogue(&catalogue, &BTreeMap::new()).unwrap().provider("fixture").unwrap().clone()
}

async fn decide(body: &str, req: &GeminiRequest) -> (Result<GeminiReply, GeminiError>, Server) {
    let server = Server::start(vec![Reply::status(200, body)]).await;
    let client = GeminiClient::new().unwrap();
    let result = client
        .decide(&entry(&server.base), Some(&Secret::new(K1)), req, Duration::from_secs(5))
        .await;
    (result, server)
}

fn choice(key: &str) -> (String, GeminiQuestion) {
    let options = vec![("a".to_string(), "red".to_string()), ("b".to_string(), "green".to_string())];
    (key.to_string(), GeminiQuestion::Choice { instructions: "Pick.".into(), options })
}

fn score(key: &str) -> (String, GeminiQuestion) {
    let levels = vec!["low".to_string(), "high".to_string()];
    (key.to_string(), GeminiQuestion::Score { instructions: "Rate it.".into(), levels })
}

#[tokio::test]
async fn choice_and_score_outside_zero_one_are_absent() {
    let req = GeminiRequest {
        model: "gemini-decision-1".into(),
        input: vec!["Card".into()],
        questions: vec![choice("c"), score("array"), score("object"), choice("edge"), score("full")],
    };
    let body = json!({"answers": {
        "c": {"type": "choice", "probabilities": {"a": 1.4, "b": -0.4}},
        "array": {"type": "score", "probabilities": [1.2, 0.0]},
        "object": {"type": "score", "probabilities": {"0": -0.2, "1": 1.0}},
        "edge": {"type": "choice", "probabilities": {"a": 1.0, "b": 0.0}},
        "full": {"type": "score", "probabilities": [0.0, 1.0]},
    }})
    .to_string();
    let (result, _server) = decide(&body, &req).await;
    let answers = result.unwrap().answers;
    assert_eq!(answers.keys().collect::<Vec<_>>(), ["edge", "full"]);
}

#[tokio::test]
async fn invalid_request_is_refused_before_sending() {
    let req = GeminiRequest { model: "gemini-decision-1".into(), input: vec!["Card".into()], questions: vec![choice("q1"), choice("q1")] };
    let (result, server) = decide(r#"{"answers":{}}"#, &req).await;
    assert_eq!(result, Err(GeminiError::BadRequest));
    assert!(server.requests().is_empty());
}
