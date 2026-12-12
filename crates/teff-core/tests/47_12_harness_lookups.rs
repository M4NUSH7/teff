//! The harness lookups: the memories section from the pipeline's packet, a path's first touch and a plan's paths (47-12).

#[path = "suite/memory_support.rs"]
mod support;

use std::sync::{Arc, Mutex};

use serde_json::json;
use support::*;
use teff_core::config::{Config, Instructions, MemoryMode, RecallWeights, Settings, TrustState, Workflow};
use teff_core::gate::MemorySource;
use teff_core::hooks::{Hook, HookEvent, HookKind};
use teff_core::memory::ask::{AskAnswer, AskPipeline, AskRequest, Coverage, Packet, PacketItem};
use teff_core::memory::harness_lookups::{PathTouch, PlanMemory, plan_notes};
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Retrieval, Trust, VerifyState};
use teff_core::protocol::{CallId, Role, SessionId, ToolStatus};
use teff_gate::ask::Asker;
use teff_gate::evidence::MemoryRef;
use teff_store::{Db, new_id, now_ms};

const PROMPT: &str = "how should I format Go files with tabs?";
const PACKET_TEXT: &str =
    "Memory records (searched 4, candidates 1, passed 1):\nmem:abc | 2026-01-01 | memory | cite: current\n> Go files use tabs";
const PATH: &str = "src/login.rs";

/// A pipeline that returns one answer and records every request and budget it was given.
struct Fake {
    answer: AskAnswer,
    calls: Mutex<Vec<(AskRequest, usize)>>,
}

impl Fake {
    fn new(answer: AskAnswer) -> Arc<Fake> {
        Arc::new(Fake { answer, calls: Mutex::new(Vec::new()) })
    }

    fn calls(&self) -> Vec<(AskRequest, usize)> {
        self.calls.lock().unwrap().clone()
    }
}

impl AskPipeline for Fake {
    fn ask(&self, req: &AskRequest, budget_tokens: usize) -> Result<AskAnswer, String> {
        self.calls.lock().unwrap().push((req.clone(), budget_tokens));
        Ok(self.answer.clone())
    }
}

fn found() -> AskAnswer {
    let item = PacketItem {
        id: "mem:abc".into(),
        date: "2026-01-01".into(),
        kind: "memory".into(),
        cite: "current".into(),
        commit: None,
        lines: vec!["Go files use tabs".into()],
    };
    AskAnswer {
        packet: Packet { items: vec![item], coverage: Coverage { searched: 4, candidates: 1, passed: 1 }, no_record: false },
        text: PACKET_TEXT.into(),
    }
}

fn nothing() -> AskAnswer {
    AskAnswer {
        packet: Packet { items: Vec::new(), coverage: Coverage { searched: 4, candidates: 0, passed: 0 }, no_record: true },
        text: "no record\nSearched 4 cards, 0 candidates, 0 passed.".into(),
    }
}

/// A store with four memories about Go files, so the prompt has keyword hits.
fn memories() -> (tempfile::TempDir, Arc<MemoryStore>) {
    let (tmp, db) = open_db();
    let store = Arc::new(MemoryStore::new(db));
    for text in [
        "Go files use tabs -> run gofmt",
        "tabs in Makefiles are required",
        "prefer short commit messages",
        "format of Go files is checked in CI by gofmt",
    ] {
        store.insert(&NewMemory::new(text, MemoryType::Convention)).unwrap();
    }
    (tmp, store)
}

#[tokio::test]
async fn retrieval_adds_the_packet_text_when_the_gate_passes() {
    let (_tmp, store) = memories();
    let fake = Fake::new(found());
    let part = Retrieval::new(store.clone(), Some(asker(|_, _| yes())), 1500).with_pipeline(fake.clone());
    let got = part.build(PROMPT).await.expect("the packet makes a section");
    assert!(got.contains(PACKET_TEXT), "{got}");
    assert!(teff_core::tokens::count(&got) <= 1500, "within the budget");
    let calls = fake.calls();
    assert_eq!(calls.len(), 1, "one pipeline call for the prompt");
    assert_eq!(calls[0].0.question, PROMPT, "the prompt is the question");
    assert_eq!(calls[0].1, 1500, "the memory budget is the packet budget");
    let tight = Retrieval::new(store, Some(asker(|_, _| yes())), 5).with_pipeline(fake);
    let small = tight.build(PROMPT).await;
    assert!(small.is_none_or(|text| teff_core::tokens::count(&text) <= 5), "a small budget is never exceeded");
}

