use crate::provider_support as support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::json;
use support::{Reply, Server};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::engine::EngineBuilder;
use teff_core::gate::DecisionSink;
use teff_core::judge_discover::PickFn;
use teff_core::judge_source::{
    self, CACHE_FILE, CacheFile, Deps, FAIL_TTL_S, Inputs, NO_SOURCE_WARNING, OK_TTL_S,
    PromptStart, Why, key_tag, pin_from, read_cache,
};
use teff_gate::ask::Asker;
use teff_gate::judge::JudgeMode;
use teff_provider::catalogue::Catalogue;
use teff_provider::decision_family::ListEntry;
use teff_provider::decisions::{DecisionsData, Family, Picked};
use teff_provider::model_list::ListFile;
use teff_provider::probe::CapabilityFile;
use teff_provider::{ProviderEntry, Secret};
use teff_store::{Db, TeffHome};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

const OK: &str = include_str!("../../../teff-provider/tests/fixtures/decisions/probe.json");
const BAD_SUM: &str = r#"{"model":"m","answers":{"q0":{"type":"choice","probabilities":{"0_blue":0.9,"1_green":0.9}},"q1":{"type":"noul","noul":0.9}}}"#;
const ORDER: [&str; 3] = ["vercel", "openrouter", "typesafe"];

fn ok() -> Reply {
    Reply::status(200, OK)
}
fn denied() -> Reply {
    Reply::status(401, "{}")
}

/// The highest `<family>[-<digits.dots>]` or `-latest` id of the list.
fn fake_pick() -> PickFn {
    Arc::new(|family: Family, entries: &[ListEntry]| -> Option<Picked> {
        entries
            .iter()
            .filter_map(|e| {
                let tail = e.id.rsplit('/').next()?.to_ascii_lowercase();
                let tail = tail.strip_prefix(family.as_str())?;
                let version = match tail {
                    "" | "-latest" => "",
                    t => t.strip_prefix('-').filter(|v| v.split('.').all(|p| p.parse::<u32>().is_ok()))?,
                };
                Some(Picked { id: e.id.clone(), family, version: version.to_string(), alias: tail == "-latest" })
            })
            .max_by_key(|p| p.version.split('.').map(|n| n.parse::<u32>().unwrap_or(0)).collect::<Vec<_>>())
    })
}

/// The cached model list of each provider the picks read.
fn write_lists(cache_dir: &std::path::Path) {
    for (id, model) in [("openrouter", "typesafe/jev-1.14"), ("vercel", "typesafe-ai/jev"), ("typesafe", "jev-latest")] {
        let file = ListFile { fetched_at: 1, models: vec![model.to_string()] };
        teff_provider::model_list::write(cache_dir, id, &file).unwrap();
    }
}

fn catalogue(bases: &[String]) -> Catalogue {
    let providers: Vec<_> = ORDER
        .iter()
        .zip(bases)
        .map(|(id, base)| {
            json!({
                "id": id, "name": id, "base_url": base, "key_env": [format!("{}_KEY", id.to_uppercase())],
                "format": "chat_completions", "local": false, "models": []
            })
        })
        .collect();
    serde_json::from_value(json!({"source": "fixture", "providers": providers})).unwrap()
}

fn settings(source: &str, judge: &[&str]) -> Settings {
    let mut config = Config::default();
    config.judge.timeout_ms = 2000;
    config.judge.provider = source.into();
    let workflow: Workflow =
        serde_json::from_value(json!({"roles": {"judge": judge}})).unwrap();
    Settings {
        config,
        workflow,
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: vec![],
    }
}

fn secret_of(id: &str) -> String {
    format!("secret-{id}")
}

type Keys = Arc<dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync>;

fn keys_for(ids: &'static [&'static str]) -> Keys {
    Arc::new(move |e| ids.contains(&e.id.as_str()).then(|| Secret::new(secret_of(&e.id))))
}

struct Rig {
    servers: Vec<Server>,
    _dir: tempfile::TempDir,
    deps: Deps,
}

