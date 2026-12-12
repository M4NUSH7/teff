//! The `workflow-reference` skill shipped in the binary: it loads on an empty home, matches the registry, and loads by rule.

#[path = "suite/skills_support.rs"]
mod skills_support;
#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use std::sync::Arc;

use serde_json::json;
use skills_support::write_skill;
use teff_core::agents::files::AGENT_FILE_KEYS;
use teff_core::config::schema::Registry;
use teff_core::context::TurnInfo;
use teff_core::hooks::{Hook, HookEvent, HookKind};
use teff_core::protocol::{CallId, Role, SessionId, ToolStatus};
use teff_core::skills::triggers::SkillTriggers;
use teff_core::skills::{Armed, BODY_TOKENS, Invocation, InvocationLog, Scope, SkillMatcher, Skills, bundled};
use teff_core::tokens;
use teff_store::TeffHome;
use tools_common::Env;

const NAME: &str = "workflow-reference";
const SECTIONS: [&str; 7] = ["Files", "Workflow file", "Stages", "Agent file", "Hooks", "Edit loop", "Limits"];
const STAGE_KEYS: [&str; 8] = [
    "workflow.stage.id",
    "workflow.stage.after",
    "workflow.stage.run",
    "workflow.stage.agent",
    "workflow.stage.sizes",
    "workflow.stage.gate",
    "workflow.stage.max_rounds",
    "workflow.stage.timeout",
];

/// What `Skills::load` gives on an empty home, and its warnings.
fn load(disabled: &[String]) -> (Env, Skills, Vec<String>) {
    let env = Env::new();
    let home = TeffHome::at(env.home.clone());
    let (skills, warnings) = Skills::load(&home, &env.root, disabled);
    (env, skills, warnings)
}

/// The body of the shipped skill; panics when the loader does not provide it.
fn body() -> String {
    let (_env, skills, _) = load(&[]);
    skills.get(NAME).unwrap_or_else(|| panic!("`{NAME}` is not among the loaded skills")).body.clone()
}

#[test]
fn the_bundled_skill_parses_without_a_warning() {
    let (_env, skills, warnings) = load(&[]);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(skills.get(NAME).is_some(), "`{NAME}` is missing");
    assert_eq!(bundled::skills().iter().map(|(name, _)| *name).collect::<Vec<_>>(), [NAME], "one bundled skill");
    assert!(bundled::skills()[0].1.starts_with("---\n"), "the text is a SKILL.md");
}

#[test]
fn the_body_is_within_1800_tokens() {
    let text = body();
    assert!(tokens::count(&text) <= 1800, "{} tokens", tokens::count(&text));
    const { assert!(1800 < BODY_TOKENS, "the limit leaves room under the rule-load cap") };
    assert!(tokens::count(&text) > 200, "the body is not an empty page");
}

#[test]
fn the_frontmatter_is_as_specified() {
    let (env, skills, _) = load(&[]);
    let skill = skills.get(NAME).unwrap_or_else(|| panic!("`{NAME}` is missing"));
    assert_eq!(skill.name, NAME);
    assert_eq!(skill.invocation, Invocation::Auto);
    assert_eq!(skill.paths, [".teff/workflows/**", ".teff/agents/**"]);
    assert!(skill.stages.is_empty());
    assert!(skill.hook.split_whitespace().count() <= teff_core::skills::HOOK_WORDS, "{}", skill.hook);
    assert!(!skill.description.trim().is_empty() && !skill.description.contains('\n'), "{}", skill.description);
    assert_eq!(skill.scope, Scope::Global);
    assert_eq!(skill.dir, TeffHome::at(env.home.clone()).skills().join(NAME));
}

#[test]
fn the_sections_come_in_order() {
    let text = body();
    let headings: Vec<&str> = text.lines().filter_map(|l| l.strip_prefix("## ")).map(str::trim).collect();
    assert_eq!(headings, SECTIONS, "the seven `##` headings, in order");
}

#[test]
fn no_drift_against_the_registry() {
    let text = body();
    let registry = Registry::shared();
    let mut seen = 0;
    for piece in text.split('`').skip(1).step_by(2) {
        if piece.starts_with("workflow.") && piece.chars().all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_') {
            seen += 1;
            assert!(registry.get(piece).is_some(), "`{piece}` is not a registry key");
        }
    }
    assert!(seen >= STAGE_KEYS.len(), "{seen} backticked keys");
    for key in STAGE_KEYS {
        assert!(registry.get(key).is_some(), "{key} is not a registry key: the test list is stale");
        assert!(text.contains(key), "{key} is missing from the body");
    }
}

