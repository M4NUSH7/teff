//! Skills loaded by rule: `paths` and `stages` in a skill's frontmatter, the touched files and the stage of a session.

#[path = "suite/skills_support.rs"]
mod skills_support;
#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::json;
use skills_support::write_skill;
use teff_core::context::TurnInfo;
use teff_core::engine::{EngineError, Pipeline, Shared, Turn};
use teff_core::hooks::{Hook, HookEvent, HookKind, HookReply};
use teff_core::protocol::{CallId, Event, Op, Role, SessionId, ToolStatus};
use teff_core::session::Approvals;
use teff_core::skills::triggers::{SkillTriggers, set_stage};
use teff_core::skills::{Armed, BODY_TOKENS, InvocationLog, SKILL_TOOL, SkillMatcher, SkillTools, Skills};
use teff_core::testing::{ScriptedProvider, engine_with, test_home};
use teff_core::tool::ToolProvider;
use teff_store::TeffHome;
use tools_common::{Env, run, session_agent, tool};

const CAP: &str = "possibly relevant skills: ";

struct Rig {
    env: Env,
    skills: Arc<Skills>,
    warnings: Vec<String>,
    triggers: Arc<SkillTriggers>,
    matcher: SkillMatcher,
    session: SessionId,
}

/// `(name, extra frontmatter lines, body)` for each skill; the descriptions share no word with the prompts used here.
fn rig(specs: &[(&str, &str, &str)]) -> Rig {
    let env = Env::new();
    let home = TeffHome::at(env.home.clone());
    for (name, extra, body) in specs {
        write_skill(&home.skills(), name, name, &format!("Guards the {name} files."), extra, body);
    }
    let (skills, warnings) = Skills::load(&home, &env.root, &["workflow-reference".to_string()]);
    let skills = Arc::new(skills);
    let triggers = Arc::new(SkillTriggers::new());
    let log = Arc::new(InvocationLog::new(Some(env.db.clone())));
    let matcher = SkillMatcher::new(skills.clone(), None, log, Arc::new(Armed::default())).with_triggers(triggers.clone());
    Rig { env, skills, warnings, triggers, matcher, session: SessionId("rule-session".into()) }
}

impl Rig {
    fn info(&self, turn: u32) -> TurnInfo {
        TurnInfo { write_set: true, session: self.session.clone(), turn, role: Role::Orchestrator, prompt: "ping".into(), context_used: 0.1 }
    }

    async fn touch(&self, paths: &[&str]) -> HookReply {
        let event = HookEvent::PostTool {
            session: self.session.clone(),
            turn: 1,
            call: CallId("call".into()),
            role: Role::Orchestrator,
            tool: "edit".into(),
            input: json!({}),
            status: ToolStatus::Ok,
            exit_code: None,
            summary: None,
            error: None,
            paths: paths.iter().map(|p| p.to_string()).collect(),
            touched: paths.iter().map(|p| p.to_string()).collect(),
            bytes_before: None,
            bytes_after: None,
            compression: None,
        };
        self.triggers.run(&event).await
    }

    async fn build(&self, turn: u32) -> Option<String> {
        self.matcher.build(&self.info(turn)).await
    }

    /// A matcher over the same skills that reads `triggers`.
    fn matcher_for(&self, triggers: Arc<SkillTriggers>) -> SkillMatcher {
        SkillMatcher::new(self.skills.clone(), None, Arc::new(InvocationLog::new(None)), Arc::new(Armed::default())).with_triggers(triggers)
    }
}

type Found = Arc<Mutex<Option<Arc<SkillTriggers>>>>;

/// Runs `f` inside a turn of a real engine, where a `Shared` exists; `triggers` is registered in it when given.
/// Returns the triggers the `Shared` holds after `f`, if any.
async fn in_engine(triggers: Option<Arc<SkillTriggers>>, f: impl Fn(&Shared) + Send + Sync + 'static) -> Option<Arc<SkillTriggers>> {
    struct InTurn(Box<dyn Fn(&Shared) + Send + Sync>, Found);
    impl Pipeline for InTurn {
        fn turn<'a>(&'a self, t: &'a mut Turn<'_>, _prompt: String) -> BoxFuture<'a, Result<(), EngineError>> {
            Box::pin(async move {
                let shared = t.shared().as_ref();
                (self.0)(shared);
                *self.1.lock().unwrap() = shared.get::<SkillTriggers>();
                Ok(())
            })
        }
    }
    let found: Found = Arc::default();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let home = test_home(&root);
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "[judge]\nmode='off'\n[plan]\nenforce=false\n").unwrap();
    let pipeline = Arc::new(InTurn(Box::new(f), found.clone()));
    let (mut front, handle) = engine_with(&root, ScriptedProvider::new(vec![]), Approvals::DenyAll, move |b| {
        b.pipeline(pipeline);
        if let Some(t) = triggers {
            b.put(t);
        }
    });
    let wait = Duration::from_secs(60);
    loop {
        let event = tokio::time::timeout(wait, front.events.recv()).await.expect("event").expect("open");
        if matches!(event, Event::SessionStarted { .. }) {
            break;
        }
    }
    front.ops.send(Op::UserPrompt { images: Vec::new(), text: "go".into() }).await.unwrap();
    loop {
        let event = tokio::time::timeout(wait, front.events.recv()).await.expect("event").expect("open");
        if matches!(event, Event::TurnEnded { .. }) {
            break;
        }
    }
    front.ops.send(Op::Shutdown).await.unwrap();
    handle.wait().await.unwrap();
    found.lock().unwrap().take()
}