#[tokio::test]
async fn retrieval_adds_nothing_for_no_record() {
    let (_tmp, store) = memories();
    let fake = Fake::new(nothing());
    let part = Retrieval::new(store, Some(asker(|_, _| yes())), 1500).with_pipeline(fake.clone());
    assert_eq!(part.build(PROMPT).await, None, "a no-record packet gives no section");
    assert_eq!(fake.calls().len(), 1, "the pipeline was asked");
}

#[tokio::test]
async fn retrieval_adds_nothing_when_the_gate_fails_or_no_keywords() {
    let (_tmp, store) = memories();
    let fake = Fake::new(found());
    let refused = Retrieval::new(store.clone(), Some(asker(|_, _| no())), 1500).with_pipeline(fake.clone());
    assert_eq!(refused.build(PROMPT).await, None, "the gate says no");
    let keywordless = Retrieval::new(store, Some(asker(|_, _| yes())), 1500).with_pipeline(fake.clone());
    assert_eq!(keywordless.build("ok, go on").await, None, "no keywords");
    assert!(fake.calls().is_empty(), "neither made a pipeline call");
}

#[tokio::test]
async fn there_is_no_unfiltered_fallback() {
    let (_tmp, store) = memories();
    let unavailable = Arc::new(Asker::new(Arc::new(teff_core::tokens::count), None));
    for judge in [Some(unavailable), None] {
        let got = Retrieval::new(store.clone(), judge.clone(), 1500).build(PROMPT).await;
        assert_eq!(got, None, "no judge answering and no pipeline: no section");
        let piped = Retrieval::new(store.clone(), judge, 1500).with_pipeline(Fake::new(found())).build(PROMPT).await;
        assert_eq!(piped, None, "no judge answering: no section even with a pipeline");
    }
}

fn settings(mode: MemoryMode) -> Settings {
    let mut config = Config::default();
    config.memory.mode = mode;
    Settings { config, workflow: Workflow::default(), instructions: Instructions::default(), trust: TrustState::NotNeeded, warnings: Vec::new() }
}

struct Rig {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    store: MemoryStore,
    index: RecallIndex,
}

fn rig() -> Rig {
    let (tmp, db) = open_db();
    session(&db, "s1", None, "orchestrator");
    Rig {
        store: MemoryStore::new(db.clone()),
        index: RecallIndex::new(db.clone(), RecallWeights::default()),
        db,
        _tmp: tmp,
    }
}

impl Rig {
    fn hook(&self, mode: MemoryMode) -> PathTouch {
        PathTouch::new(self.db.clone(), Arc::new(settings(mode)))
    }

    /// A live decision-type memory whose recall row names `path`.
    fn put_decision(&self, id: &str, path: &str, line: &str, at: i64) {
        let mut memory = NewMemory::new(line, MemoryType::Decision);
        memory.id = Some(id.into());
        memory.created_at = Some(at);
        self.store.insert(&memory).unwrap();
        self.index.reindex(false).unwrap();
        let row = RecallRow {
            id: format!("mem:{id}"),
            kind: RecallKind::Memory,
            at,
            line: line.into(),
            body: String::new(),
            keys: Keys { path: path.into(), meta: "memory decision status:fresh".into(), ..Keys::default() },
            trust: Trust::Harness,
            verify: VerifyState::Unchecked,
            source_ref: format!("mem:{id}"),
            valid_from: Some(at),
            valid_to: None,
        };
        self.index.upsert(&row).unwrap();
    }