impl Rig {
    async fn new(replies: [Reply; 3]) -> Rig {
        let mut servers = Vec::new();
        for reply in replies {
            servers.push(Server::start(vec![reply]).await);
        }
        let bases: Vec<String> = servers.iter().map(|s| s.base.clone()).collect();
        let dir = tempfile::tempdir().unwrap();
        let deps = Deps {
            catalogue: catalogue(&bases),
            caps: CapabilityFile::default(),
            data: DecisionsData::default(),
            cache_dir: dir.path().join("cache"),
            key: keys_for(&["openrouter", "vercel", "typesafe"]),
            row_key: Arc::new(|_| None),
            pick: fake_pick(),
            now: Arc::new(|| 1_000_000),
        };
        write_lists(&deps.cache_dir);
        Rig { servers, _dir: dir, deps }
    }

    fn counts(&self) -> Vec<usize> {
        self.servers.iter().map(|s| s.requests().len()).collect()
    }

    fn cache_text(&self) -> Option<String> {
        std::fs::read_to_string(self.deps.cache_dir.join(CACHE_FILE)).ok()
    }

    async fn resolve(&self, settings: &Settings, now: u64) -> judge_source::Resolution {
        self.resolve_with(settings, now, false).await
    }

    async fn resolve_with(
        &self,
        settings: &Settings,
        now: u64,
        force: bool,
    ) -> judge_source::Resolution {
        let pin = pin_from(settings);
        let mut inputs: Inputs<'_> = self.deps.inputs(settings, pin, force);
        inputs.now = now;
        judge_source::resolve(&inputs).await
    }
}

/// The outcomes of the providers the fixture catalogue serves, in the list's order.
fn outcomes(r: &judge_source::Resolution) -> Vec<String> {
    r.tried.iter().filter(|t| ORDER.contains(&t.provider.as_str())).map(|t| t.outcome.to_string()).collect()
}

fn chosen(r: &judge_source::Resolution) -> Option<String> {
    r.chosen.as_ref().map(|c| c.label())
}

#[tokio::test]
async fn the_first_valid_source_wins_and_the_others_get_no_request() {
    let rig = Rig::new([ok(), ok(), ok()]).await;
    let r = rig.resolve(&settings("auto", &[]), 1000).await;
    assert_eq!(chosen(&r).as_deref(), Some("vercel/typesafe-ai/jev"));
    assert_eq!(r.why, Why::Auto);
    assert_eq!(rig.counts(), [1, 0, 0]);
    assert_eq!(outcomes(&r), ["ok", "skipped", "skipped"]);
    let seen = rig.servers[0].requests();
    assert_eq!(seen[0].path, "/typesafe/v1/systemone");
    assert_eq!(seen[0].header("authorization"), Some("Bearer secret-vercel"));
}

#[tokio::test]
async fn a_source_that_answers_401_hands_over_to_the_next() {
    let rig = Rig::new([denied(), ok(), ok()]).await;
    let r = rig.resolve(&settings("auto", &[]), 1000).await;
    assert_eq!(chosen(&r).as_deref(), Some("openrouter/typesafe/jev-1.14"));
    assert_eq!(rig.counts(), [1, 1, 0]);
    assert_eq!(outcomes(&r), ["failed: auth", "ok", "skipped"]);
    assert_eq!(rig.servers[1].requests()[0].path, "/api/alpha/decisions");
}

#[tokio::test]
async fn labels_that_do_not_sum_to_one_hand_over_to_the_next() {
    let rig = Rig::new([Reply::status(200, BAD_SUM), ok(), ok()]).await;
    let r = rig.resolve(&settings("auto", &[]), 1000).await;
    assert_eq!(chosen(&r).as_deref(), Some("openrouter/typesafe/jev-1.14"));
    assert!(outcomes(&r)[0].starts_with("failed: expected labelled probabilities"));
    assert_eq!(rig.counts(), [1, 1, 0]);
}

#[tokio::test]
async fn no_valid_source_gives_no_choice_and_a_failed_list() {
    let rig = Rig::new([denied(), Reply::status(500, "{}"), Reply::status(200, BAD_SUM)]).await;
    let r = rig.resolve(&settings("auto", &[]), 1000).await;
    assert!(r.chosen.is_none());
    assert_eq!(rig.counts(), [1, 1, 1]);
    let out = outcomes(&r);
    assert_eq!(out.len(), 3);
    assert!(out.iter().all(|o| o.starts_with("failed: ")), "{out:?}");
    assert_eq!(out[0], "failed: auth");
    assert_eq!(out[1], "failed: server error 500");
}

