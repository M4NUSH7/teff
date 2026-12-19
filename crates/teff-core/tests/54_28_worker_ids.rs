//! Every helper agent has a stable id that reaches what it was asked, used, read and changed.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;
#[path = "suite/subagents_kit.rs"]
mod subagents_kit;
#[path = "suite/workflow_kit.rs"]
mod workflow_kit;

use std::sync::{Arc, Mutex};

use commands_common::{Env, finish, start, turn};
use futures_util::future::BoxFuture;
use serde_json::json;
use subagents_kit::{Ask, Fleet, agent, configure, explore_ret, reviewer_ret, rows, spawn_call, worker_ret, writer};
use teff_core::links::{self, Link, Origin, Relation};
use teff_core::memory::ledger::Writer;
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Trust};
use teff_core::protocol::{Role, SessionId};
use teff_core::session::{Approvals, SessionOptions, prepare_in};
use teff_core::testing::{ScriptedProvider, text_reply, tool_reply};
use teff_gate::ask::Use;
use teff_provider::{ChatRequest, EventStream, Part, Provider, ProviderError, StreamEvent};

type Script = Arc<dyn Fn(usize, &ChatRequest) -> Vec<StreamEvent> + Send + Sync>;

/// An orchestrator whose n-th reply may read what the earlier tool calls returned.
#[derive(Clone)]
struct Steps {
    script: Script,
    seen: Arc<Mutex<Vec<ChatRequest>>>,
}

impl Steps {
    fn new(script: impl Fn(usize, &ChatRequest) -> Vec<StreamEvent> + Send + Sync + 'static) -> Steps {
        Steps { script: Arc::new(script), seen: Arc::default() }
    }

    fn results(&self) -> Vec<String> {
        self.seen.lock().unwrap().last().map(results).unwrap_or_default()
    }
}

impl Provider for Steps {
    fn id(&self) -> &str {
        "steps"
    }