fn loaded(text: &str, name: &str) -> bool {
    text.contains(&format!("skill {name} (loaded)\n"))
}

#[test]
fn paths_and_stages_parse_as_lists() {
    let r = rig(&[("rule-one", "paths: [\"src/**/*.rs\", \"Cargo.toml\"]\nstages: [\"check\", \"verify\"]\n", "Body one.")]);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let skill = r.skills.get("rule-one").expect("the skill loads");
    assert_eq!(skill.paths, ["src/**/*.rs", "Cargo.toml"]);
    assert_eq!(skill.stages, ["check", "verify"]);
}

#[test]
fn a_plain_text_paths_key_is_an_error_naming_the_key() {
    let twenty_one: Vec<String> = (0..21).map(|i| format!("\"d{i}/**\"")).collect();
    let too_many = format!("paths: [{}]\n", twenty_one.join(", "));
    let r = rig(&[
        ("plain-text", "paths: src/**\n", "Body."),
        ("empty-list", "paths: []\n", "Body."),
        ("empty-stages", "stages: []\n", "Body."),
        ("too-many", too_many.as_str(), "Body."),
    ]);
    for name in ["plain-text", "empty-list", "empty-stages", "too-many"] {
        assert!(r.skills.get(name).is_none(), "{name} loaded");
    }
    let text = r.warnings.join("\n");
    assert!(text.contains("`paths` must be a list of 1 to 20 globs"), "{text}");
    assert!(text.contains("`stages` must be a list of 1 to 20"), "{text}");
    assert_eq!(r.warnings.len(), 4, "{:?}", r.warnings);
}

#[tokio::test]
async fn a_skill_without_the_keys_behaves_as_before() {
    let r = rig(&[("plain-one", "", "Plain body.")]);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    let skill = r.skills.get("plain-one").unwrap();
    assert!(skill.paths.is_empty() && skill.stages.is_empty());
    r.touch(&["src/lib.rs"]).await;
    assert_eq!(r.build(1).await, None);
    assert!(r.triggers.due(&r.session, &r.skills).is_empty());
}

#[tokio::test]
async fn a_matching_path_loads_the_skill_at_the_next_turn_start() {
    let r = rig(&[("rust-rule", "paths: [\"src/**\"]\n", "Rust rule marker.")]);
    assert_eq!(r.build(1).await, None);
    r.touch(&["src/lib.rs"]).await;
    let got = r.build(2).await.expect("the skill is due");
    assert!(loaded(&got, "rust-rule"), "{got}");
    assert!(got.contains("Rust rule marker."), "{got}");
    r.touch(&["docs/readme.md"]).await;
    assert_eq!(r.build(3).await, None, "a path outside the glob is not a trigger");
}

#[tokio::test]
async fn the_current_stage_loads_a_stage_skill() {
    let r = rig(&[("stage-rule", "stages: [\"check\"]\n", "Stage rule marker.")]);
    let session = r.session.clone();
    let used = in_engine(Some(r.triggers.clone()), move |shared| set_stage(shared, &session, "build")).await.expect("the triggers are in the shared state");
    let matcher = r.matcher_for(used.clone());
    assert_eq!(matcher.build(&r.info(1)).await, None, "another stage is not the skill's stage");
    let session = r.session.clone();
    let used = in_engine(Some(used), move |shared| set_stage(shared, &session, "check")).await.expect("the triggers are in the shared state");
    let got = r.matcher_for(used).build(&r.info(2)).await.expect("the stage skill is due");
    assert!(loaded(&got, "stage-rule"), "{got}");
    assert!(got.contains("Stage rule marker."), "{got}");
}

#[tokio::test]
async fn a_served_trigger_is_not_served_twice() {
    let r = rig(&[("rust-rule", "paths: [\"src/**\"]\n", "Rust rule marker.")]);
    r.touch(&["src/lib.rs"]).await;
    assert!(r.build(1).await.is_some_and(|s| loaded(&s, "rust-rule")));
    assert_eq!(r.build(2).await, None);
    r.touch(&["src/lib.rs"]).await;
    assert_eq!(r.build(3).await, None, "the same path set was already served");
    assert!(r.triggers.due(&r.session, &r.skills).is_empty());
}