#[tokio::test]
async fn a_source_without_a_key_is_never_contacted() {
    let mut rig = Rig::new([ok(), ok(), ok()]).await;
    rig.deps.key = keys_for(&["openrouter", "typesafe"]);
    let r = rig.resolve(&settings("auto", &[]), 1000).await;
    assert_eq!(chosen(&r).as_deref(), Some("openrouter/typesafe/jev-1.14"));
    assert_eq!(rig.counts(), [0, 1, 0]);
    assert_eq!(outcomes(&r), ["no key", "ok", "skipped"]);
    rig.deps.key = keys_for(&[]);
    let none = rig.resolve_with(&settings("auto", &[]), 1000, true).await;
    assert!(none.chosen.is_none());
    assert_eq!(outcomes(&none), ["no key", "no key", "no key"]);
    assert_eq!(rig.counts(), [0, 1, 0]);
    assert!(rig.cache_text().unwrap().contains("openrouter"), "a run with no key to try keeps the cache");
}

#[tokio::test]
async fn a_pinned_source_does_not_fall_through() {
    let rig = Rig::new([ok(), denied(), ok()]).await;
    let r = rig.resolve(&settings("openrouter", &[]), 1000).await;
    assert!(r.chosen.is_none());
    assert_eq!(r.why, Why::Pinned);
    assert_eq!(rig.counts(), [0, 1, 0]);
    assert_eq!(outcomes(&r), ["failed: auth"]);

    let good = Rig::new([denied(), ok(), denied()]).await;
    let r = good.resolve(&settings("openrouter", &[]), 1000).await;
    assert_eq!(chosen(&r).as_deref(), Some("openrouter/typesafe/jev-1.14"));
    assert_eq!(good.counts(), [0, 1, 0]);
}

#[tokio::test]
async fn an_explicit_judge_list_wins_and_makes_no_request() {
    let rig = Rig::new([ok(), ok(), ok()]).await;
    let r = rig.resolve(&settings("auto", &["openrouter/some-model"]), 1000).await;
    assert_eq!(r.why, Why::Explicit);
    assert!(r.chosen.is_none() && r.tried.is_empty());
    assert_eq!(rig.counts(), [0, 0, 0]);
    assert!(rig.cache_text().is_none());
}

