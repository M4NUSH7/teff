//! The screen says what the decision model decided, and a named source is the only one used.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use commands_common::*;
use futures_util::future::BoxFuture;
use teff_core::config::Settings;
use teff_core::gate::{DecisionSink, GateBridge};
use teff_core::judge_avail::Lane;
use teff_core::judge_dispatch::DispatchCfg;
use teff_core::judge_router::{LaneInfo, RouterCfg, SourcePref, SourceRouter, primary_with};
use teff_core::judge_source::{Deps, build_router, probe_sources};
use teff_core::judge_transport::{DecisionTransport, Source, TransportError, TransportLimits, TransportReply};
use teff_core::protocol::{Event, FrontEnd};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};
use teff_gate::ask::{Asker, Use};
use teff_gate::judge::{JudgeRequest, JudgeUsage};
use teff_gate::protocol::{Card, Kind, Question};
use teff_provider::Secret;
use teff_provider::probe::CAPABILITIES_FILE;

/// The probability the fake decision model gives "this needs a plan".
const SCORE: f32 = 0.91;

#[derive(Clone, Copy, PartialEq)]
enum Reply {
    Good,
    Down,
    Malformed,
}

struct Fake {
    source: Source,
    reply: Reply,
    calls: Mutex<usize>,
}

impl Fake {
    fn new(source: Source, reply: Reply) -> Arc<Fake> {
        Arc::new(Fake { source, reply, calls: Mutex::new(0) })
    }

    fn calls(&self) -> usize {
        *self.calls.lock().unwrap()
    }
}

/// The third option of a choice takes `SCORE`; a yes or no question gets one half.
fn probabilities(q: &Question) -> Vec<f32> {
    let n = q.options.len();
    if n < 3 {
        return vec![0.5];
    }
    (0..n).map(|i| if i == 2 { SCORE } else { (1.0 - SCORE) / (n - 1) as f32 }).collect()
}

impl DecisionTransport for Fake {
    fn source(&self) -> Source {
        self.source
    }

    fn model(&self) -> &str {
        "fixture-model"
    }

    fn limits(&self) -> TransportLimits {
        TransportLimits { max_items: usize::MAX, max_questions: 1000, max_tokens: 262_144 }
    }

    fn send<'a>(
        &'a self,
        reqs: &'a [JudgeRequest<'a>],
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        *self.calls.lock().unwrap() += 1;
        let result = match self.reply {
            Reply::Down => Err(TransportError::Unavailable("connection refused".into())),
            reply => Ok(TransportReply {
                model: "fixture-model".into(),
                answers: reqs
                    .iter()
                    .map(|r| r.questions.iter().map(|q| (reply == Reply::Good).then(|| probabilities(q))).collect())
                    .collect(),
                usage: Some(JudgeUsage { input_tokens: 10, output_tokens: 1, cost_usd: None }),
            }),
        };
        Box::pin(async move { result })
    }
}

