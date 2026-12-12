#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use teff_core::bench_live::Arm;
use teff_core::config::{Config, Harness, HarnessCell, Loaded, Workflow};
use teff_core::context::{
    Context, DynamicSection, InstructionsPart, Prefix, PrefixPart, RequestParams, SessionInfo,
};
use teff_core::engine::Compactor;
use teff_core::lifecycle::Lifecycle;
use teff_core::memory::ask::{AskAnswer, AskPipeline, AskRequest, Coverage, Packet};
use teff_core::memory::{MemoryStore, MemoryType, NewMemory, Retrieval};
use teff_core::protocol::{OutputStyle, Role, SessionId};
use teff_core::skills::{IndexPart, Skills};
use teff_core::sot::{Keyword, SotState, Vocabulary, VocabularyPart};
use teff_core::tool::{Tool, ToolCx, ToolOutput, ToolProvider};
use teff_core::tools::{Hit, ReadShaper, SearchShaper};
use teff_gate::ask::Asker;
use teff_gate::protocol::{Answer, Card, Decoded, Question};
use tools_common::{Env, lines, session_agent, session_tools, tool};

const WAIT: Duration = Duration::from_secs(10);

async fn call(tool: &Arc<dyn Tool>, input: Value, cx: &ToolCx) -> ToolOutput {
    tokio::time::timeout(WAIT, tools_common::run(tool, input, cx))
        .await
        .unwrap()
}

fn set(cell: &HarnessCell, edit: impl FnOnce(&mut Harness)) {
    let mut harness = cell.get();
    edit(&mut harness);
    cell.set(harness);
}

struct Shape;
impl ReadShaper for Shape {
    fn shape(&self, _: &str, _: &str, _: &ToolCx) -> Option<String> {
        Some("file outline".into())
    }
}
impl SearchShaper for Shape {
    fn shape(&self, _: &[Hit], _: u32, _: &ToolCx) -> Option<String> {
        Some("search outline".into())
    }
}

#[test]
fn all_thirteen_controls_default_on_are_registered_and_are_not_lockable() {
    let base = Config::default();
    assert_eq!(base.harness.overrides(), json!({}));
    let rows = teff_core::config::schema::keys::harness::rows();
    assert_eq!(rows.len(), 13);
    for row in rows {
        assert!(!row.lockable, "{}", row.path);
        assert_eq!(row.default, Some(toml::Value::Boolean(true)));
        let key = row.path.strip_prefix("harness.").unwrap();
        let text = format!("harness.{key} = false\n");
        let parsed: Config = toml::from_str(&text).unwrap();
        let mut expected = json!({});
        if let Some(prompt) = key.strip_prefix("prompt.") {
            expected["prompt"] = json!({});
            expected["prompt"][prompt] = json!(false);
        } else {
            expected[key] = json!(false);
        }
        assert_eq!(parsed.harness.overrides(), expected, "{}", row.path);
    }
}