    /// A failed tool call on `path` a moment ago, so no later success hides it.
    fn put_failure(&self, path: &str, error: &str) {
        let args = (new_id(), json!([path]).to_string(), error.to_string(), now_ms());
        self.db
            .write(move |tx| {
                tx.execute(
                    "INSERT INTO turn_facts (id, session_id, turn, seq, kind, tool, paths, error, detail, created_at)
                     VALUES (?1, 's1', 1, (SELECT coalesce(max(seq), 0) + 1 FROM turn_facts WHERE session_id = 's1' AND turn = 1), 'tool', 'edit', ?2, ?3, NULL, ?4)",
                    args,
                )?;
                Ok(())
            })
            .unwrap();
    }
}

fn post_tool(status: ToolStatus, error: Option<&str>, paths: &[&str]) -> HookEvent {
    HookEvent::PostTool {
        session: SessionId("s1".into()),
        turn: 1,
        call: CallId("c1".into()),
        role: Role::Implementor,
        tool: "edit".into(),
        input: json!({}),
        status,
        exit_code: None,
        summary: None,
        error: error.map(str::to_string),
        paths: paths.iter().map(|p| p.to_string()).collect(),
        touched: Vec::new(),
        bytes_before: None,
        bytes_after: None,
        compression: None,
    }
}

fn is_empty(reply: &teff_core::hooks::HookReply) -> bool {
    reply.context.as_deref().is_none_or(str::is_empty) && reply.decision.is_none() && reply.input.is_none()
}

#[tokio::test]
async fn path_touch_names_a_decision_once_per_path() {
    let r = rig();
    r.put_decision("dm0001", PATH, "Login lookups are cached per session", 1_000);
    r.put_decision("dm0002", "src/other.rs", "Other files keep their own cache", 2_000);
    let hook = r.hook(MemoryMode::Auto);
    assert!(hook.wants(HookKind::PostTool, None), "the hook asks for the post-tool event");
    assert!(!hook.wants(HookKind::UserPrompt, None));
    let first = hook.run(&post_tool(ToolStatus::Ok, None, &[PATH])).await;
    let line = first.context.expect("a line on the first touch");
    assert!(line.starts_with("memory: "), "{line}");
    assert!(line.contains("dm0001") && line.contains("Login lookups are cached per session"), "{line}");
    assert_eq!((line.lines().count(), line.chars().count() <= 200), (1, true), "one short line: {line}");
    let second = hook.run(&post_tool(ToolStatus::Ok, None, &[PATH])).await;
    assert!(is_empty(&second), "the second touch of the same path is silent: {second:?}");
    let other = hook.run(&post_tool(ToolStatus::Ok, None, &["src/other.rs"])).await;
    assert!(other.context.is_some_and(|text| text.contains("dm0002")), "another path is looked up");
}

#[tokio::test]
async fn path_touch_ignores_denied_and_failed_calls() {
    let r = rig();
    r.put_decision("dm0001", PATH, "Login lookups are cached per session", 1_000);
    let hook = r.hook(MemoryMode::Auto);
    for (status, error) in [(ToolStatus::Denied, None), (ToolStatus::Failed, Some("boom")), (ToolStatus::Ok, Some("boom"))] {
        let reply = hook.run(&post_tool(status, error, &[PATH])).await;
        assert!(is_empty(&reply), "{status:?} with {error:?} is ignored: {reply:?}");
    }
    let bare = hook.run(&post_tool(ToolStatus::Ok, None, &[])).await;
    assert!(is_empty(&bare), "a call with no paths is ignored");
    let later = hook.run(&post_tool(ToolStatus::Ok, None, &[PATH])).await;
    assert!(later.context.is_some_and(|text| text.contains("dm0001")), "the ignored calls did not mark the path seen");
}

