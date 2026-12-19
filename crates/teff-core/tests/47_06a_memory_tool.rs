//! The one `memory` tool: ask, open and note, in place of the two lookup tools (47-06a).

#[path = "suite/memory_support.rs"]
mod support;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use support::*;
use teff_core::config::{Config, HarnessCell, Instructions, MemoryMode, Settings, TrustState, Workflow};
use teff_core::facts::{Fact, FactKind, Facts};
use teff_core::memory::ask::{AskAnswer, AskPipeline, AskRequest, Coverage, Packet, PacketItem};
use teff_core::memory::eval::{EvalSet, score_agentic};
use teff_core::memory::ids::mem_display;
use teff_core::memory::recall::{Keys, RecallIndex, RecallKind, RecallRow};
use teff_core::memory::support::PacketLog;
use teff_core::memory::tools::MemoryTools;
use teff_core::memory::{Filter, Memory, MemoryStore, MemoryType, NewMemory, Trust, VerifyState};
use teff_core::protocol::{CallId, Role, SessionId, ToolStatus};
use teff_core::sot::{Keyword, SotState, Vocabulary};
use teff_core::testing::{ScriptedProvider, tool_reply};
use teff_core::tool::{ActionKind, AgentInfo, Tool, ToolCx, ToolOutput, ToolProvider};
use teff_store::Db;

const T0: i64 = 1_762_500_000_000;
const FULL_ID: &str = "0191abcdef0123456789abcdefa1b2c3";
const DESCRIPTION: &str = "Project memory. ask(question, scope?, since?, exhaustive?) answers from evidence or says no record; open(id, section?) shows one record; note(text) saves one decision with its reason. Rows start with an id that open and code accept. Example: {\"op\":\"ask\",\"question\":\"why did we drop the local judge?\"}";

struct Rig {
    _tmp: tempfile::TempDir,
    db: Arc<Db>,
    root: PathBuf,
    folder: PathBuf,
    settings: Arc<Settings>,
    index: RecallIndex,
}

fn settings(mode: MemoryMode, budget: u32) -> Arc<Settings> {
    let mut s = Settings {
        config: Config::default(),
        workflow: Workflow::default(),
        instructions: Instructions::default(),
        trust: TrustState::NotNeeded,
        warnings: Vec::new(),
    };
    s.config.memory.mode = mode;
    s.config.context.memory_budget = budget;
    Arc::new(s)
}

fn rig_with(mode: MemoryMode, budget: u32) -> Rig {
    let (tmp, db) = open_db();
    let root = tmp.path().join("project");
    let folder = tmp.path().join("folder");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&folder).unwrap();
    let index = RecallIndex::new(db.clone(), Default::default());
    Rig { _tmp: tmp, db, root, folder, settings: settings(mode, budget), index }
}

fn rig() -> Rig {
    rig_with(MemoryMode::Auto, 1500)
}

fn cx(r: &Rig, session: &str, turn: u32) -> ToolCx {
    let (_, cancel) = tokio::sync::watch::channel(false);
    ToolCx {
        session: SessionId::from(session),
        turn,
        call: CallId("memory-call".into()),
        role: Role::Orchestrator,
        agent: None,
        root: r.root.clone(),
        folder: r.folder.clone(),
        db: r.db.clone(),
        harness: HarnessCell::new(r.settings.config.harness),
        settings: r.settings.clone(),
        index: None,
        write_set: None,
        cancel,
        access: None,
        jobs: None,
    }
}

fn agent() -> AgentInfo {
    AgentInfo { role: Role::Orchestrator, depth: 0, writes: false, mcp: Vec::new(), skills: None }
}

fn tools_of(r: &Rig) -> MemoryTools {
    MemoryTools::new(r.db.clone(), r.root.clone(), r.settings.clone())
}