#[tokio::test]
async fn read_trim_changes_only_read_shaping_and_pointers_on_the_next_call() {
    let env = Env::new();
    env.write("file.txt", &lines(100));
    let provider = env.provider(env.no_rtk(), &[]);
    provider.read_shaper(Arc::new(Shape));
    let read = tool(&provider.tools(&session_agent()), "read");
    let cx = env.cx("read");
    let on = call(&read, json!({"path":"file.txt"}), &cx).await;
    assert_eq!(on.content, "file outline");
    assert!(on.compression.is_some());
    set(&cx.harness, |h| h.read_trim = false);
    for _ in 0..2 {
        let off = call(&read, json!({"path":"file.txt"}), &cx).await;
        assert_eq!(
            off.content,
            (1..=100)
                .map(|n| format!("{n}\tline {n}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        assert!(off.compression.is_none());
    }
    assert_eq!(cx.harness().overrides(), json!({"read_trim":false}));
    let range = call(
        &read,
        json!({"path":"file.txt","start_line":3,"end_line":4}),
        &cx,
    )
    .await;
    assert_eq!(range.content, "3\tline 3\n4\tline 4");
    set(&cx.harness, |h| h.read_trim = true);
    call(&read, json!({"path":"file.txt"}), &cx).await;
    let pointer = call(&read, json!({"path":"file.txt"}), &cx).await;
    assert!(pointer.content.contains("unchanged since"));
}

#[tokio::test]
async fn search_shape_changes_only_search_output_and_does_not_follow_cut() {
    let env = Env::new();
    env.write("file.txt", &"needle padding for search\n".repeat(30));
    let provider = env.provider(env.no_rtk(), &[]);
    provider.search_shaper(Arc::new(Shape));
    let search = tool(&provider.tools(&session_agent()), "search");
    let cx = env.cx("search");
    let input = json!({"pattern":"needle"});
    let on = call(&search, input.clone(), &cx).await;
    assert_eq!(on.content, "search outline");
    set(&cx.harness, |h| h.cut = false);
    assert_eq!(call(&search, input.clone(), &cx).await.content, on.content);
    set(&cx.harness, |h| h.search_shape = false);
    let off = call(&search, input.clone(), &cx).await;
    assert!(
        off.content
            .contains("file.txt:1: needle padding for search")
    );
    assert_eq!(off.content.lines().count(), 30);
    assert!(off.compression.is_none());
    set(&cx.harness, |h| h.search_shape = true);
    assert_eq!(call(&search, input, &cx).await.content, on.content);
}

#[cfg(unix)]
#[tokio::test]
async fn rtk_rewriting_changes_per_call_and_is_isolated_between_sessions() {
    use std::os::unix::fs::PermissionsExt;
    let env = Env::new();
    let path = env.write("rtk", "#!/bin/sh\nprintf 'echo rewritten'\n");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let shell = tool(&env.provider(path, &[]).tools(&session_agent()), "shell");
    let cx = env.cx("shell");
    let other = env.cx("other-session");
    let input = json!({"command":"echo original"});
    let on = call(&shell, input.clone(), &cx).await;
    assert_eq!(on.content, "exit 0\nrewritten");
    set(&cx.harness, |h| h.rtk = false);
    assert_eq!(
        call(&shell, input.clone(), &cx).await.content,
        "exit 0\noriginal"
    );
    assert_eq!(
        call(&shell, input.clone(), &other).await.content,
        on.content
    );
    set(&cx.harness, |h| h.rtk = true);
    assert_eq!(call(&shell, input, &cx).await.content, on.content);
}

#[tokio::test]
async fn cut_changes_shell_shaping_without_changing_read_trim() {
    let env = Env::new();
    let output = lines(2000);
    env.write("large.txt", &output);
    let tools = session_tools(&env);
    let shell = tool(&tools, "shell");
    let cx = env.cx("shell");
    let input = json!({"command":"cat large.txt"});
    let on = call(&shell, input.clone(), &cx).await;
    assert!(on.content.contains("lines omitted"));
    assert!(on.compression.is_some());
    set(&cx.harness, |h| h.cut = false);
    let off = call(&shell, input, &cx).await;
    assert!(off.content.contains("line 1000\n"));
    assert!(!off.content.contains("lines omitted"));
    assert!(off.compression.is_none());
    assert!(cx.harness().read_trim);
    let read = tool(&tools, "read");
    call(&read, json!({"path":"large.txt"}), &cx).await;
    let pointer = call(&read, json!({"path":"large.txt"}), &cx).await;
    assert!(pointer.content.contains("unchanged since"));
}

fn info(env: &Env) -> SessionInfo {
    let mut settings = tools_common::settings(Workflow::default());
    settings.instructions.project = Some(Loaded {
        path: env.root.join("TEFF.md"),
        text: "project instructions".into(),
    });
    SessionInfo {
        session: SessionId("prompt".into()),
        role: Role::Orchestrator,
        root: env.root.clone(),
        settings: Arc::new(settings),
        style: OutputStyle::Efficient,
    }
}

#[test]
fn output_rules_off_keeps_safety_and_work_rules_in_both_styles() {
    let env = Env::new();
    let mut info = info(&env);
    for style in [OutputStyle::Efficient, OutputStyle::Descriptive] {
        info.style = style;
        Arc::make_mut(&mut info.settings).config.harness = Harness::default();
        let on = Prefix::build(&[], &info, vec![]);
        assert_eq!(
            on.system,
            teff_core::context::system_prompt(style).trim_end()
        );
        Arc::make_mut(&mut info.settings)
            .config
            .harness
            .prompt
            .output_rules = false;
        let off = Prefix::build(&[], &info, vec![]);
        assert!(!off.system.contains("Output rules:"));
        assert!(off.system.contains("Never cut errors"));
        assert_eq!(
            on.system.split("Trust rules:").nth(1),
            off.system.split("Trust rules:").nth(1)
        );
    }
}

#[test]
fn instructions_off_omits_only_the_instruction_files() {
    let env = Env::new();
    let mut info = info(&env);
    let on = InstructionsPart.render(&info).unwrap();
    assert!(on.contains("project instructions"));
    Arc::make_mut(&mut info.settings)
        .config
        .harness
        .prompt
        .instructions = false;
    assert_eq!(InstructionsPart.render(&info), None);
    assert!(
        Prefix::build(&[], &info, vec![])
            .system
            .contains("Trust rules:")
    );
}

#[test]
fn sot_off_omits_only_the_vocabulary() {
    let env = Env::new();
    let mut info = info(&env);
    let mut vocabulary = Vocabulary::default();
    vocabulary
        .add(Keyword {
            name: "AUTH".into(),
            description: "authentication".into(),
            active: true,
            paths: vec![],
        })
        .unwrap();
    let part = VocabularyPart::new(Arc::new(SotState::new(
        env.root.clone(),
        vocabulary,
        None,
        None,
    )));
    let on = part.render(&info).unwrap();
    assert!(on.contains("AUTH: authentication"));
    Arc::make_mut(&mut info.settings).config.harness.prompt.sot = false;
    assert_eq!(part.render(&info), None);
    assert!(InstructionsPart.render(&info).is_some());
}

#[test]
fn skills_index_off_omits_only_the_skill_index() {
    let env = Env::new();
    let mut info = info(&env);
    let home = teff_store::TeffHome::at(env.home.clone());
    let path = home.skills().join("example");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("SKILL.md"), "---\nname: example\ndescription: An example skill.\nhook: Example hook\n---\nSkill body.\n").unwrap();
    let (skills, warnings) = Skills::load(&home, &env.root, &[]);
    assert!(warnings.is_empty(), "{warnings:?}");
    let part = IndexPart::new(Arc::new(skills));
    assert!(
        part.render(&info)
            .unwrap()
            .contains("example: Example hook")
    );
    Arc::make_mut(&mut info.settings)
        .config
        .harness
        .prompt
        .skills_index = false;
    assert_eq!(part.render(&info), None);
    assert!(InstructionsPart.render(&info).is_some());
}

fn dynamic_context(harness: HarnessCell) -> Context {
    let mut context = Context::new(Prefix {
        system: "safety".into(),
        tools: vec![],
        session: String::new(),
        project: String::new(),
        pieces: vec![],
    });
    context.set_harness(harness);
    context.set_dynamic(vec![
        (DynamicSection::Agents, "agents marker".into()),
        (DynamicSection::Clock, "clock marker".into()),
        (DynamicSection::Memories, "memory marker".into()),
        (DynamicSection::Gate, "gate marker".into()),
        (DynamicSection::Plan, "plan marker".into()),
        (DynamicSection::Hooks, "hooks marker".into()),
        (DynamicSection::Reminder, "reminder marker".into()),
        (DynamicSection::UserShell, "shell marker".into()),
    ]);
    context
}

fn dynamic_text(context: &Context) -> String {
    context
        .request(&RequestParams::default())
        .messages
        .iter()
        .flat_map(|message| &message.parts)
        .filter_map(|part| {
            if let teff_provider::Part::Text(text) = part {
                Some(text.as_str())
            } else {
                None
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn turn_state_off_omits_agents_and_clock_and_keeps_required_sections() {
    let cell = HarnessCell::default();
    let context = dynamic_context(cell.clone());
    let on = dynamic_text(&context);
    let before = context.breakdown();
    set(&cell, |h| h.prompt.turn_state = false);
    let off = dynamic_text(&context);
    assert!(on.contains("agents marker") && on.contains("clock marker"));
    assert!(!off.contains("agents marker") && !off.contains("clock marker"));
    for marker in [
        "gate marker",
        "plan marker",
        "hooks marker",
        "reminder marker",
        "shell marker",
        "memory marker",
    ] {
        assert!(off.contains(marker));
    }
    assert!(
        context.breakdown().rows.iter().map(|(_, n)| n).sum::<u64>()
            < before.rows.iter().map(|(_, n)| n).sum::<u64>()
    );
    set(&cell, |h| h.prompt.turn_state = true);
    assert_eq!(dynamic_text(&context), on);
}

/// A pipeline whose packet text is one fixed memory line.
struct Fixed;

impl AskPipeline for Fixed {
    fn ask(&self, _req: &AskRequest, _budget_tokens: usize) -> Result<AskAnswer, String> {
        let coverage = Coverage { searched: 1, candidates: 1, passed: 1 };
        let packet = Packet { items: Vec::new(), coverage, no_record: false };
        Ok(AskAnswer { packet, text: "memories:\nGo files use tabs and gofmt".into() })
    }
}

/// An asker that answers yes to every question.
fn yes_asker() -> Arc<Asker> {
    Arc::new(Asker::scripted(Arc::new(|_use, _card: &Card, qs: &[Question]| {
        qs.iter()
            .map(|_| Answer { probabilities: vec![0.95], decoded: Decoded::Noul(true), checkpoint: "test".into(), cached: false })
            .collect()
    })))
}

async fn memory_toggle(edit: impl FnOnce(&mut Harness)) {
    let env = Env::new();
    let store = Arc::new(MemoryStore::new(env.db.clone()));
    store
        .insert(&NewMemory::new(
            "Go files use tabs and gofmt",
            MemoryType::Convention,
        ))
        .unwrap();
    let cell = HarnessCell::default();
    let retrieval = Retrieval::new(store, Some(yes_asker()), 1500)
        .with_pipeline(Arc::new(Fixed))
        .with_harness(cell.clone());
    let on = tokio::time::timeout(WAIT, retrieval.build("Go files gofmt"))
        .await
        .unwrap()
        .unwrap();
    assert!(on.contains("Go files use tabs and gofmt"));
    set(&cell, edit);
    assert_eq!(
        tokio::time::timeout(WAIT, retrieval.build("Go files gofmt"))
            .await
            .unwrap(),
        None
    );
    let context = dynamic_context(cell.clone());
    let off = dynamic_text(&context);
    assert!(!off.contains("memory marker"));
    assert!(off.contains("gate marker") && off.contains("clock marker"));
    cell.set(Harness::default());
    assert_eq!(
        tokio::time::timeout(WAIT, retrieval.build("Go files gofmt"))
            .await
            .unwrap(),
        Some(on)
    );
}

#[tokio::test]
async fn memory_inject_off_skips_retrieval_until_enabled_again() {
    memory_toggle(|h| h.memory_inject = false).await;
}

#[tokio::test]
async fn prompt_memory_off_skips_retrieval_until_enabled_again() {
    memory_toggle(|h| h.prompt.memory = false).await;
}

#[test]
fn compaction_off_ignores_compact_at_and_rotates_at_ninety_percent() {
    let cell = HarnessCell::default();
    let lifecycle = Lifecycle::new(0.4).with_harness(cell.clone());
    assert!(lifecycle.due(0.4));
    set(&cell, |h| h.compaction = false);
    assert!(!lifecycle.due(0.4));
    assert!(!lifecycle.due(0.899));
    assert!(lifecycle.due(0.9));
    assert!(cell.get().stubs);
    set(&cell, |h| h.compaction = true);
    assert!(lifecycle.due(0.4));
}

#[test]
fn bench_arms_are_independent_config_overlays() {
    let baseline = HarnessCell::default();
    let mut overlay = Harness::default();
    Arm::NoCompression.patch_harness(&mut overlay);
    let measured = HarnessCell::new(overlay);
    assert_eq!(
        measured.get().overrides(),
        json!({"rtk":false,"cut":false,"read_trim":false,"search_shape":false})
    );
    assert_eq!(baseline.get(), Harness::default());
    assert!(measured.get().memory_inject && measured.get().stubs && measured.get().compaction);
    Arm::Baseline.patch_harness(&mut overlay);
    assert_eq!(overlay, Harness::default());
}

#[test]
fn session_overrides_load_harness_controls_at_start() {
    let env = Env::new();
    let home = teff_store::TeffHome::at(env.home.clone());
    let prepared = teff_core::session::prepare_in(home.clone(), &env.root).unwrap();
    let library = teff_store::Library::open(&home).unwrap();
    let overrides = [
        ("harness.cut".into(), "false".into()),
        ("harness.prompt.sot".into(), "false".into()),
    ];
    let (settings, _) = teff_core::config::load_with_session(
        &home,
        &prepared.project,
        &library,
        &env.root,
        &overrides,
    )
    .unwrap();
    assert_eq!(
        settings.config.harness.overrides(),
        json!({"cut":false,"prompt":{"sot":false}})
    );
}
