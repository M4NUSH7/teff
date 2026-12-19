#[path = "../../teff-provider/tests/support/mod.rs"]
mod server;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use server::{Reply, Server};
use teff_core::config::{Config, Instructions, Settings, TrustState, Workflow};
use teff_core::engine::EngineBuilder;
use teff_core::gate::DecisionSink;
use teff_core::gate::store::rate_limited_share;
use teff_core::judge_discover::PickFn;
use teff_core::judge_router::SourceRouter;
use teff_core::judge_source::{
    self, Chosen, Deps, SourceState, build_router, eligible, pin_from,
};
use teff_core::judge_transport::Source;
use teff_core::protocol::{Event, TextKind};
use teff_gate::ask::{Asker, Use};
use teff_gate::judge::{Judge, JudgeError, JudgeMode, JudgeReply, JudgeRequest};
use teff_gate::protocol::{Card, Decoded, Kind, Question};
use teff_provider::catalogue::Catalogue;
use teff_provider::decision_family::ListEntry;
use teff_provider::decisions::{DecisionsData, Family, Picked};
use teff_provider::model_list::ListFile;
use teff_provider::probe::CapabilityFile;
use teff_provider::{ProviderEntry, Secret};
use teff_store::{Db, TeffHome};
use tokio::sync::mpsc::Receiver;

const PROBE: &str = include_str!("../../teff-provider/tests/fixtures/decisions/probe.json");
const JUDGE_TOML: &str = "[judge]\ntimeout_ms=400\n";

type Keys = Arc<dyn Fn(&ProviderEntry) -> Option<Secret> + Send + Sync>;

fn words(text: &str) -> usize {
    text.split_whitespace().count()
}

fn keys_for(ids: &'static [&'static str]) -> Keys {
    Arc::new(move |entry| ids.contains(&entry.id.as_str()).then(|| Secret::new(format!("secret-{}", entry.id))))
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
    for (id, model) in [("google", "gemini-decision-1"), ("openrouter", "typesafe/jev-1.14"), ("vercel", "typesafe-ai/jev"), ("typesafe", "jev-latest"), ("custom", "jev-latest")] {
        let file = ListFile { fetched_at: 1, models: vec![model.to_string()] };
        teff_provider::model_list::write(cache_dir, id, &file).unwrap();
    }
}

fn jev_choice() -> Chosen {
    Chosen { provider: "openrouter".into(), model: "jev-latest".into(), path: None }
}

/// A recorded reply: `{status, headers, body}` in `fixtures/decisions/<source>_<case>.json`.
fn recorded(source: Source, case: &str) -> Reply {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/decisions")
        .join(format!("{}_{case}.json", source.as_str()));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let value: Value = serde_json::from_str(&text).unwrap();
    let mut reply = Reply::status(value["status"].as_u64().unwrap() as u16, &value["body"].to_string());
    for (name, header) in value["headers"].as_object().unwrap() {
        reply = reply.header(name, header.as_str().unwrap());
    }
    reply
}

async fn serve(source: Source, cases: &[&str]) -> Server {
    Server::start(cases.iter().map(|case| recorded(source, case)).collect()).await
}

fn catalogue(entries: &[(&str, &str, &str)]) -> Catalogue {
    let providers: Vec<Value> = entries
        .iter()
        .map(|(id, base, format)| {
            json!({
                "id": id, "name": id, "base_url": base, "key_env": [format!("{}_KEY", id.to_uppercase())],
                "format": format, "local": false, "models": []
            })
        })
        .collect();
    serde_json::from_value(json!({"source": "fixture", "providers": providers})).unwrap()
}

fn settings(source: &str) -> Settings {
    let mut config = Config::default();
    config.judge.source = source.into();
    Settings {
        config,
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: vec![],
    }
}

fn noul(text: &str) -> Question {
    Question { kind: Kind::Noul, text: text.to_string(), options: vec!["unsafe".into(), "safe".into()] }
}

async fn ask(router: &Arc<SourceRouter>, use_: Use, card: &str) -> Result<JudgeReply, JudgeError> {
    let (router, card) = (router.clone(), Card { text: card.to_string() });
    tokio::task::spawn_blocking(move || {
        let questions = vec![noul("is it ok")];
        let reqs = [JudgeRequest { use_, card: &card, questions: &questions, context: None }];
        let mut answers = router.ask_batch(&reqs);
        answers.remove(0)
    })
    .await
    .unwrap()
}

fn sources(router: &SourceRouter) -> Vec<Source> {
    router.report().iter().map(|lane| lane.source).collect()
}

/// The two servers, the session objects and the dependencies of one wiring test.
struct World {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    sink: Arc<DecisionSink>,
    ask: Arc<Asker>,
    google: Server,
    jev: Server,
    deps: Deps,
    settings: Settings,
}