#[test]
fn all_agent_keys_and_hook_events_appear() {
    let text = body();
    assert_eq!(AGENT_FILE_KEYS.len(), 19);
    assert_eq!(HookKind::ALL.len(), 13);
    for (key, _) in AGENT_FILE_KEYS {
        assert!(text.contains(key), "agent key `{key}` is missing");
    }
    for kind in HookKind::ALL {
        assert!(text.contains(kind.as_str()), "hook event `{}` is missing", kind.as_str());
    }
}

#[test]
fn the_edit_loop_names_the_commands() {
    let text = body();
    let loop_at = text.find("## Edit loop").expect("an `## Edit loop` section");
    let limits_at = text.find("## Limits").expect("a `## Limits` section");
    let section = &text[loop_at..limits_at];
    for command in ["teff workflow check", "teff workflow show", "teff workflow new", "teff workflow keys", "teff agents trust"] {
        assert!(section.contains(command), "`{command}` is missing from the edit loop");
    }
    assert!(section.contains("help(topic)"));
    let (check, show) = (section.find("teff workflow check").unwrap(), section.find("teff workflow show").unwrap());
    assert!(check < show, "check comes before show");
    assert!(section.contains("file:line key: found, accepted"), "the line shape is explained");
    let limits = &text[limits_at..];
    assert!(limits.contains(".teff/trust"), "the limits name the trust folder: {limits}");
}

#[test]
fn a_user_skill_of_the_same_name_replaces_it() {
    let env = Env::new();
    let home = TeffHome::at(env.home.clone());
    write_skill(&home.skills(), NAME, NAME, "My own workflow notes.", "", "User body marker.");
    let (skills, warnings) = Skills::load(&home, &env.root, &[]);
    assert!(warnings.is_empty(), "{warnings:?}");
    let skill = skills.get(NAME).expect("the user skill loads");
    assert!(skill.body.contains("User body marker."), "{}", skill.body);
    assert_eq!(skill.description, "My own workflow notes.");
    assert_eq!(skills.all().filter(|s| s.name == NAME).count(), 1, "one skill of that name");

    let project = env.root.join(".teff").join("skills");
    write_skill(&project, NAME, NAME, "Project notes.", "", "Project body marker.");
    let (skills, _) = Skills::load(&home, &env.root, &[]);
    assert!(skills.get(NAME).is_some_and(|s| s.body.contains("Project body marker.")), "the project skill wins");
}

#[test]
fn a_disabled_name_removes_it() {
    let (_env, skills, warnings) = load(&[NAME.to_string()]);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(skills.get(NAME).is_none());
    assert!(!bundled::skills().is_empty(), "the bundled list itself is not filtered");
}

#[tokio::test]
async fn touching_a_workflow_file_loads_it_by_rule() {
    let env = Env::new();
    let home = TeffHome::at(env.home.clone());
    let (skills, warnings) = Skills::load(&home, &env.root, &[]);
    assert!(warnings.is_empty(), "{warnings:?}");
    let skills = Arc::new(skills);
    let triggers = Arc::new(SkillTriggers::new());
    let log = Arc::new(InvocationLog::new(Some(env.db.clone())));
    let matcher = SkillMatcher::new(skills.clone(), None, log, Arc::new(Armed::default())).with_triggers(triggers.clone());
    let session = SessionId("workflow-ref".into());
    let info = |turn: u32| TurnInfo { write_set: true, session: session.clone(), turn, role: Role::Orchestrator, prompt: "ping".into(), context_used: 0.1 };

    assert!(matcher.build(&info(1)).await.is_none_or(|s| !s.contains(&format!("skill {NAME} (loaded)"))), "nothing before a touch");
    let path = ".teff/workflows/fast.toml".to_string();
    let event = HookEvent::PostTool {
        session: session.clone(),
        turn: 1,
        call: CallId("call".into()),
        role: Role::Orchestrator,
        tool: "edit".into(),
        input: json!({}),
        status: ToolStatus::Ok,
        exit_code: None,
        summary: None,
        error: None,
        paths: vec![path.clone()],
        touched: vec![path],
        bytes_before: None,
        bytes_after: None,
        compression: None,
    };
    triggers.run(&event).await;
    let got = matcher.build(&info(2)).await.expect("the skill is due after the touch");
    assert!(got.contains(&format!("skill {NAME} (loaded)\n")), "{got}");
    let marker = body_marker(&skills);
    assert!(got.contains(&marker), "the body follows the header: {got}");
}

/// A line of the body that identifies it in a loaded section.
fn body_marker(skills: &Skills) -> String {
    skills.get(NAME).expect("loaded").body.lines().find(|l| l.starts_with("## Files")).expect("a `## Files` heading").to_string()
}