    fn stream<'a>(&'a self, req: &'a ChatRequest) -> BoxFuture<'a, Result<EventStream, ProviderError>> {
        Box::pin(async move {
            let n = {
                let mut seen = self.seen.lock().unwrap();
                seen.push(req.clone());
                seen.len() - 1
            };
            ScriptedProvider::new(vec![(self.script)(n, req)]).stream(req).await
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<String>, ProviderError>> {
        Box::pin(async { Ok(vec!["steps".to_string()]) })
    }
}

/// The tool results a request carries, in order.
fn results(req: &ChatRequest) -> Vec<String> {
    req.messages
        .iter()
        .flat_map(|m| &m.parts)
        .filter_map(|p| match p {
            Part::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

/// The last `agent:<name>:<hex>` in the request's tool results.
fn id_in(req: &ChatRequest, name: &str) -> String {
    let head = format!("agent:{name}:");
    let text = results(req).join("\n");
    let Some((_, rest)) = text.rsplit_once(&head) else { return format!("{head}unknown") };
    head + &rest.chars().take_while(char::is_ascii_hexdigit).collect::<String>()
}

fn open_memory(call: &str, id: &str) -> Vec<StreamEvent> {
    tool_reply("", &[(call, "memory", json!({"op": "open", "id": id}))])
}

fn ask() -> Ask {
    Arc::new(|use_, _, _| match use_ {
        Use::NeedsPlan => subagents_kit::choice(0),
        Use::ReturnValid => subagents_kit::noul(true),
        _ => subagents_kit::unsure(),
    })
}

fn planned_ask() -> Ask {
    Arc::new(|use_, _, _| match use_ {
        Use::NeedsPlan => workflow_kit::choice(2),
        Use::Coverage | Use::Scope | Use::Requirement => workflow_kit::noul(0.9, true),
        Use::ReturnValid => subagents_kit::noul(true),
        _ => subagents_kit::unsure(),
    })
}

fn replies(steps: Vec<Vec<StreamEvent>>) -> ScriptedProvider {
    ScriptedProvider::new(steps)
}

fn fleet(orchestrator: &Steps, explorer: ScriptedProvider, implementor: ScriptedProvider) -> Arc<Fleet> {
    Fleet::with(vec![
        (Role::Orchestrator, vec![("o", Arc::new(orchestrator.clone()) as _)]),
        (Role::Worker, vec![("w", Arc::new(explorer) as _)]),
        (Role::Implementor, vec![("i", Arc::new(implementor) as _)]),
    ])
}

/// One turn in a new session; the session's id.
async fn run(env: &Env, models: Arc<Fleet>, ask: Ask) -> SessionId {
    configure(&env.home(), "auto", "", None);
    let opened = subagents_kit::open(&env.home(), &env.root, models, ask, Approvals::Interactive, |_| {});
    let (mut front, handle) = (opened.front, opened.handle);
    let (session, _) = start(&mut front).await;
    turn(&mut front, "use a helper").await;
    finish(front, handle).await;
    session
}

/// The stable id of the helper run `name_n`, as its spawn link names it.
fn stable_id(env: &Env, name_n: &str) -> String {
    let db = env.db();
    let name = name_n.rsplit_once('-').unwrap().0;
    let session = rows(&db, "SELECT agent_id, session_id FROM subagent_runs")
        .into_iter()
        .find(|r| r[0] == name_n)
        .unwrap_or_else(|| panic!("no run of {name_n}"))[1]
        .clone();
    let head = format!("agent:{name}:");
    rows(&db, "SELECT from_id FROM links WHERE rel = 'spawned-by'")
        .into_iter()
        .filter_map(|r| r[0].strip_prefix(&head).map(str::to_string))
        .filter(|hex| hex.len() >= 8 && session.starts_with(hex.as_str()))
        .max_by_key(String::len)
        .map(|hex| format!("{head}{hex}"))
        .unwrap_or_else(|| panic!("no spawned-by link names {name_n} (session {session})"))
}

fn links_of(env: &Env, id: &str) -> Vec<Link> {
    links::of(&env.db(), id).unwrap()
}

fn has(found: &[Link], rel: Relation, to: &str) -> bool {
    found.iter().any(|l| l.rel == rel && l.to.contains(to))
}

fn two_explorers() -> Steps {
    Steps::new(|n, req| match n {
        0 => spawn_call("s", vec![agent("explore", "map the parsers"), agent("explore", "map the parsers")]),
        1 => open_memory("o1", "explore-1"),
        2 => open_memory("o2", "explore-2"),
        3 => open_memory("o3", &id_in(req, "explore")),
        _ => text_reply("done"),
    })
}

fn explorer_script() -> ScriptedProvider {
    replies(vec![text_reply(&explore_ret("first answer")), text_reply(&explore_ret("first answer"))])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_has_a_stable_id() {
    let env = Env::new();
    run(&env, fleet(&two_explorers(), explorer_script(), replies(vec![])), ask()).await;
    let (first, second) = (stable_id(&env, "explore-1"), stable_id(&env, "explore-2"));
    assert_ne!(first, second, "two helpers with the same brief are two ids");
    assert_eq!(first, stable_id(&env, "explore-1"), "the id does not change after the helper ends");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_names_resolve() {
    let env = Env::new();
    let orchestrator = two_explorers();
    run(&env, fleet(&orchestrator, explorer_script(), replies(vec![])), ask()).await;
    let results = orchestrator.results();
    let cards: Vec<&str> = results.iter().filter_map(|r| r.lines().find(|l| l.contains("| agent |"))).collect();
    assert_eq!(cards.len(), 3, "explore-1, explore-2 and the stable id answer with a card: {results:?}");
    assert!(cards[0].starts_with(&stable_id(&env, "explore-1")), "{cards:?}");
    assert_eq!(cards[2], cards[1], "the short name and the stable id give one card");
    assert!(!links_of(&env, &stable_id(&env, "explore-2")).is_empty(), "the id reaches its links from outside");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn links_at_spawn() {
    let env = Env::new();
    run(&env, fleet(&two_explorers(), explorer_script(), replies(vec![])), ask()).await;
    let id = stable_id(&env, "explore-1");
    let found = links_of(&env, &id);
    for rel in [Relation::SpawnedBy, Relation::WorksOn] {
        let link = found.iter().find(|l| l.rel == rel && l.from == id).unwrap_or_else(|| panic!("no {rel:?}: {found:?}"));
        assert!(link.to.starts_with("turn:"), "no task, so the turn: {link:?}");
        assert_eq!(link.origin, Origin::Recorded);
    }

    let env = Env::new();
    let script = replies(vec![
        workflow_kit::plan_call("p", "change a", vec![workflow_kit::task("T1", &["a.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    run(&env, Fleet::single(script), planned_ask()).await;
    let found = links_of(&env, &stable_id(&env, "worker-1"));
    assert!(has(&found, Relation::WorksOn, "T1"), "a named task: {found:?}");
    assert!(has(&found, Relation::SpawnedBy, "turn:"), "{found:?}");
}

fn remember(env: &Env, id: &str, content: &str) {
    let store = MemoryStore::new(Arc::new(env.db())).with_root(env.root.clone());
    let mut n = NewMemory::new(content, MemoryType::Fact).by(Writer::User);
    n.trust = Trust::User;
    n.id = Some(id.to_string());
    store.insert(&n).unwrap();
}

fn git(env: &Env, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(&env.root)
        .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn one_writer(goal: &'static str) -> Steps {
    Steps::new(move |n, _| match n {
        0 => spawn_call("s", vec![writer("implementor", goal, &["c.txt"])]),
        _ => text_reply("done"),
    })
}

fn write_c() -> Vec<StreamEvent> {
    tool_reply("", &[("w", "write", json!({"path": "c.txt", "content": "made by the helper\n"}))])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_it_used_and_touched() {
    let env = Env::new();
    for name in ["a.rs", "b.rs", "a.txt"] {
        std::fs::write(env.root.join(name), "fn a() {}\n").unwrap();
    }
    git(&env, &["init", "-q", "-b", "main"]);
    remember(&env, "mem-001", "Amounts are in rupees.");
    remember(&env, "mem-002", "Totals are rounded half up.");
    let read = |call: &'static str, path: &str| (call, "read", json!({"path": path}));
    let implementor = replies(vec![
        tool_reply(
            "",
            &[
                read("r1", "a.rs"),
                read("r2", "b.rs"),
                read("r3", "a.txt"),
                ("m1", "memory", json!({"op": "open", "id": "mem:mem-001"})),
                ("m2", "memory", json!({"op": "open", "id": "mem:mem-002"})),
            ],
        ),
        write_c(),
        text_reply(&worker_ret(&["c.txt"], "made c")),
    ]);
    run(&env, fleet(&one_writer("make c"), replies(vec![]), implementor), ask()).await;
    let id = stable_id(&env, "implementor-1");
    git(&env, &["add", "c.txt"]);
    git(&env, &["commit", "-q", "-m", "add c"]);
    let (commit, blob) = (git(&env, &["rev-parse", "HEAD"]), git(&env, &["rev-parse", "HEAD:c.txt"]));
    teff_core::provenance::match_commit(&env.db(), &commit, &[("c.txt".to_string(), blob)]).unwrap();
    let found = links_of(&env, &id);
    for memory in ["mem-001", "mem-002"] {
        assert!(has(&found, Relation::UsedMemory, memory), "used-memory {memory}: {found:?}");
    }
    for path in ["a.rs", "b.rs", "a.txt"] {
        assert!(has(&found, Relation::Read, path), "read {path}: {found:?}");
    }
    assert!(found.iter().any(|l| l.rel == Relation::MadeBy), "the change: {found:?}");
    assert!(has(&found, Relation::CommittedIn, &commit[..8]), "the commit: {found:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn open_shows_the_card() {
    let env = Env::new();
    let orchestrator = Steps::new(|n, _| match n {
        0 => spawn_call("s", vec![agent("explore", "map the parsers")]),
        1 => open_memory("o1", "explore-1"),
        _ => text_reply("done"),
    });
    let explorer = replies(vec![text_reply(&explore_ret("two parsers were found"))]);
    run(&env, fleet(&orchestrator, explorer, replies(vec![])), ask()).await;
    let results = orchestrator.results();
    let shown = results.last().cloned().unwrap_or_default();
    let header = shown.lines().next().unwrap_or("");
    assert!(header.starts_with(&stable_id(&env, "explore-1")), "{shown}");
    let cells: Vec<&str> = header.split(" | ").collect();
    assert_eq!(cells.len(), 5, "{header}");
    assert_eq!(cells[1], "agent");
    assert!(cells[3].contains("map the parsers"), "the first line of the brief: {header}");
    assert!(cells[4].contains("works-on:") || cells[4].contains("spawned-by:"), "{header}");
    assert!(shown.contains("two parsers were found"), "the return text: {shown}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_memory_names_its_worker() {
    let env = Env::new();
    let implementor = replies(vec![
        tool_reply("", &[("n", "memory", json!({"op": "note", "text": "Totals are rounded half up because the clerks asked."}))]),
        write_c(),
        text_reply(&worker_ret(&["c.txt"], "made c")),
    ]);
    run(&env, fleet(&one_writer("note the rounding rule"), replies(vec![]), implementor), ask()).await;
    let id = stable_id(&env, "implementor-1");
    let found = links_of(&env, &id);
    let written = found
        .iter()
        .find(|l| l.rel == Relation::MadeBy && (l.from.starts_with("mem:") || l.from.starts_with("dec:")))
        .unwrap_or_else(|| panic!("the memory the helper wrote: {found:?}"));
    let back = links_of(&env, &written.from);
    assert!(back.iter().any(|l| l.rel == Relation::MadeBy && l.to.starts_with("turn:")), "{back:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn resumed_keeps_its_id_a_new_attempt_supersedes() {
    // The session is closed and resumed: its helper still has the same id under both names.
    let env = Env::new();
    let first = two_explorers();
    let session = run(&env, fleet(&first, explorer_script(), replies(vec![])), ask()).await;
    let id = stable_id(&env, "explore-1");
    let again = Steps::new(|n, _| match n {
        0 => open_memory("o9", "explore-1"),
        _ => text_reply("done"),
    });
    let prepared = prepare_in(env.teff_home(), &env.root).unwrap();
    let models = fleet(&again, replies(vec![]), replies(vec![]));
    let options = SessionOptions {
        resume: Some(session),
        approvals: Approvals::Interactive,
        builder: Some(Box::new(move |b: &mut teff_core::engine::EngineBuilder| {
            b.models(models);
        })),
        ..Default::default()
    };
    let (mut front, handle) = teff_core::session::open(prepared, options).unwrap();
    start(&mut front).await;
    turn(&mut front, "what did the helper do").await;
    finish(front, handle).await;
    let shown = again.results().last().cloned().unwrap_or_default();
    assert!(shown.starts_with(&id), "after a resume: {shown}");

    // A rejected task runs again: the second helper is a new id that supersedes the first.
    let env = Env::new();
    let script = replies(vec![
        workflow_kit::plan_call("p", "change a", vec![workflow_kit::task("T1", &["a.txt"])]),
        text_reply("planned"),
        text_reply(&worker_ret(&["a.txt"], "changed a")),
        text_reply(&reviewer_ret(false, &[("major", "a.txt:3", "off by one")])),
        text_reply(&worker_ret(&["a.txt"], "fixed a")),
        text_reply(&reviewer_ret(true, &[])),
    ]);
    run(&env, Fleet::single(script), planned_ask()).await;
    let (old, new) = (stable_id(&env, "worker-1"), stable_id(&env, "implementor-1"));
    assert_ne!(old, new);
    assert!(links_of(&env, &new).iter().any(|l| l.rel == Relation::Supersedes && l.from == new && l.to == old));
}