impl World {
    async fn new(source: &str, google: &[&str], jev: &[&str], keys: &'static [&'static str]) -> World {
        let (google, jev) = (serve(Source::Google, google).await, serve(Source::Jev, jev).await);
        let tmp = tempfile::tempdir().unwrap();
        let db = Arc::new(Db::open(&tmp.path().join("teff.db")).unwrap());
        let sink = Arc::new(DecisionSink::new(db.clone()));
        let ask = Arc::new(Asker::new(Arc::new(words), Some(sink.clone())));
        let deps = Deps {
            catalogue: catalogue(&[
                ("google", &google.base, "gemini"),
                ("openrouter", &jev.base, "chat_completions"),
            ]),
            caps: CapabilityFile::default(),
            data: DecisionsData::default(),
            cache_dir: tmp.path().join("cache"),
            key: keys_for(keys),
            row_key: Arc::new(|_| None),
            pick: fake_pick(),
            now: Arc::new(|| 1_000_000),
        };
        write_lists(&deps.cache_dir);
        World { _tmp: tmp, db, sink, ask, google, jev, deps, settings: settings(source) }
    }

    fn router(&self, chosen: Option<&Chosen>) -> Option<Arc<SourceRouter>> {
        build_router(
            &self.settings,
            &self.deps,
            chosen,
            tokio::runtime::Handle::current(),
            &self.ask,
            &self.sink,
        )
        .map(Arc::new)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn google_key_alone_makes_a_google_only_router() {
    let world = World::new("auto", &["ok"], &["ok"], &["google"]).await;
    let router = world.router(None).expect("a google lane without a Jev source");
    assert_eq!(sources(&router), [Source::Google]);
    let reply = ask(&router, Use::Coverage, "card one").await.unwrap();
    assert_eq!(reply.provider, "google");
    assert_eq!(reply.answers[0].decoded, Decoded::Noul(true));
    assert_eq!(world.google.requests().len(), 1);
    assert!(world.jev.requests().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jev_key_alone_makes_a_jev_only_router() {
    let world = World::new("auto", &["ok"], &["ok"], &["openrouter"]).await;
    let router = world.router(Some(&jev_choice())).expect("a jev lane");
    assert_eq!(sources(&router), [Source::Jev]);
    let reply = ask(&router, Use::Scope, "card one").await.unwrap();
    assert_eq!(reply.provider, "openrouter");
    assert_eq!(reply.answers[0].decoded, Decoded::Noul(true));
    assert_eq!(world.jev.requests().len(), 1);
    assert!(world.google.requests().is_empty(), "the google server got no request");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_keys_make_two_lanes_in_the_pref_order() {
    let keys: &'static [&'static str] = &["google", "openrouter"];
    // a named source: whether the other one still has a lane or not, only the named one answers
    for (pref, named, use_, answered_by) in [
        ("google", Source::Google, Use::Scope, "google"),
        ("jev", Source::Jev, Use::Coverage, "openrouter"),
    ] {
        let world = World::new(pref, &["ok"], &["ok"], keys).await;
        let router = world.router(Some(&jev_choice())).expect("two lanes");
        assert!(sources(&router).contains(&named), "judge.source {pref}");
        let reply = ask(&router, use_, "card one").await.unwrap();
        assert_eq!(reply.provider, answered_by, "judge.source {pref} sends every use to its source first");
    }
    let world = World::new("auto", &["ok"], &["ok"], keys).await;
    let router = world.router(Some(&jev_choice())).expect("two lanes");
    assert_eq!(sources(&router).len(), 2);
    let gating = ask(&router, Use::Scope, "card one").await.unwrap();
    assert_eq!(gating.provider, "openrouter", "a gating use goes to Jev under auto");
    let other = ask(&router, Use::Coverage, "card two").await.unwrap();
    assert_eq!(other.provider, "google", "a non-gating use goes to Google under auto");
    assert_eq!((world.jev.requests().len(), world.google.requests().len()), (1, 1));
}

/// What `resolve` picks with keys for `keys` among the table's three gateways and a custom decisions provider.
async fn resolved(keys: &'static [&'static str]) -> (Option<String>, Vec<usize>, Vec<String>) {
    let mut servers = Vec::new();
    for _ in 0..4 {
        servers.push(Server::start(vec![Reply::status(200, PROBE)]).await);
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut settings = settings("auto");
    let custom = json!({"base_url": servers[3].base, "format": "decisions"});
    settings.config.providers.insert("custom".into(), serde_json::from_value(custom).unwrap());
    let deps = Deps {
        catalogue: catalogue(&[
            ("openrouter", &servers[0].base, "chat_completions"),
            ("vercel", &servers[1].base, "chat_completions"),
            ("typesafe", &servers[2].base, "chat_completions"),
        ]),
        caps: CapabilityFile::default(),
        data: DecisionsData::default(),
        cache_dir: tmp.path().join("cache"),
        key: keys_for(keys),
        row_key: Arc::new(|_| None),
        pick: fake_pick(),
        now: Arc::new(|| 1_000_000),
    };
    write_lists(&deps.cache_dir);
    let pin = pin_from(&settings);
    let resolution = judge_source::resolve(&deps.inputs(&settings, pin, false)).await;
    let counts = servers.iter().map(|s| s.requests().len()).collect();
    let paths = servers[3].requests().iter().map(|r| r.path.clone()).collect();
    (resolution.chosen.map(|c| c.label()), counts, paths)
}

#[tokio::test]
async fn gateway_order_and_custom_decisions_provider() {
    let (chosen, counts, _) = resolved(&["vercel", "typesafe", "custom"]).await;
    assert_eq!(chosen.as_deref(), Some("vercel/typesafe-ai/jev"), "the table order wins");
    assert_eq!(counts, [0, 1, 0, 0]);

    let (chosen, counts, _) = resolved(&["typesafe", "custom"]).await;
    assert_eq!(chosen.as_deref(), Some("typesafe/jev-latest"), "typesafe comes before the custom provider");
    assert_eq!(counts, [0, 0, 1, 0]);

    let (chosen, counts, paths) = resolved(&["custom"]).await;
    assert_eq!(chosen.as_deref(), Some("custom/jev-latest"), "the custom provider alone is the Jev source");
    assert_eq!(counts, [0, 0, 0, 1]);
    assert!(paths[0].ends_with("systemone"), "{paths:?}");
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
        let ask = Arc::new(Asker::new(Arc::new(words), Some(sink.clone())));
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

    fn router_is_set(&self) -> bool {
        self.builder.get::<SourceState>().expect("the source state").router().is_some()
    }

    fn warnings(&self) -> Vec<String> {
        self.db.flush().unwrap();
        self.db
            .read(|c| {
                let mut statement = c.prepare("SELECT message FROM errors WHERE code='gate_warning'")?;
                Ok(statement.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap()
    }
}

async fn quiet(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

async fn deps_with_keys(keys: &'static [&'static str]) -> (Deps, Server, Server) {
    let world = World::new("auto", &["ok"], &["ok"], keys).await;
    (world.deps.clone(), world.google, world.jev)
}

#[tokio::test]
async fn no_key_means_no_router_and_no_warning() {
    let (deps, google, jev) = deps_with_keys(&[]).await;
    let mut session = Session::new(JUDGE_TOML, None);
    session.install(deps);
    assert!(!session.ask.has_remote());
    quiet(300).await;
    let warnings = session.warnings();
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(!session.ask.has_remote());
    assert!(!session.router_is_set());
    assert!(google.requests().is_empty() && jev.requests().is_empty());
}

#[tokio::test]
async fn explicit_roles_judge_keeps_the_plain_remote_judge() {
    let (deps, google, jev) = deps_with_keys(&["google", "openrouter"]).await;
    let mut session = Session::new(JUDGE_TOML, Some(r#"{"roles":{"judge":["openrouter/typesafe/jev-1.14"]}}"#));
    session.install(deps);
    quiet(400).await;
    assert!(!session.router_is_set(), "an explicit list builds no router");
    assert!(google.requests().is_empty() && jev.requests().is_empty());
    assert!(session.warnings().is_empty());
}

async fn notices(events: &mut Receiver<Event>) -> Vec<String> {
    quiet(200).await;
    let mut out = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let Event::Text { kind: TextKind::Finding, text, done: true } = event {
            out.push(text);
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn notice_reaches_the_transcript_once() {
    let world = World::new("auto", &["err_503"], &["ok"], &["google", "openrouter"]).await;
    let (events, mut seen) = tokio::sync::mpsc::channel(16);
    world.sink.set_events(events);
    let router = world.router(Some(&jev_choice())).expect("two lanes");
    let first = ask(&router, Use::Coverage, "card one").await.unwrap();
    assert_eq!(first.provider, "openrouter", "Jev answered after the 503");
    assert_eq!(notices(&mut seen).await, ["decisions: jev (google unavailable: 503)\n"]);
    let second = ask(&router, Use::Coverage, "card two").await.unwrap();
    assert_eq!(second.provider, "openrouter");
    assert!(notices(&mut seen).await.is_empty(), "the same lane gives no second line");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn request_rows_are_written() {
    let world = World::new("auto", &["ok"], &["ok"], &["google"]).await;
    let router = world.router(None).expect("a google lane");
    ask(&router, Use::Coverage, "card one").await.unwrap();
    ask(&router, Use::Coverage, "card two").await.unwrap();
    assert_eq!(rate_limited_share(&world.db, Source::Google, 0), Ok((0, 2)));
    assert_eq!(rate_limited_share(&world.db, Source::Jev, 0), Ok((0, 0)));
}

#[test]
fn eligible_needs_a_mode_other_than_off() {
    let mut off = settings("auto");
    off.config.judge.mode = JudgeMode::Off;
    assert!(!eligible(&off), "mode off");
    assert!(eligible(&settings("auto")), "mode auto");
}
