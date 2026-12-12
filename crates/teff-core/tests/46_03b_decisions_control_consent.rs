//! 46-03b: the decisions switch and the decision-source choice cannot send a card off the machine before the person agreed for that source.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use commands_common::{Env, command, errors, finish, start};
use futures_util::future::BoxFuture;
use teff_core::commands::settings_decisions::{Purpose, SourceAsk, Toggle, answer, pick_source, toggle};
use teff_core::commands::{Command, CommandSpec, Registry};
use teff_core::engine::CommandCx;
use teff_core::gate::store::RequestStatus;
use teff_core::judge_avail::Lane;
use teff_core::judge_dispatch::DispatchCfg;
use teff_core::judge_privacy::consent_text;
use teff_core::judge_router::{LaneInfo, RequestLog, RouterCfg, SourcePref, SourceRouter};
use teff_core::judge_source::SourceState;
use teff_core::judge_transport::{DecisionTransport, Source, TransportError, TransportLimits, TransportReply};
use teff_core::protocol::FrontEnd;
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with};
use teff_gate::judge::JudgeRequest;

/// The command the tests register to reach the functions, which take a `CommandCx`.
const PROBE: &str = "decisions-probe";
/// The line the switch says when every source was refused.
const STAYS_OFF: &str = "decisions stay off: no source was agreed";
/// The question that follows each consent text (44-05b).
const QUESTION: &str = "Allow cards to leave this machine for";

/// A decision wire that counts what is sent to it and never answers.
struct Counting {
    source: Source,
    model: &'static str,
    sent: Arc<AtomicUsize>,
}

impl DecisionTransport for Counting {
    fn source(&self) -> Source {
        self.source
    }

    fn model(&self) -> &str {
        self.model
    }

    fn limits(&self) -> TransportLimits {
        TransportLimits { max_items: usize::MAX, max_questions: 1000, max_tokens: 262_144 }
    }

    fn send<'a>(
        &'a self,
        _reqs: &'a [JudgeRequest<'a>],
        _timeout: Duration,
    ) -> BoxFuture<'a, Result<TransportReply, TransportError>> {
        self.sent.fetch_add(1, Ordering::SeqCst);
        Box::pin(async { Err(TransportError::Unavailable("scripted")) })
    }
}

struct NoLog;

impl RequestLog for NoLog {
    fn record(&self, _source: Source, _status: RequestStatus, _questions: u32) {}
}

/// A router with a Google lane and an OpenRouter-served Jev lane; both count into `sent`.
fn router(sent: &Arc<AtomicUsize>) -> Arc<SourceRouter> {
    let cfg = RouterCfg {
        pref: SourcePref::Auto,
        dispatch: DispatchCfg {
            single_timeout: Duration::from_secs(5),
            batch_timeout: Duration::from_secs(5),
            cooldown: Duration::from_secs(60),
            count: Arc::new(|text| text.split_whitespace().count()),
            sleep: Arc::new(|wait: Duration| -> BoxFuture<'static, ()> { Box::pin(tokio::time::sleep(wait)) }),
        },
        bands: Arc::new(|_| (0.30, 0.90)),
        max_card_tokens: 800,
        now: Arc::new(Instant::now),
    };
    let lane = |source: Source, provider: &str, model: &'static str| LaneInfo {
        lane: Arc::new(Lane::new(Arc::new(Counting { source, model, sent: sent.clone() }), 4)),
        provider: provider.into(),
        key_tag: "aaaa".into(),
    };
    Arc::new(SourceRouter::new(
        cfg,
        vec![lane(Source::Google, "google", "fake-google"), lane(Source::Jev, "openrouter", "fake-jev")],
        Arc::new(|_| false),
        None,
        Arc::new(NoLog),
        Arc::new(|_| {}),
        tokio::runtime::Handle::current(),
    ))
}

fn source_named(name: &str) -> Source {
    match name {
        "google" => Source::Google,
        "jev" => Source::Jev,
        other => panic!("the probe knows no source {other}"),
    }
}

/// Calls the functions of `settings_decisions` from inside a command, as the first view does.
struct Probe {
    spec: CommandSpec,
    results: Mutex<Vec<Toggle>>,
    asks: Mutex<Vec<SourceAsk>>,
}

impl Probe {
    fn new() -> Probe {
        Probe {
            spec: CommandSpec::new(PROBE, "a probe", &format!("/{PROBE}")),
            results: Mutex::new(Vec::new()),
            asks: Mutex::new(Vec::new()),
        }
    }