/// A router over the given sources whose notices go to the sink, as a session builds it.
fn router(pref: SourcePref, fakes: &[Arc<Fake>], sink: &Arc<DecisionSink>) -> Arc<SourceRouter> {
    let lanes = fakes
        .iter()
        .map(|f| LaneInfo {
            lane: Arc::new(Lane::new(f.clone(), 4)),
            provider: f.source.as_str().to_string(),
            key_tag: "tag".into(),
        })
        .collect();
    let cfg = RouterCfg {
        pref,
        dispatch: DispatchCfg {
            single_timeout: Duration::from_secs(5),
            batch_timeout: Duration::from_secs(5),
            cooldown: Duration::from_secs(60),
            count: Arc::new(|text: &str| text.split_whitespace().count()),
            sleep: Arc::new(|wait: Duration| -> BoxFuture<'static, ()> { Box::pin(tokio::time::sleep(wait)) }),
        },
        bands: Arc::new(|_| (0.30, 0.90)),
        max_card_tokens: 800,
        now: Arc::new(Instant::now),
    };
    let notices = sink.clone();
    Arc::new(SourceRouter::new(
        cfg,
        lanes,
        None,
        sink.request_log(),
        Arc::new(move |text: &str| notices.notice(text)),
        tokio::runtime::Handle::current(),
    ))
}

fn asker(router: Arc<SourceRouter>, sink: &Arc<DecisionSink>) -> Arc<Asker> {
    let asker = Asker::new(Arc::new(|text: &str| text.split_whitespace().count()), Some(sink.clone()));
    asker.set_remote(router);
    Arc::new(asker)
}

/// A session with the plan gate on; with `jev` its decisions come from that fake source.
fn session(env: &Env, script: ScriptedProvider, jev: Option<Arc<Fake>>) -> (FrontEnd, SessionHandle) {
    std::fs::create_dir_all(env.home()).unwrap();
    let judge = if jev.is_none() { "mode = \"off\"" } else { "source = \"jev\"" };
    std::fs::write(
        env.home().join("config.toml"),
        format!("[judge]\n{judge}\n[plan]\nenforce = true\njudge_wait_ms = 5000\n[permissions]\nmode = \"auto\"\nask = []\n"),
    )
    .unwrap();
    let prepared = teff_core::session::prepare_in(env.teff_home(), &env.root).unwrap();
    let settings = Arc::new(prepared.settings.clone());
    let (root, folder) = (prepared.project.root.clone(), prepared.folder.clone());
    let runtime = tokio::runtime::Handle::current();
    engine_with(&env.root, script, Approvals::Interactive, move |b| {
        let Some(jev) = jev else { return };
        let _inside = runtime.enter();
        let db = b.db().unwrap().clone();
        let sink = Arc::new(DecisionSink::new(db.clone()));
        let ask = asker(router(SourcePref::Jev, &[jev], &sink), &sink);
        let gate = GateBridge::new(
            ask,
            db,
            b.index().cloned(),
            b.get(),
            settings,
            root,
            folder,
            sink,
            b.facts().unwrap().clone(),
        );
        b.put(Arc::new(gate));
    })
}

/// A turn whose first change comes with no plan, so the plan gate refuses it.
fn unplanned_write() -> Vec<Vec<teff_provider::StreamEvent>> {
    let mut steps = vec![tool_reply("", &[("w1", "write", serde_json::json!({"path": "a.txt", "content": "x"}))])];
    steps.extend((0..4).map(|_| text_reply("ok")));
    steps
}

const TASK: &str = "Refactor the parser across the whole module and update every caller and test.";

async fn refused_turn(env: &Env, jev: Option<Arc<Fake>>) -> String {
    let (mut front, handle) = session(env, ScriptedProvider::new(unplanned_write()), jev);
    start(&mut front).await;
    let events = turn(&mut front, TASK).await;
    finish(front, handle).await;
    events.iter().map(|e| format!("{e:?}\n")).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_verdict_is_in_the_reason() {
    let env = Env::new();
    let jev = Fake::new(Source::Jev, Reply::Good);
    let with = refused_turn(&env, Some(jev.clone())).await;
    assert!(jev.calls() > 0, "the decision model was asked");
    assert!(with.contains("Jev: needs a plan (0.91)"), "source, answer and score:\n{with}");
    let off = refused_turn(&Env::new(), None).await;
    assert!(off.contains("rule:"), "a fixed rule says so:\n{off}");
    assert!(!off.contains("Jev:"), "{off}");
}

/// What `/gate` printed or listed.
fn shown(events: &[Event]) -> String {
    let mut out = findings(events);
    for e in events {
        if let Event::Menu { rows, footer, title, .. } = e {
            out.push(title.clone());
            out.extend(rows.iter().map(|r| format!("{} {}", r.cells.join(" "), r.hint.clone().unwrap_or_default())));
            out.extend(footer.clone());
        }
    }
    out.join("\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gate_lists_verdicts() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]), None);
    start(&mut front).await;
    let none = shown(&command(&mut front, "gate", "").await);
    assert!(none.contains("No decision yet in this session."), "{none}");
    finish(front, handle).await;

    let env = Env::new();
    let script = ScriptedProvider::new((0..6).map(|_| text_reply("ok")).collect());
    let (mut front, handle) = session(&env, script, Some(Fake::new(Source::Jev, Reply::Good)));
    start(&mut front).await;
    for n in 1..=3 {
        turn(&mut front, &format!("{TASK} Round {n}.")).await;
    }
    let listed = shown(&command(&mut front, "gate", "").await);
    finish(front, handle).await;
    assert!(listed.matches("0.91").count() >= 3, "three verdicts with their scores:\n{listed}");
    assert!(listed.to_lowercase().contains("jev"), "{listed}");
}

fn memory_sink() -> (tempfile::TempDir, Arc<DecisionSink>, tokio::sync::mpsc::Receiver<Event>) {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(teff_store::Db::open(&tmp.path().join("memory.teffdb")).unwrap());
    let sink = Arc::new(DecisionSink::new(db));
    let (send, receive) = tokio::sync::mpsc::channel(64);
    sink.set_events(send);
    (tmp, sink, receive)
}

/// Asks one scope question per card, then flushes what the sink has to say.
async fn ask(asker: &Arc<Asker>, sink: &Arc<DecisionSink>, cards: usize) {
    for n in 0..cards {
        let asker = asker.clone();
        tokio::task::spawn_blocking(move || {
            let card = Card { text: format!("The change number {n} is small.") };
            let q = Question { kind: Kind::Noul, text: "is it in scope".into(), options: Vec::new() };
            asker.ask(Use::Scope, &card, &[q]);
        })
        .await
        .unwrap();
    }
    sink.show_warnings().await;
}

fn texts(receive: &mut tokio::sync::mpsc::Receiver<Event>) -> Vec<String> {
    let mut out = Vec::new();
    while let Ok(e) = receive.try_recv() {
        if let Event::Text { text, .. } = e {
            out.push(text);
        }
    }
    out
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_named_source_is_the_only_one() {
    let (_tmp, sink, _receive) = memory_sink();
    let google = Fake::new(Source::Google, Reply::Good);
    let jev = Fake::new(Source::Jev, Reply::Down);
    let asker = asker(router(SourcePref::Jev, &[google.clone(), jev.clone()], &sink), &sink);
    ask(&asker, &sink, 2).await;
    assert!(jev.calls() > 0);
    assert_eq!(google.calls(), 0, "no request to the source that was not named");
    for (pref, other) in [(SourcePref::Jev, Source::Google), (SourcePref::Google, Source::Jev)] {
        assert_eq!(primary_with(&[], Use::Scope, pref, &[other]), None);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_still_falls_back() {
    let (_tmp, sink, _receive) = memory_sink();
    let google = Fake::new(Source::Google, Reply::Good);
    let jev = Fake::new(Source::Jev, Reply::Down);
    let asker = asker(router(SourcePref::Auto, &[google.clone(), jev.clone()], &sink), &sink);
    ask(&asker, &sink, 1).await;
    assert_eq!((jev.calls(), google.calls()), (1, 1), "a gating use goes to jev, then google");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unnamed_key_is_never_read() {
    for source in ["jev", "google"] {
        let env = Env::new();
        std::fs::create_dir_all(env.home()).unwrap();
        std::fs::write(env.home().join("config.toml"), format!("[judge]\nsource = \"{source}\"\n")).unwrap();
        let prepared = teff_core::session::prepare_in(env.teff_home(), &env.root).unwrap();
        let settings: &Settings = &prepared.settings;
        let read: Arc<Mutex<Vec<String>>> = Arc::default();
        let record = read.clone();
        // No key is ever returned, so nothing is sent and no real key is touched.
        let key: Arc<dyn Fn(&teff_provider::ProviderEntry) -> Option<Secret> + Send + Sync> =
            Arc::new(move |entry| {
                record.lock().unwrap().push(entry.id.clone());
                None
            });
        let mut deps = Deps::real(&env.teff_home());
        deps.key = key.clone();
        deps.row_key = key;
        deps.cache_dir = env.tmp.path().join("cache");
        std::fs::create_dir_all(&deps.cache_dir).unwrap();
        assert!(!deps.cache_dir.join(CAPABILITIES_FILE).exists());
        probe_sources(&deps.inputs(settings, None, true)).await;
        let db = Arc::new(env.db());
        let sink = Arc::new(DecisionSink::new(db));
        let ask = Arc::new(Asker::new(Arc::new(|text: &str| text.len()), None));
        let built = build_router(settings, &deps, None, tokio::runtime::Handle::current(), &ask, &sink);
        assert!(built.is_none());
        let read = read.lock().unwrap().clone();
        let unnamed: Vec<&String> =
            read.iter().filter(|id| (id.as_str() == "google") != (source == "google")).collect();
        assert!(unnamed.is_empty(), "source = {source}: read the keys of {unnamed:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_notice_names_no_other_source() {
    let (_tmp, sink, mut receive) = memory_sink();
    let google = Fake::new(Source::Google, Reply::Good);
    let jev = Fake::new(Source::Jev, Reply::Down);
    let asker = asker(router(SourcePref::Jev, &[google, jev], &sink), &sink);
    ask(&asker, &sink, 3).await;
    let said = texts(&mut receive);
    let down: Vec<&String> = said.iter().filter(|t| t.contains("decisions: jev is not reachable (")).collect();
    assert_eq!(down.len(), 1, "{said:?}");
    assert!(down[0].contains("); fixed rules answer"), "{said:?}");
    assert!(!said.iter().any(|t| t.to_lowercase().contains("google")), "{said:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_reply_is_a_note_once() {
    let (_tmp, sink, mut receive) = memory_sink();
    let jev = Fake::new(Source::Jev, Reply::Malformed);
    let asker = asker(router(SourcePref::Jev, &[jev], &sink), &sink);
    ask(&asker, &sink, 3).await;
    let said = texts(&mut receive);
    let notes: Vec<&String> = said.iter().filter(|t| t.contains("sent an answer teff could not read")).collect();
    assert_eq!(notes.len(), 1, "{said:?}");
    assert!(notes[0].to_lowercase().contains("jev"), "{said:?}");
    assert!(notes[0].contains("teff uses its fixed rules for this step"), "{said:?}");
    assert!(!said.iter().any(|t| t.contains("judge remote")), "{said:?}");
}