#[tokio::test]
async fn path_touch_caps_the_line_and_counts_extras() {
    let r = rig();
    for n in 1..=3 {
        let line = format!("decision {n} {}", "y".repeat(180));
        r.put_decision(&format!("dm000{n}"), PATH, &line, 1_000 * i64::from(n));
    }
    let reply = r.hook(MemoryMode::Auto).run(&post_tool(ToolStatus::Ok, None, &[PATH])).await;
    let line = reply.context.expect("a line");
    let head = line.strip_suffix(" (2 more: ask)").unwrap_or_else(|| panic!("the line ends with the count of extras: {line}"));
    assert!(head.starts_with("memory: "), "{line}");
    assert!(head.chars().count() <= 200, "{} characters before the count: {line}", head.chars().count());
    assert_eq!(line.lines().count(), 1, "{line}");
}

#[tokio::test]
async fn path_touch_is_silent_unless_mode_is_auto() {
    let r = rig();
    r.put_decision("dm0001", PATH, "Login lookups are cached per session", 1_000);
    for mode in [MemoryMode::Off, MemoryMode::OnRequest] {
        let reply = r.hook(mode).run(&post_tool(ToolStatus::Ok, None, &[PATH])).await;
        assert!(is_empty(&reply), "{mode:?} is silent: {reply:?}");
    }
    let auto = r.hook(MemoryMode::Auto).run(&post_tool(ToolStatus::Ok, None, &[PATH])).await;
    assert!(auto.context.is_some_and(|text| text.contains("dm0001")), "the same data speaks in auto mode");
}

#[test]
fn plan_notes_lists_contradicting_decisions_and_failures() {
    let r = rig();
    r.put_decision("dm0001", PATH, "Keep login sessions on the server", 1_000);
    r.put_decision("dm0002", PATH, "Login tokens expire in one hour", 2_000);
    r.put_decision("dm0003", "src/other.rs", "Other files keep their own cache", 3_000);
    r.put_failure(PATH, "exit 1: timeout after 30s");
    let notes = plan_notes(&r.db, &[PATH.to_string()]);
    assert_eq!(notes.len(), 3, "{notes:?}");
    assert!(notes[0].starts_with("contradicts ") && notes[0].contains("dm0002"), "newest decision first: {notes:?}");
    assert!(notes[0].ends_with(": Login tokens expire in one hour"), "{notes:?}");
    assert!(notes[1].starts_with("contradicts ") && notes[1].contains("dm0001"), "{notes:?}");
    assert!(notes[1].ends_with(": Keep login sessions on the server"), "{notes:?}");
    assert!(notes[2].contains(PATH) && notes[2].contains("timeout after 30s"), "the failure line last: {notes:?}");
    assert!(plan_notes(&r.db, &["src/none.rs".to_string()]).is_empty(), "a path with nothing recorded has no notes");
}

/// A source that answers the same way for every call.
struct Fixed;

impl MemorySource for Fixed {
    fn candidates(&self, _text: &str, _n: usize) -> Vec<MemoryRef> {
        vec![MemoryRef { id: "m1".into(), content: "Go files use tabs".into(), kind: "convention".into(), tags: vec!["GO".into()] }]
    }

    fn failures(&self, _paths: &[String]) -> Vec<String> {
        vec!["edit src/login.rs: earlier failure".into()]
    }
}

#[test]
fn plan_memory_appends_to_the_delegates_failures() {
    let r = rig();
    r.put_decision("dm0001", PATH, "Keep login sessions on the server", 1_000);
    let wrapped = PlanMemory::new(Fixed, r.db.clone());
    let paths = vec![PATH.to_string()];
    let got = wrapped.failures(&paths);
    let notes = plan_notes(&r.db, &paths);
    assert!(!notes.is_empty(), "the fixture has a note");
    assert_eq!(got[0], "edit src/login.rs: earlier failure", "the delegate's lines come first");
    assert_eq!(got[1..], notes[..], "then the plan notes");
    let (plain, wrapped_candidates) = (Fixed.candidates("tabs", 5), wrapped.candidates("tabs", 5));
    let pairs = |refs: &[MemoryRef]| refs.iter().map(|m| (m.id.clone(), m.content.clone())).collect::<Vec<_>>();
    assert_eq!(pairs(&wrapped_candidates), pairs(&plain), "candidates are the delegate's");
}