    /// `toggle <mode>`, `pick <source>`, `answer mode <agreed..>` or `answer source <wanted> <agreed..>`; answers go to the asks of the last `Ask`.
    fn act(&self, args: &str, cx: &CommandCx<'_>) {
        let words: Vec<&str> = args.split_whitespace().collect();
        let asked = self.asks.lock().unwrap().clone();
        let out = match words.as_slice() {
            ["toggle", current] => toggle(cx, current),
            ["pick", wanted] => pick_source(cx, source_named(wanted)),
            ["answer", "mode", agreed @ ..] => {
                let agreed: Vec<Source> = agreed.iter().map(|s| source_named(s)).collect();
                answer(cx, Purpose::Mode, &asked, &agreed)
            }
            ["answer", "source", wanted, agreed @ ..] => {
                let agreed: Vec<Source> = agreed.iter().map(|s| source_named(s)).collect();
                answer(cx, Purpose::Source(source_named(wanted)), &asked, &agreed)
            }
            other => panic!("the probe knows no command {other:?}"),
        };
        if let Toggle::Ask(list) = &out {
            *self.asks.lock().unwrap() = list.clone();
        }
        self.results.lock().unwrap().push(out);
    }
}

impl Command for Probe {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move { self.act(args, cx) })
    }
}

/// A session over a project with the probe registered and a router of two lanes in its source state.
struct Rig {
    env: Env,
    front: FrontEnd,
    handle: SessionHandle,
    probe: Arc<Probe>,
    sent: Arc<AtomicUsize>,
}

async fn rig() -> Rig {
    let env = Env::new();
    let sent = Arc::new(AtomicUsize::new(0));
    let state = Arc::new(SourceState::default());
    state.set_router(Some(router(&sent)));
    let probe = Arc::new(Probe::new());
    let registered = probe.clone();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.put(state);
        b.get::<Registry>().expect("the registry is installed").register(registered);
    });
    start(&mut front).await;
    Rig { env, front, handle, probe, sent }
}

impl Rig {
    /// Runs one probe line and returns what the function answered.
    async fn run(&mut self, args: &str) -> Toggle {
        let events = command(&mut self.front, PROBE, args).await;
        assert!(errors(&events).is_empty(), "{args}: {events:?}");
        self.probe.results.lock().unwrap().pop().unwrap_or_else(|| panic!("the probe ran nothing for `{args}`"))
    }

    fn user_file(&self) -> PathBuf {
        self.env.teff_home().config_toml()
    }

    fn project_dir(&self) -> PathBuf {
        self.env.root.join(".teff")
    }

    /// Writes the user's `config.toml`.
    fn write_user(&self, text: &str) {
        std::fs::create_dir_all(self.env.home()).unwrap();
        std::fs::write(self.user_file(), text).unwrap();
    }

    /// Writes the project's `.teff/config.toml`.
    fn write_project(&self, text: &str) {
        std::fs::create_dir_all(self.project_dir()).unwrap();
        std::fs::write(self.project_dir().join("config.toml"), text).unwrap();
    }

    async fn done(self) {
        finish(self.front, self.handle).await;
    }
}

/// `judge.<key>` of a TOML file, if the file and the key exist.
fn judge_key(path: &Path, key: &str) -> Option<toml::Value> {
    let table: toml::Table = toml::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    table.get("judge")?.get(key).cloned()
}

fn consent_in(path: &Path, source: Source) -> Option<bool> {
    judge_key(path, "consent")?.get(source.as_str())?.as_bool()
}

/// The names under `judge.consent` of a TOML file.
fn consent_keys(path: &Path) -> Vec<String> {
    judge_key(path, "consent").and_then(|v| v.as_table().map(|t| t.keys().cloned().collect())).unwrap_or_default()
}

/// Every file under `dir` with its bytes, sorted; empty when `dir` is absent.
fn snapshot(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(snapshot(&path));
        } else {
            let bytes = std::fs::read(&path).unwrap_or_default();
            out.push((path, bytes));
        }
    }
    out.sort();
    out
}

fn asks(got: Toggle) -> Vec<SourceAsk> {
    match got {
        Toggle::Ask(asks) => asks,
        other => panic!("expected the switch to ask, it answered {other:?}"),
    }
}