#[tokio::test]
async fn a_new_path_serves_again() {
    let r = rig(&[("rust-rule", "paths: [\"src/**\"]\n", "Rust rule marker.")]);
    r.touch(&["src/lib.rs"]).await;
    assert!(r.build(1).await.is_some_and(|s| loaded(&s, "rust-rule")));
    r.touch(&["src/other.rs"]).await;
    let again = r.build(2).await.expect("a new path serves the skill again");
    assert!(loaded(&again, "rust-rule"), "{again}");
}

#[tokio::test]
async fn at_most_two_load_and_the_rest_are_named() {
    let specs: Vec<(&str, &str, &str)> = ["aa-rule", "bb-rule", "cc-rule", "dd-rule"].iter().map(|n| (*n, "paths: [\"src/**\"]\n", "Body.")).collect();
    let r = rig(&specs);
    assert_eq!(r.triggers.due(&r.session, &r.skills), Vec::<String>::new());
    r.touch(&["src/lib.rs"]).await;
    let got = r.build(1).await.expect("skills are due");
    assert!(loaded(&got, "aa-rule") && loaded(&got, "bb-rule"), "{got}");
    assert!(!loaded(&got, "cc-rule") && !loaded(&got, "dd-rule"), "{got}");
    assert_eq!(got.matches("(loaded)").count(), 2, "{got}");
    assert!(got.contains(&format!("{CAP}cc-rule, dd-rule; load with the skill tool")), "{got}");
}

#[tokio::test]
async fn a_user_invocation_skill_is_never_loaded_by_rule() {
    let r = rig(&[("hand-rule", "invocation: user\npaths: [\"src/**\"]\nstages: [\"check\"]\n", "Hand body.")]);
    assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    r.touch(&["src/lib.rs"]).await;
    assert!(r.triggers.due(&r.session, &r.skills).is_empty());
    assert!(r.build(1).await.is_none_or(|s| !loaded(&s, "hand-rule")));
}

#[tokio::test]
async fn a_big_body_is_named_not_loaded() {
    let big = "word ".repeat(BODY_TOKENS * 2);
    let r = rig(&[("huge-rule", "paths: [\"src/**\"]\n", big.as_str())]);
    r.touch(&["src/lib.rs"]).await;
    let got = r.build(1).await.expect("the skill is named");
    assert!(!got.contains("(loaded)"), "{got}");
    assert!(got.contains(&format!("{CAP}huge-rule; load with the skill tool")), "{got}");
}

#[tokio::test]
async fn nothing_loads_mid_turn() {
    let r = rig(&[("rust-rule", "paths: [\"src/**\"]\n", "Rust rule marker.")]);
    assert!(r.triggers.wants(HookKind::PostTool, Some("edit")));
    assert!(!r.triggers.wants(HookKind::PreTool, Some("edit")));
    let reply = r.touch(&["src/lib.rs"]).await;
    assert!(reply.decision.is_none() && reply.reason.is_none() && reply.input.is_none() && reply.context.is_none(), "{reply:?}");
    r.env.db.flush().unwrap();
    let rows: i64 = r.env.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM skill_invocations", [], |row| row.get(0))?)).unwrap();
    assert_eq!(rows, 0, "the event alone loaded a skill");
    assert!(r.build(2).await.is_some_and(|s| loaded(&s, "rust-rule")));
}

#[tokio::test]
async fn the_model_can_still_load_it() {
    let r = rig(&[("rust-rule", "paths: [\"src/**\"]\n", "Rust rule marker.")]);
    r.touch(&["src/lib.rs"]).await;
    let provider = SkillTools::new(r.skills.clone(), Arc::new(InvocationLog::new(Some(r.env.db.clone()))));
    let tools = provider.tools(&session_agent());
    assert_eq!(tools[0].def().name, SKILL_TOOL);
    let out = run(&tool(&tools, SKILL_TOOL), json!({"name": "rust-rule"}), &r.env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Ok, "{}", out.content);
    assert!(out.content.contains("Rust rule marker."), "{}", out.content);
}

#[tokio::test]
async fn set_stage_without_triggers_does_nothing() {
    let r = rig(&[("stage-rule", "stages: [\"check\"]\n", "Stage rule marker.")]);
    let session = r.session.clone();
    let _ = in_engine(None, move |shared| set_stage(shared, &session, "check")).await;
    assert!(r.triggers.due(&r.session, &r.skills).is_empty());
    assert_eq!(r.build(1).await, None);
}

#[tokio::test]
async fn the_session_end_drops_the_touched_paths() {
    let r = rig(&[("rust-rule", "paths: [\"src/**\"]\n", "Rust rule marker.")]);
    r.touch(&["src/lib.rs"]).await;
    r.triggers.run(&HookEvent::SessionEnd { session: r.session.clone() }).await;
    assert_eq!(r.build(1).await, None, "the touched paths of an ended session are gone");
}