/// The one tool of `tools`, failing the test when the provider offers anything else.
fn memory_tool(tools: &MemoryTools) -> Arc<dyn Tool> {
    let mut list = tools.tools(&agent());
    let names: Vec<String> = list.iter().map(|t| t.def().name.clone()).collect();
    assert_eq!(names, ["memory"], "the provider offers exactly the memory tool");
    list.remove(0)
}

/// What the engine does: the permission step, then the call.
async fn run(tool: &Arc<dyn Tool>, cx: &ToolCx, input: Value) -> ToolOutput {
    match tool.actions(&input, cx) {
        Ok(_) => tool.call(input, cx).await,
        Err(e) => ToolOutput::failed(e.to_string()),
    }
}

fn ok(out: ToolOutput) -> String {
    assert_eq!(out.status, ToolStatus::Ok, "failed: {}", out.content);
    out.content
}

fn failed(out: ToolOutput) -> String {
    assert_eq!(out.status, ToolStatus::Failed, "succeeded: {}", out.content);
    out.content
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn packet() -> Packet {
    Packet {
        items: vec![PacketItem {
            id: "mem:gold".into(),
            date: "2026-03-04".into(),
            kind: "memory".into(),
            cite: "mem:gold".into(),
            commit: None,
            lines: vec!["Gold evidence line".into()],
        }],
        coverage: Coverage { searched: 10, candidates: 3, passed: 1 },
        no_record: false,
    }
}

fn answer() -> AskAnswer {
    AskAnswer {
        packet: packet(),
        text: "mem:gold 2026-03-04 memory\nGold evidence line\nAnswer only from the lines above.".into(),
    }
}

/// A pipeline returning a fixed answer (or error) and keeping every request it saw.
struct Fake {
    answer: AskAnswer,
    error: Option<String>,
    seen: Mutex<Vec<(AskRequest, usize)>>,
}

impl Fake {
    fn new(error: Option<&str>) -> Arc<Fake> {
        Arc::new(Fake { answer: answer(), error: error.map(str::to_string), seen: Mutex::new(Vec::new()) })
    }

    fn seen(&self) -> Vec<(AskRequest, usize)> {
        self.seen.lock().unwrap().clone()
    }
}

impl AskPipeline for Fake {
    fn ask(&self, req: &AskRequest, budget_tokens: usize) -> Result<AskAnswer, String> {
        self.seen.lock().unwrap().push((req.clone(), budget_tokens));
        match &self.error {
            Some(error) => Err(error.clone()),
            None => Ok(self.answer.clone()),
        }
    }
}

fn recall_row(id: &str, body: &str, path: &str) -> RecallRow {
    RecallRow {
        id: id.into(),
        kind: RecallKind::Memory,
        at: T0,
        line: format!("line of {id}"),
        body: body.into(),
        keys: Keys { path: path.into(), ..Keys::default() },
        trust: Trust::Harness,
        verify: VerifyState::Unchecked,
        source_ref: id.into(),
        valid_from: Some(T0),
        valid_to: None,
    }
}

fn all_memories(r: &Rig) -> Vec<Memory> {
    MemoryStore::new(r.db.clone()).list(&Filter::default()).unwrap()
}

fn keyword(name: &str, paths: &[&str]) -> Keyword {
    Keyword { name: name.into(), description: format!("about {name}"), active: true, paths: strings(paths) }
}

fn commit(db: &Db, sha: &str, session: &str, at: i64) {
    let (sha, session) = (sha.to_string(), session.to_string());
    db.write(move |tx| {
        tx.execute(
            "INSERT INTO commits (sha, session_id, turn, paths, subject, made_by_teff, at) VALUES (?1, ?2, 3, '[]', 'a commit', 1, ?3)",
            (sha, session, at),
        )?;
        Ok(())
    })
    .unwrap();
}

fn tool_fact(facts: &Facts, turn: u32, tool: &str, paths: &[&str]) {
    let mut fact = Fact::new(FactKind::Tool);
    fact.tool = Some(tool.into());
    fact.paths = strings(paths);
    fact.exit_code = Some(0);
    facts.record(&SessionId::from("s1"), turn, fact);
}

#[test]
fn tools_returns_one_tool_named_memory() {
    let r = rig();
    let tool = memory_tool(&tools_of(&r));
    assert_eq!(tool.def().name, "memory");
    assert!(tool.def().read_only);
    let c = cx(&r, "s1", 1);
    for input in [
        json!({"op": "ask", "question": "why argon2?"}),
        json!({"op": "open", "id": "mem:gold"}),
        json!({"op": "note", "text": "chose argon2 for the audit"}),
    ] {
        let actions = tool.actions(&input, &c).unwrap();
        assert_eq!(actions.len(), 1, "one action for {input}");
        assert!(matches!(actions[0].kind, ActionKind::Internal), "internal for {input}");
    }
    let off = rig_with(MemoryMode::Off, 1500);
    assert!(tools_of(&off).tools(&agent()).is_empty(), "no tool when the mode is off");
}

#[tokio::test]
async fn schema_requires_op_and_rejects_unknown_fields() {
    let r = rig();
    let tool = memory_tool(&tools_of(&r));
    let schema = &tool.def().schema;
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(schema["required"], json!(["op"]));
    for field in ["op", "question", "scope", "since", "exhaustive", "id", "section", "text"] {
        assert!(schema["properties"].get(field).is_some(), "{field} is a property: {schema}");
    }
    assert_eq!(schema["properties"]["exhaustive"]["type"], "boolean");
    let mut ops: Vec<String> = schema["properties"]["op"]["enum"]
        .as_array()
        .expect("op is an enum")
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    ops.sort();
    assert_eq!(ops, ["ask", "note", "open"]);
    assert_eq!(tool.def().description, DESCRIPTION);
    let c = cx(&r, "s1", 1);
    let message = failed(run(&tool, &c, json!({"op": "ask", "question": "why?", "bogus": 1})).await);
    assert!(message.contains("bogus"), "the unknown field is named: {message}");
}

#[tokio::test]
async fn each_malformed_call_names_the_next_step() {
    let r = rig();
    let tool = memory_tool(&tools_of(&r));
    let c = cx(&r, "s1", 1);
    let cases = [
        (json!({}), "memory needs op: ask, open or note"),
        (json!({"op": "zap"}), "memory needs op: ask, open or note"),
        (json!({"op": "ask"}), "memory ask needs a question"),
        (json!({"op": "open"}), "memory open needs an id; get ids from ask"),
        (json!({"op": "note"}), "memory note needs text: the reason for the decision"),
        (json!({"op": "ask", "question": "why?", "text": "a reason"}), "text belongs to op note"),
        (json!({"op": "open", "id": "mem:x", "question": "why?"}), "question belongs to op ask"),
        (json!({"op": "note", "text": "a reason", "id": "mem:x"}), "id belongs to op open"),
    ];
    for (input, message) in cases {
        assert_eq!(failed(run(&tool, &c, input.clone()).await), message, "for {input}");
    }
}

#[tokio::test]
async fn ask_calls_the_pipeline_and_returns_the_rendered_packet() {
    let r = rig_with(MemoryMode::Auto, 777);
    let fake = Fake::new(None);
    let log = Arc::new(PacketLog::new());
    let tool = memory_tool(&tools_of(&r).with_pipeline(fake.clone()).with_log(log.clone()));
    let c = cx(&r, "s1", 3);
    let out = run(
        &tool,
        &c,
        json!({"op": "ask", "question": "why argon2?", "scope": "AUTH", "since": "2026-01-15", "exhaustive": true}),
    )
    .await;
    assert_eq!(ok(out), answer().text, "the output is the rendered packet");
    let jan_15 = chrono::NaiveDate::from_ymd_opt(2026, 1, 15).unwrap().and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp_millis();
    let first = AskRequest { question: "why argon2?".into(), scope: Some("AUTH".into()), since: Some(jan_15), exhaustive: true };
    assert_eq!(fake.seen(), vec![(first, 777)], "the request fields and the budget");
    assert_eq!(log.get(&SessionId::from("s1"), 3), vec![packet()], "the packet is logged for the session and turn");
    assert!(log.get(&SessionId::from("s1"), 4).is_empty());
    ok(run(&tool, &c, json!({"op": "ask", "question": "plain", "since": "1700000000000"})).await);
    let second = AskRequest { question: "plain".into(), scope: None, since: Some(1_700_000_000_000), exhaustive: false };
    assert_eq!(fake.seen()[1], (second, 777), "epoch milliseconds pass through");
    let failing = Fake::new(Some("the index is empty"));
    let tool = memory_tool(&tools_of(&r).with_pipeline(failing).with_log(log));
    assert_eq!(failed(run(&tool, &c, json!({"op": "ask", "question": "why?"})).await), "the index is empty");
}

#[tokio::test]
async fn ask_without_a_pipeline_fails_plainly() {
    let r = rig();
    let tool = memory_tool(&tools_of(&r));
    let c = cx(&r, "s1", 1);
    assert_eq!(
        failed(run(&tool, &c, json!({"op": "ask", "question": "why argon2?"})).await),
        "memory ask is not available in this session"
    );
}

#[tokio::test]
async fn open_resolves_ids_and_sections() {
    let r = rig();
    let mut memory = NewMemory::new("Use argon2 for password hashing", MemoryType::Decision);
    memory.id = Some(FULL_ID.into());
    memory.created_at = Some(T0);
    MemoryStore::new(r.db.clone()).insert(&memory).unwrap();
    r.index.reindex(false).unwrap();
    r.index.upsert(&recall_row("md:docs/guide.md#install", "Run the installer then restart the shell.", "docs/guide.md")).unwrap();
    let tool = memory_tool(&tools_of(&r));
    let c = cx(&r, "s1", 1);
    let full = ok(run(&tool, &c, json!({"op": "open", "id": format!("mem:{FULL_ID}")})).await);
    assert!(full.contains("Use argon2 for password hashing"), "{full}");
    assert!(full.lines().any(|l| l == "cite: current"), "the cite line is present: {full}");
    let display = ok(run(&tool, &c, json!({"op": "open", "id": mem_display(FULL_ID, T0)})).await);
    assert!(display.contains("Use argon2 for password hashing"), "{display}");
    assert!(display.lines().any(|l| l == "cite: current"), "{display}");
    let section = ok(run(&tool, &c, json!({"op": "open", "id": "md:docs/guide.md", "section": "Install"})).await);
    assert!(section.contains("Run the installer then restart the shell."), "{section}");
    assert!(!section.contains("cite:"), "only a memory has a cite line: {section}");
}

#[tokio::test]
async fn open_unknown_id_fails_with_the_next_step() {
    let r = rig();
    let tool = memory_tool(&tools_of(&r));
    let c = cx(&r, "s1", 1);
    assert_eq!(
        failed(run(&tool, &c, json!({"op": "open", "id": "mem:nosuchid"})).await),
        "no record for mem:nosuchid; use ask to find it"
    );
    assert_eq!(
        failed(run(&tool, &c, json!({"op": "open", "id": "banana"})).await),
        "no record for banana; use ask to find it"
    );
}

#[tokio::test]
async fn note_stores_one_decision_with_session_turn_files_commit_and_tags() {
    let r = rig();
    session(&r.db, "s1", None, "orchestrator");
    let facts = Facts::new(r.db.clone());
    tool_fact(&facts, 3, "edit", &["src/auth/login.rs"]);
    tool_fact(&facts, 3, "test", &["src/billing/invoice.rs"]);
    tool_fact(&facts, 2, "edit", &["other/x.rs"]);
    commit(&r.db, "11111111aaaaaaaa", "s1", 1000);
    commit(&r.db, "22222222bbbbbbbb", "s1", 2000);
    r.db.flush().unwrap();
    let mut vocab = Vocabulary::default();
    for k in [keyword("AUTH", &["src/auth/**"]), keyword("BILLING", &["src/billing/**"]), keyword("OTHER", &["other/**"])] {
        vocab.add(k).unwrap();
    }
    let sot = Arc::new(SotState::new(r.root.clone(), vocab, None, None));
    let tool = memory_tool(&tools_of(&r).with_sot(sot));
    let c = cx(&r, "s1", 3);
    let text = "chose argon2 because the audit demanded a memory-hard hash";
    let out = ok(run(&tool, &c, json!({"op": "note", "text": text})).await);
    let all = all_memories(&r);
    assert_eq!(all.len(), 1, "one row");
    let m = &all[0];
    assert_eq!(out, format!("noted {}", mem_display(&m.id, m.created_at)));
    assert_eq!(m.kind, MemoryType::Decision);
    assert_eq!(m.content, text);
    assert_eq!(m.why.as_deref(), Some(text));
    assert_eq!(m.trust, Trust::Model);
    for source in ["turn:s1:3", "src/auth/login.rs", "src/billing/invoice.rs", "commit:22222222"] {
        assert!(m.sources.iter().any(|s| s == source), "{source} in {:?}", m.sources);
    }
    for source in ["other/x.rs", "commit:11111111"] {
        assert!(!m.sources.iter().any(|s| s == source), "{source} not in {:?}", m.sources);
    }
    assert_eq!(m.sot_tags, ["AUTH", "BILLING"]);
}

#[tokio::test]
async fn note_duplicate_is_reported() {
    let r = rig();
    session(&r.db, "s1", None, "orchestrator");
    let tool = memory_tool(&tools_of(&r));
    let c = cx(&r, "s1", 2);
    let input = json!({"op": "note", "text": "keep tokens short lived"});
    let first = ok(run(&tool, &c, input.clone()).await);
    let all = all_memories(&r);
    assert_eq!(all.len(), 1);
    let display = mem_display(&all[0].id, all[0].created_at);
    assert_eq!(first, format!("noted {display}"));
    let second = ok(run(&tool, &c, input).await);
    assert_eq!(second, format!("already noted as {display}"));
    assert_eq!(all_memories(&r).len(), 1, "still one row");
}

#[tokio::test]
async fn note_over_200_characters_is_refused() {
    let r = rig();
    session(&r.db, "s1", None, "orchestrator");
    let tool = memory_tool(&tools_of(&r));
    let c = cx(&r, "s1", 2);
    let text = "x".repeat(201);
    assert_eq!(
        failed(run(&tool, &c, json!({"op": "note", "text": text})).await),
        "a note is at most 200 characters; this one has 201: shorten it to the reason alone"
    );
    assert!(all_memories(&r).is_empty(), "no row");
}

#[tokio::test]
async fn agentic_eval_uses_the_memory_tool() {
    const SET: &str = r#"
[[question]]
id = "q1"
category = "who"
text = "Which record covers the gold evidence"
pinned_commit = "107fee6f"
pinned_date = "2026-11-07"
gold = ["mem:gold"]
phrased_by = "author"
"#;
    let r = rig();
    let fake = Fake::new(None);
    let tools = tools_of(&r).with_pipeline(fake).with_log(Arc::new(PacketLog::new())).tools(&agent());
    let c = cx(&r, "eval-test", 1);
    let set = EvalSet::parse(SET).unwrap();
    let provider = ScriptedProvider::new(vec![tool_reply(
        "",
        &[("c1", "memory", json!({"op": "ask", "question": "which record covers the gold evidence"}))],
    )]);
    let report = tokio::time::timeout(Duration::from_secs(5), score_agentic(&set, 1, &provider, "scripted-1", &tools, &c))
        .await
        .unwrap()
        .unwrap();
    let requests = provider.requests();
    assert_eq!(requests[0].tools.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["memory"]);
    assert_eq!(report.questions[0].turns_to_first_gold, Some(1), "the id in the ask result is a hit");
    assert!(report.questions[0].hit);
    assert_eq!(report.overall.hits, 1);
}