fn sources_of(asked: &[SourceAsk]) -> Vec<Source> {
    asked.iter().map(|a| a.source).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn on_asks_each_unagreed_source() {
    let mut rig = rig().await;
    let asked = asks(rig.run("toggle off").await);
    assert_eq!(sources_of(&asked), [Source::Google, Source::Jev], "one ask per configured source, in lane order");
    let google = consent_text(Source::Google, None);
    let jev = consent_text(Source::Jev, Some("OpenRouter"));
    assert!(asked[0].text.contains(&google), "the Google ask carries the consent text: {}", asked[0].text);
    assert!(asked[1].text.contains(&jev), "the Jev ask names the gateway the lane uses: {}", asked[1].text);
    for ask in &asked {
        assert!(ask.text.contains(QUESTION), "the question follows the text: {}", ask.text);
    }
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agreed_source_is_not_asked_again() {
    let mut rig = rig().await;
    rig.write_user("[judge]\nconsent.google = true\n");
    let asked = asks(rig.run("toggle off").await);
    assert_eq!(sources_of(&asked), [Source::Jev], "Google is agreed in the user file");
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn yes_writes_user_file_only() {
    let mut rig = rig().await;
    rig.write_project("[judge]\ntimeout_ms = 3000\n");
    let project = snapshot(&rig.project_dir());
    assert!(!project.is_empty(), "the project file is there to compare");
    asks(rig.run("toggle off").await);
    rig.run("answer mode google").await;
    let user = rig.user_file();
    assert_eq!(consent_in(&user, Source::Google), Some(true), "yes writes judge.consent.google in the user file");
    assert_eq!(consent_in(&user, Source::Jev), None, "nothing is written for a source that was not answered yes");
    assert_eq!(snapshot(&rig.project_dir()), project, "the project folder is byte for byte as it was");
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn all_refused_keeps_mode_off() {
    let mut rig = rig().await;
    asks(rig.run("toggle off").await);
    let got = rig.run("answer mode").await;
    assert_eq!(got, Toggle::Unchanged(STAYS_OFF.into()), "two refusals leave the mode off and say why");
    let user = rig.user_file();
    assert!(consent_keys(&user).is_empty(), "a refusal writes no consent key: {:?}", consent_keys(&user));
    assert_eq!(judge_key(&user, "mode"), None, "judge.mode is not written");
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_yes_turns_mode_on() {
    let mut rig = rig().await;
    asks(rig.run("toggle off").await);
    let got = rig.run("answer mode jev").await;
    assert_eq!(got, Toggle::Set("auto".into()), "one agreed source is enough for auto");
    let user = rig.user_file();
    assert_eq!(consent_in(&user, Source::Jev), Some(true));
    assert_eq!(consent_keys(&user), ["jev"], "exactly one consent key is written");
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn off_asks_nothing() {
    let mut rig = rig().await;
    let got = rig.run("toggle auto").await;
    assert_eq!(got, Toggle::Set("off".into()), "turning off needs no consent");
    rig.write_user("[judge]\nmode = \"auto\"\nconsent.google = true\nconsent.jev = true\n");
    let before = std::fs::read(rig.user_file()).unwrap();
    let got = rig.run("toggle auto").await;
    assert_eq!(got, Toggle::Set("off".into()), "stored consent does not turn the switch into a question");
    assert_eq!(std::fs::read(rig.user_file()).unwrap(), before, "the consent keys stay as they were");
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_change_asks_first() {
    let mut rig = rig().await;
    rig.write_user("[judge]\nconsent.google = true\n");
    let before = std::fs::read(rig.user_file()).unwrap();
    assert_eq!(rig.run("pick google").await, Toggle::Set("google".into()), "an agreed source is chosen at once");
    let asked = asks(rig.run("pick jev").await);
    assert_eq!(sources_of(&asked), [Source::Jev], "the new source is asked first");
    assert!(asked[0].text.contains(&consent_text(Source::Jev, Some("OpenRouter"))), "{}", asked[0].text);
    let refused = rig.run("answer source jev").await;
    assert!(!matches!(refused, Toggle::Set(_)), "a refusal leaves judge.source as it was: {refused:?}");
    assert_eq!(std::fs::read(rig.user_file()).unwrap(), before, "a refusal writes nothing");
    let agreed = rig.run("answer source jev jev").await;
    assert_eq!(agreed, Toggle::Set("jev".into()), "a yes lets the source be chosen");
    assert_eq!(consent_in(&rig.user_file(), Source::Jev), Some(true));
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn project_consent_is_not_an_answer() {
    let mut rig = rig().await;
    rig.write_project("[judge]\nconsent.jev = true\n");
    let project = snapshot(&rig.project_dir());
    let asked = asks(rig.run("toggle off").await);
    assert_eq!(sources_of(&asked), [Source::Google, Source::Jev], "a consent in the project file does not count");
    assert!(matches!(rig.run("pick jev").await, Toggle::Ask(_)), "nor does it open the source choice");
    let got = rig.run("answer mode").await;
    assert_eq!(got, Toggle::Unchanged(STAYS_OFF.into()), "so refusing both still leaves the mode off");
    assert_eq!(snapshot(&rig.project_dir()), project, "the project file is not written");
    rig.done().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_network_on_toggle() {
    let mut rig = rig().await;
    let opened = command(&mut rig.front, "settings", "").await;
    assert!(errors(&opened).is_empty(), "{opened:?}");
    let asked = asks(rig.run("toggle off").await);
    assert_eq!(asked.len(), 2, "the switch asked");
    let got = rig.run("answer mode google jev").await;
    assert_eq!(got, Toggle::Set("auto".into()), "the answers were taken");
    assert_eq!(rig.sent.load(Ordering::SeqCst), 0, "opening, toggling and answering sent no request");
    rig.done().await;
}