#[tokio::test]
async fn only_the_picked_model_of_the_cached_list_is_probed() {
    let rig = Rig::new([denied(), ok(), ok()]).await;
    let models = ["plain", "jev-1", "Jev-2", "other", "jev-3", "jev-4"].map(String::from).to_vec();
    teff_provider::model_list::write(&rig.deps.cache_dir, "vercel", &ListFile { fetched_at: 1, models }).unwrap();
    let r = rig.resolve(&settings("vercel", &[]), 1000).await;
    assert!(r.chosen.is_none());
    let asked: Vec<String> = rig.servers[0]
        .requests()
        .iter()
        .map(|q| q.json()["model"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(asked, ["jev-4"]);
    assert_eq!(&rig.counts()[1..], &[0, 0]);
}

#[tokio::test]
async fn a_fresh_success_makes_no_request_and_a_stale_one_probes() {
    let rig = Rig::new([ok(), ok(), ok()]).await;
    let s = settings("auto", &[]);
    rig.resolve(&s, 1000).await;
    assert_eq!(rig.counts(), [1, 0, 0]);
    let again = rig.resolve(&s, 1000 + OK_TTL_S - 1).await;
    assert!(again.cached);
    assert_eq!(chosen(&again).as_deref(), Some("vercel/typesafe-ai/jev"));
    assert_eq!(rig.counts(), [1, 0, 0], "a success under 24 h old is not probed again");
    let stale = rig.resolve(&s, 1000 + OK_TTL_S).await;
    assert!(!stale.cached);
    assert_eq!(rig.counts(), [2, 0, 0]);
}

#[tokio::test]
async fn a_failure_is_reused_for_ten_minutes() {
    let rig = Rig::new([denied(), denied(), denied()]).await;
    let s = settings("auto", &[]);
    rig.resolve(&s, 1000).await;
    assert_eq!(rig.counts(), [1, 1, 1]);
    let again = rig.resolve(&s, 1000 + FAIL_TTL_S - 1).await;
    assert!(again.cached && again.chosen.is_none());
    assert_eq!(rig.counts(), [1, 1, 1]);
    rig.resolve(&s, 1000 + FAIL_TTL_S).await;
    assert_eq!(rig.counts(), [2, 2, 2]);
}

#[tokio::test]
async fn a_changed_key_a_changed_pin_or_a_dropped_source_probes_again() {
    let mut rig = Rig::new([ok(), ok(), ok()]).await;
    let s = settings("auto", &[]);
    rig.resolve(&s, 1000).await;
    assert_eq!(rig.counts(), [1, 0, 0]);

    let current = Arc::new(Mutex::new("one".to_string()));
    let seen = current.clone();
    rig.deps.key = Arc::new(move |e| {
        (e.id == "vercel").then(|| Secret::new(seen.lock().unwrap().clone()))
    });
    rig.resolve(&s, 1001).await;
    assert_eq!(rig.counts(), [2, 0, 0], "the first key is new to this cache");
    rig.resolve(&s, 1002).await;
    assert_eq!(rig.counts(), [2, 0, 0]);
    *current.lock().unwrap() = "two".into();
    rig.resolve(&s, 1003).await;
    assert_eq!(rig.counts(), [3, 0, 0], "a different key is probed again");

    rig.deps.key = keys_for(&["openrouter", "vercel", "typesafe"]);
    rig.resolve(&s, 1004).await;
    assert_eq!(rig.counts(), [4, 0, 0]);
    rig.resolve(&settings("openrouter", &[]), 1005).await;
    assert_eq!(rig.counts(), [4, 1, 0], "a different judge.provider probes");
    rig.resolve(&settings("openrouter", &[]), 1006).await;
    assert_eq!(rig.counts(), [4, 1, 0]);

    rig.resolve(&s, 1007).await;
    assert_eq!(rig.counts(), [5, 1, 0]);
    rig.deps.key = keys_for(&["openrouter", "typesafe"]);
    rig.resolve(&s, 1008).await;
    assert_eq!(rig.counts(), [5, 2, 0], "a cached source that lost its key probes the next");
    rig.resolve_with(&s, 1009, true).await;
    assert_eq!(rig.counts(), [5, 3, 0], "forcing probes");
}

#[tokio::test]
async fn the_cache_file_holds_the_key_tag_and_never_the_key() {
    let rig = Rig::new([denied(), ok(), ok()]).await;
    rig.resolve(&settings("auto", &[]), 4242).await;
    let text = rig.cache_text().unwrap();
    for id in ORDER {
        assert!(!text.contains(&secret_of(id)), "{text}");
    }
    let file: CacheFile = read_cache(&rig.deps.cache_dir).unwrap();
    assert_eq!(
        file,
        CacheFile {
            provider: "openrouter".into(),
            model: "typesafe/jev-1.14".into(),
            path: Some("/api/alpha/decisions".into()),
            ok: true,
            probed_at: 4242,
            key_tag: key_tag(&[&secret_of("openrouter")]),
            pinned: false,
        }
    );
    assert_eq!(file.key_tag.len(), 8);
    assert!(file.key_tag.chars().all(|c| c.is_ascii_hexdigit()));
    let failed = Rig::new([denied(), denied(), denied()]).await;
    failed.resolve(&settings("auto", &[]), 1).await;
    let text = failed.cache_text().unwrap();
    assert!(ORDER.iter().all(|id| !text.contains(&secret_of(id))), "{text}");
}

#[tokio::test]
async fn an_unreadable_cache_reads_as_absent() {
    let rig = Rig::new([ok(), ok(), ok()]).await;
    std::fs::create_dir_all(&rig.deps.cache_dir).unwrap();
    std::fs::write(rig.deps.cache_dir.join(CACHE_FILE), "{ not json").unwrap();
    assert!(read_cache(&rig.deps.cache_dir).is_none());
    let r = rig.resolve(&settings("auto", &[]), 1000).await;
    assert!(r.chosen.is_some() && !r.cached);
    assert_eq!(rig.counts(), [1, 0, 0]);
}

// ---- install ----

struct Session {
    _tmp: tempfile::TempDir,
    home: TeffHome,
    prepared: teff_core::session::Prepared,
    db: Arc<Db>,
    sink: Arc<DecisionSink>,
    ask: Arc<Asker>,
    builder: EngineBuilder,
}

impl Session {
    fn new(config: &str, workflow: Option<&str>) -> Session {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("project");
        let home = TeffHome::at(tmp.path().join("home"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(home.root()).unwrap();
        std::fs::write(home.config_toml(), config).unwrap();
        if let Some(workflow) = workflow {
            std::fs::write(home.root().join("workflow.json"), workflow).unwrap();
        }
        let prepared = teff_core::session::prepare_in(home.clone(), &root).unwrap();
        let db = Arc::new(Db::open(&prepared.folder.join("teff.db")).unwrap());
        db.write(|tx| {
            tx.execute("INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('s1','orchestrator','auto','efficient',0,0)", [])?;
            Ok(())
        })
        .unwrap();
        let sink = Arc::new(DecisionSink::new(db.clone()));
        sink.session("s1");
        let ask = Arc::new(Asker::new(
            Arc::new(|text| text.split_whitespace().count()),
            Some(sink.clone()),
        ));
        ask.set_mode(JudgeMode::Auto);
        Session { _tmp: tmp, home, prepared, db, sink, ask, builder: EngineBuilder::new() }
    }

    fn install(&mut self, deps: Deps) {
        let deps = Deps { cache_dir: self.home.cache(), ..deps };
        write_lists(&deps.cache_dir);
        judge_source::install_with(
            &mut self.builder,
            &self.prepared,
            &self.ask,
            &self.sink,
            Arc::new(move || deps.clone()),
        );
    }

    fn set_config(&self, text: &str) {
        std::fs::write(self.home.config_toml(), text).unwrap();
    }

    fn prompt(&self) {
        self.builder.get::<PromptStart>().expect("the prompt hook").refresh();
    }

    fn warnings(&self) -> Vec<String> {
        self.db.flush().unwrap();
        self.db
            .read(|c| {
                let mut statement =
                    c.prepare("SELECT message FROM errors WHERE code='gate_warning'")?;
                Ok(statement.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap()
    }
}

const JUDGE_TOML: &str = "[judge]\ntimeout_ms=400\n";

async fn until(what: &str, done: impl Fn() -> bool) {
    for _ in 0..250 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

async fn quiet(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// A server that accepts connections and never answers; `.0` is its base URL.
async fn silent() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = accepted.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let mut sink = [0u8; 4096];
                while socket.read(&mut sink).await.is_ok_and(|n| n > 0) {}
            });
        }
    });
    (base, accepted)
}

#[tokio::test]
async fn install_returns_at_once_and_makes_no_request_while_the_server_never_answers() {
    let (base, accepted) = silent().await;
    let rig = Rig::new([ok(), ok(), ok()]).await;
    let mut deps = rig.deps.clone();
    deps.catalogue = catalogue(&[base, rig.servers[1].base.clone(), rig.servers[2].base.clone()]);
    deps.key = keys_for(&["vercel"]);
    let mut session = Session::new(JUDGE_TOML, None);
    let started = Instant::now();
    session.install(deps);
    assert!(started.elapsed() < Duration::from_millis(250));
    assert_eq!(accepted.load(Ordering::SeqCst), 0, "install itself sent nothing");
    assert!(!session.ask.has_remote());
    until("the background probe to reach the server", || accepted.load(Ordering::SeqCst) == 1).await;
    until("the single warning", || !session.warnings().is_empty()).await;
    assert_eq!(rig.counts(), [0, 0, 0]);
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn with_the_judge_off_no_request_is_ever_made() {
    let config = "[judge]\nmode='off'\n";
    let rig = Rig::new([ok(), ok(), ok()]).await;
    let mut session = Session::new(config, None);
    session.install(rig.deps.clone());
    session.prompt();
    session.prompt();
    quiet(300).await;
    assert_eq!(rig.counts(), [0, 0, 0], "{config}");
    assert!(!session.ask.has_remote());
    assert!(session.warnings().is_empty());
}

#[tokio::test]
async fn an_explicit_judge_list_starts_no_probe() {
    let rig = Rig::new([ok(), ok(), ok()]).await;
    let mut session = Session::new(JUDGE_TOML, Some(r#"{"roles":{"judge":["openrouter/typesafe/jev-1.14"]}}"#));
    session.install(rig.deps.clone());
    session.prompt();
    quiet(300).await;
    assert_eq!(rig.counts(), [0, 0, 0]);
    assert!(session.warnings().is_empty());
}

#[tokio::test]
async fn judge_turned_on_mid_session_starts_exactly_one_resolution_and_sets_the_remote_tier() {
    let rig = Rig::new([ok(), ok(), ok()]).await;
    let mut session = Session::new("[judge]\nmode='off'\n", None);
    session.install(rig.deps.clone());
    session.prompt();
    quiet(200).await;
    assert_eq!(rig.counts(), [0, 0, 0]);

    session.set_config(JUDGE_TOML);
    session.prompt();
    session.prompt();
    until("the remote tier", || session.ask.has_remote()).await;
    session.prompt();
    quiet(200).await;
    assert_eq!(rig.counts(), [1, 0, 0], "one resolution, one probe");
    assert_eq!(
        session.ask.judge_status().remote,
        Some(("vercel".to_string(), "typesafe-ai/jev".to_string()))
    );
    assert!(session.warnings().is_empty());
    let state = session.builder.get::<judge_source::SourceState>().unwrap();
    assert_eq!(state.in_use().map(|c| c.label()).as_deref(), Some("vercel/typesafe-ai/jev"));
}

#[tokio::test]
async fn a_good_cached_answer_sets_the_remote_tier_inside_install() {
    let rig = Rig::new([ok(), ok(), ok()]).await;
    let mut first = Session::new(JUDGE_TOML, None);
    first.install(rig.deps.clone());
    until("the remote tier", || first.ask.has_remote()).await;
    assert_eq!(rig.counts(), [1, 0, 0]);

    let mut second = Session::new(JUDGE_TOML, None);
    std::fs::create_dir_all(second.home.cache()).unwrap();
    std::fs::copy(first.home.cache().join(CACHE_FILE), second.home.cache().join(CACHE_FILE)).unwrap();
    second.install(rig.deps.clone());
    assert!(second.ask.has_remote(), "no waiting, no request");
    assert_eq!(rig.counts(), [1, 0, 0]);
}

#[tokio::test]
async fn when_no_source_works_one_warning_says_so() {
    let rig = Rig::new([denied(), denied(), denied()]).await;
    let mut session = Session::new(JUDGE_TOML, None);
    session.install(rig.deps.clone());
    until("the warning", || !session.warnings().is_empty()).await;
    session.prompt();
    session.prompt();
    quiet(200).await;
    let warnings = session.warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains(NO_SOURCE_WARNING), "{warnings:?}");
    assert!(!session.ask.has_remote());
}

#[test]
fn the_tag_is_eight_hex_characters_of_the_sha256() {
    // sha256("abc") starts ba7816bf
    assert_eq!(key_tag(&["abc"]), "ba7816bf");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reversed_unsure_band_reaches_the_session_as_a_warning_through_install() {
    use teff_gate::ask::Use;
    use teff_gate::protocol::{Card, Kind, Question};
    let mut session = Session::new(
        "[judge]\ntimeout_ms=400\nunsure_low=0.95\nunsure_high=0.9\n",
        Some(r#"{"roles":{"judge":["lmstudio/m"]}}"#),
    );
    teff_core::judge_privacy::install(&mut session.builder, &session.prepared, &session.ask, &session.sink);
    assert!(session.ask.has_remote());
    let q = Question { kind: Kind::Noul, text: "covered?".into(), options: vec!["no".into(), "yes".into()] };
    session.ask.ask(Use::Coverage, &Card { text: "plan".into() }, std::slice::from_ref(&q));
    session.ask.ask(Use::Coverage, &Card { text: "plan".into() }, &[q]);
    let warnings = session.warnings();
    let band: Vec<_> = warnings.iter().filter(|w| w.contains("unsure band is not 0-1")).collect();
    assert_eq!(band.len(), 1, "one band warning in the session record: {warnings:?}");
}

#[tokio::test]
async fn the_prompt_refresh_carries_judge_cascade_with_no_second_config_hook() {
    let mut session = Session::new("[judge]\n", None);
    teff_core::judge_privacy::install(&mut session.builder, &session.prepared, &session.ask, &session.sink);
    assert!(session.ask.cascade_on());
    session.set_config("[judge]\ncascade=false\n");
    session.builder.get::<teff_core::judge_privacy::JudgeRefresh>().expect("the judge refresh").refresh();
    assert!(!session.ask.cascade_on(), "cascade=false reaches the asker through the prompt refresh");
    session.set_config("[judge]\ncascade=true\n");
    session.builder.get::<teff_core::judge_privacy::JudgeRefresh>().expect("the judge refresh").refresh();
    assert!(session.ask.cascade_on());
}
