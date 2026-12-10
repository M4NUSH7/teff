//! Provider model lists: the fetch against the local replay server, the cache file and the
//! registry merge.

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use support::{Reply, Server};
use teff_provider::catalogue::embedded;
use teff_provider::model_list::{self, ListFile, STALE_AFTER_SECS};
use teff_provider::provider::ModelSettings;
use teff_provider::{
    Price, ProviderEntry, ProviderError, ProviderSettings, Registry, Secret, WireFormat,
};

const T: Duration = Duration::from_secs(5);
const SONNET: &str = "anthropic/claude-sonnet-4.6";

/// A scratch cache folder, removed on drop.
struct Cache(PathBuf);

impl Cache {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("teff-model-list-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Cache(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Cache {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A custom provider `id` at the local server.
fn entry(id: &str, server: &Server) -> ProviderEntry {
    let settings = BTreeMap::from([(
        id.to_string(),
        ProviderSettings {
            base_url: Some(server.base.clone()),
            format: Some(WireFormat::ChatCompletions),
            ..Default::default()
        },
    )]);
    Registry::from_catalogue(embedded(), &settings)
        .unwrap()
        .provider(id)
        .unwrap()
        .clone()
}

// ---- fetch ----

#[tokio::test]
async fn fetch_sorts_and_de_duplicates_and_refresh_writes_the_cache() {
    let server = Server::start(vec![Reply::status(200, r#"{"data":[{"id":"b"},{"id":"a"},{"id":"b"}]}"#)]).await;
    let cache = Cache::new("fetch");
    let custom = entry("mine", &server);
    let key = Secret::new("sk-test-key");

    assert_eq!(model_list::fetch(&custom, Some(&key), T).await.unwrap(), ["a", "b"]);
    assert_eq!(server.requests()[0].path, "/v1/models");

    let out = model_list::refresh(cache.path(), &custom, Some(&key), T, 1_000).await.unwrap();
    assert_eq!(out.models, ["a", "b"]);
    assert!(out.changed, "no list was cached before");
    let file = model_list::cached(cache.path(), "mine").unwrap();
    assert_eq!(file, ListFile { fetched_at: 1_000, models: vec!["a".into(), "b".into()] });
    let text = std::fs::read_to_string(model_list::path(cache.path(), "mine")).unwrap();
    assert!(!text.contains("sk-test-key"), "the key never reaches the cache file");
    assert!(!model_list::path(cache.path(), "mine").with_extension("tmp").exists());

    let again = model_list::refresh(cache.path(), &custom, Some(&key), T, 2_000).await.unwrap();
    assert!(!again.changed, "same ids");
    assert_eq!(model_list::cached(cache.path(), "mine").unwrap().fetched_at, 2_000);
}

#[tokio::test]
async fn an_empty_list_an_error_and_a_body_that_is_not_a_list_leave_the_cache_alone() {
    let cache = Cache::new("failures");
    let old = ListFile { fetched_at: 7, models: vec!["keep".into()] };
    let replies = [
        Reply::status(200, r#"{"data":[]}"#),
        Reply::status(401, r#"{"error":"no"}"#),
        Reply::status(200, r#"{"models":"nope"}"#),
        Reply::status(200, "this is not json"),
    ];
    for (n, reply) in replies.into_iter().enumerate() {
        let server = Server::start(vec![reply]).await;
        let custom = entry("mine", &server);
        model_list::write(cache.path(), "mine", &old).unwrap();
        let before = std::fs::read(model_list::path(cache.path(), "mine")).unwrap();

        let result = model_list::refresh(cache.path(), &custom, None, T, 9_999).await;
        assert!(result.is_err(), "reply {n} must fail");
        assert_eq!(
            std::fs::read(model_list::path(cache.path(), "mine")).unwrap(),
            before,
            "reply {n} left the cached file as it was"
        );
    }
}

#[tokio::test]
async fn a_server_error_fails_and_keeps_the_cache() {
    let server = Server::start(vec![Reply::status(500, "{}")]).await;
    let cache = Cache::new("server-error");
    let old = ListFile { fetched_at: 7, models: vec!["keep".into()] };
    model_list::write(cache.path(), "mine", &old).unwrap();
    let custom = entry("mine", &server);
    let err = model_list::refresh(cache.path(), &custom, None, Duration::from_secs(20), 9).await.unwrap_err();
    assert!(matches!(err, ProviderError::Server { status: 500 }), "{err:?}");
    assert_eq!(model_list::cached(cache.path(), "mine"), Some(old));
}

// ---- the cache file ----

#[test]
fn the_cache_round_trips_and_goes_stale_after_24_hours() {
    let cache = Cache::new("round-trip");
    assert_eq!(model_list::cached(cache.path(), "p"), None);
    let file = ListFile { fetched_at: 1_000, models: vec!["x".into(), "y".into()] };
    model_list::write(cache.path(), "p", &file).unwrap();
    assert_eq!(model_list::cached(cache.path(), "p"), Some(file.clone()));
    assert_eq!(
        model_list::path(cache.path(), "p"),
        cache.path().join("models").join("p.json")
    );
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(model_list::path(cache.path(), "p")).unwrap()).unwrap();
    assert_eq!(raw, serde_json::json!({"fetched_at": 1000, "models": ["x", "y"]}));

    assert!(!model_list::is_stale(&file, 1_000));
    assert!(!model_list::is_stale(&file, 1_000 + STALE_AFTER_SECS), "exactly 24 h is not past it");
    assert!(model_list::is_stale(&file, 1_000 + STALE_AFTER_SECS + 1));
    assert!(!model_list::is_stale(&file, 10), "a clock before the fetch is not stale");
}

#[test]
fn an_unreadable_cache_file_is_absent() {
    let cache = Cache::new("unreadable");
    let target = model_list::path(cache.path(), "p");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    for text in ["", "not json", r#"{"fetched_at":"x","models":[]}"#, r#"{"fetched_at":1,"models":[]}"#] {
        std::fs::write(&target, text).unwrap();
        assert_eq!(model_list::cached(cache.path(), "p"), None, "{text:?}");
    }
    assert!(model_list::all_cached(cache.path()).is_empty());
    assert_eq!(model_list::cached(cache.path(), "../p"), None, "an id is a file name");
}

// ---- registry merge ----

fn write_list(cache: &Cache, id: &str, models: &[&str]) {
    let file = ListFile { fetched_at: 1, models: models.iter().map(|m| m.to_string()).collect() };
    model_list::write(cache.path(), id, &file).unwrap();
}

#[test]
fn listed_ids_replace_the_catalogue_rows_and_keep_metadata_where_ids_match() {
    let cache = Cache::new("merge");
    write_list(&cache, "openrouter", &[SONNET, "vendor/not-in-the-catalogue"]);
    let stock = Registry::from_catalogue(embedded(), &BTreeMap::new()).unwrap();
    let catalogue_row = stock.model("openrouter", SONNET).unwrap().clone();
    assert!(stock.provider("openrouter").unwrap().models.len() > 2);

    let reg = Registry::load(cache.path(), &BTreeMap::new()).unwrap();
    let or = reg.provider("openrouter").unwrap();
    let ids: Vec<&str> = or.models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, [SONNET, "vendor/not-in-the-catalogue"], "other catalogue rows are dropped");
    let sonnet = or.model(SONNET).unwrap();
    assert_eq!(sonnet.price, catalogue_row.price);
    assert_eq!(sonnet.context, catalogue_row.context);
    assert!(sonnet.price.is_some() && sonnet.context > 0);
    assert!(sonnet.caps.cache_breakpoints);
    let unknown = or.model("vendor/not-in-the-catalogue").unwrap();
    assert_eq!((unknown.context, unknown.price), (0, None));
    assert!(unknown.caps.tools);
    assert_eq!(unknown, &or.model_or_default("vendor/not-in-the-catalogue"));
}

#[test]
fn a_provider_without_a_cached_list_keeps_its_catalogue_rows() {
    let cache = Cache::new("no-list");
    write_list(&cache, "openrouter", &[SONNET]);
    let stock = Registry::from_catalogue(embedded(), &BTreeMap::new()).unwrap();
    let reg = Registry::load(cache.path(), &BTreeMap::new()).unwrap();
    for id in ["deepseek", "anthropic"] {
        assert_eq!(reg.provider(id), stock.provider(id), "{id}");
        assert!(!stock.provider(id).unwrap().models.is_empty());
    }
    let none = Cache::new("empty-cache");
    let plain = Registry::load(none.path(), &BTreeMap::new()).unwrap();
    assert_eq!(plain.provider("openrouter"), stock.provider("openrouter"));
}

#[test]
fn settings_apply_after_the_list() {
    let cache = Cache::new("overrides");
    write_list(&cache, "openrouter", &[SONNET, "vendor/new"]);
    let price = Price { input: 1.0, output: 2.0, cache_read: None, cache_write: None };
    let settings = BTreeMap::from([(
        "openrouter".to_string(),
        ProviderSettings {
            models: BTreeMap::from([
                ("vendor/new".to_string(), ModelSettings { price: Some(price), context: Some(4321), image_input: None }),
                // Not in the list: an explicit override still adds it, as before.
                ("vendor/extra".to_string(), ModelSettings { context: Some(55), ..Default::default() }),
            ]),
            ..Default::default()
        },
    )]);
    let reg = Registry::load(cache.path(), &settings).unwrap();
    let new = reg.model("openrouter", "vendor/new").unwrap();
    assert_eq!((new.price, new.context), (Some(price), 4321));
    assert_eq!(reg.model("openrouter", "vendor/extra").unwrap().context, 55);
    let ids: Vec<&str> =
        reg.provider("openrouter").unwrap().models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, [SONNET, "vendor/new", "vendor/extra"]);
}

#[test]
fn a_custom_provider_takes_its_list_and_a_list_for_nobody_is_ignored() {
    let cache = Cache::new("custom");
    write_list(&cache, "mine", &["m1", "m2"]);
    write_list(&cache, "nobody", &["z"]);
    let settings = BTreeMap::from([(
        "mine".to_string(),
        ProviderSettings {
            base_url: Some("http://127.0.0.1:9/v1".into()),
            format: Some(WireFormat::ChatCompletions),
            ..Default::default()
        },
    )]);
    let reg = Registry::load(cache.path(), &settings).unwrap();
    let ids: Vec<&str> = reg.provider("mine").unwrap().models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["m1", "m2"]);
    assert!(reg.provider("nobody").is_none());
}
