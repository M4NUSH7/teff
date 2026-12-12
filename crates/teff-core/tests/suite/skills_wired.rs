//! The installed skills through the engine: the index in the request's system block, the
//! `skill` tool, `/skills` and `/<name>`, and a disabled skill leaving the next session.

use crate::commands_common;
use crate::skills_support as support;

use commands_common::*;
use serde_json::json;
use support::install_valid;
use teff_core::protocol::{Event, FrontEnd, Op};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with, text_reply, tool_reply};
use teff_provider::{ChatRequest, Part};

const PROMPT: &str = "my healthcheck and dockerfile entrypoint are failing";

async fn open(env: &Env, script: &ScriptedProvider) -> (FrontEnd, SessionHandle) {
    let (mut front, handle) = engine_with(&env.root, script.clone(), Approvals::Interactive, |_| {});
    start(&mut front).await;
    (front, handle)
}

async fn prompt(front: &mut FrontEnd, text: &str) {
    front.ops.send(Op::UserPrompt { text: text.into(), images: vec![] }).await.unwrap();
    until(front, |e| matches!(e, Event::TurnEnded { .. })).await;
}

fn texts(parts: &[Part]) -> String {
    parts.iter().filter_map(|p| if let Part::Text(t) = p { Some(t.as_str()) } else { None }).collect::<Vec<_>>().join("\n")
}

fn system(req: &ChatRequest) -> String {
    texts(&req.system)
}

fn last_message(req: &ChatRequest) -> String {
    texts(&req.messages.last().unwrap().parts)
}

fn rows(env: &Env, sql: &str) -> Vec<(String, String)> {
    env.db()
        .read(|c| {
            let mut stmt = c.prepare(sql)?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap()
}

#[tokio::test]
async fn the_index_the_tool_and_the_invocation_row_are_wired() {
    let env = Env::new();
    install_valid(&env.teff_home());
    env.library().touch(&env.project()).unwrap();
    env.library().set_setting(&env.project().id, "skills.disabled", "[\"workflow-reference\"]").unwrap();
    let script = ScriptedProvider::new(vec![
        tool_reply("", &[("c1", "skill", json!({"name": "docker-compose"}))]),
        text_reply("done"),
    ]);
    let (mut front, handle) = open(&env, &script).await;
    prompt(&mut front, PROMPT).await;
    finish(front, handle).await;

    let requests = script.requests();
    let first = &requests[0];
    let index = system(first);
    assert!(index.contains("skills (invoke with the skill tool):\n"), "{index}");
    let line = "docker-compose: Run and debug multi-container setups from compose files";
    assert!(index.lines().any(|l| l == line), "{index}");
    assert!(first.tools.iter().any(|t| t.name == "skill"));
    // No judge tier in the test home: the section only names the candidate.
    assert!(last_message(first).contains("possibly relevant skills: docker-compose; load with the skill tool"));
    let result = requests[1]
        .messages
        .iter()
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| if let Part::ToolResult { content, .. } = p { Some(content.as_str()) } else { None })
        .collect::<Vec<_>>()
        .join("
");
    assert!(result.contains("directory: ") && result.contains("# Docker Compose"), "{result}");
    assert_eq!(rows(&env, "SELECT how, skill FROM skill_invocations"), [("model".to_string(), "docker-compose".to_string())]);
    assert_eq!(rows(&env, "SELECT outcome, how FROM skill_invocations"), [("ok".to_string(), "model".to_string())]);
}

#[tokio::test]
async fn skills_list_enable_disable_and_the_next_session_honours_it() {
    let env = Env::new();
    install_valid(&env.teff_home());
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = open(&env, &script).await;
    let list = findings(&command(&mut front, "skills", "list").await);
    assert_eq!(list.iter().filter(|l| !l.starts_with("workflow-reference")).count(), 28, "{list:?}");
    assert!(list[0].starts_with("name") && list[0].contains("enabled"));
    let docker = list.iter().find(|l| l.starts_with("docker-compose")).unwrap();
    assert!(docker.contains("global") && docker.contains("auto") && docker.contains("yes"), "{docker}");
    assert!(list.iter().find(|l| l.starts_with("terraform-plan")).unwrap().contains("user"));

    let said = findings(&command(&mut front, "skills", "disable git-rebase").await);
    assert_eq!(said, ["Hid skill git-rebase (takes effect in the next session)"]);
    assert_eq!(
        env.library().setting(&env.project().id, "skills.disabled").unwrap().as_deref(),
        Some("[\"git-rebase\"]")
    );
    let again = findings(&command(&mut front, "skills", "disable git-rebase").await);
    assert_eq!(again, ["Skill git-rebase is already hidden"]);
    let list = findings(&command(&mut front, "skills", "list").await);
    assert!(list.iter().find(|l| l.starts_with("git-rebase")).unwrap().contains(" no "));
    assert_eq!(errors(&command(&mut front, "skills", "enable nope").await), ["No skill named nope"]);
    assert_eq!(errors(&command(&mut front, "skills", "hide nope").await), ["No skill named nope"]);
    assert_eq!(errors(&command(&mut front, "skills", "show nope").await), ["No skill named nope"]);
    assert!(errors(&command(&mut front, "skills", "frobnicate").await)[0].starts_with("usage:"));
    prompt(&mut front, "hello").await;
    finish(front, handle).await;
    assert!(system(&script.requests()[0]).contains("git-rebase: "), "this session still has it");

    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = open(&env, &script).await;
    prompt(&mut front, "hello").await;
    let said = findings(&command(&mut front, "skills", "enable git-rebase").await);
    assert_eq!(said, ["Showed skill git-rebase (takes effect in the next session)"]);
    let said = findings(&command(&mut front, "skills", "show git-rebase").await);
    assert_eq!(said, ["Skill git-rebase is already shown"]);
    finish(front, handle).await;
    let index = system(&script.requests()[0]);
    assert!(!index.contains("git-rebase: ") && index.contains("docker-compose: "), "{index}");
    assert!(index.lines().filter(|l| l.contains(": ") && !l.starts_with("skills")).count() >= 26);
}

#[tokio::test]
async fn the_skills_menu_lists_every_skill_and_space_toggles_the_selected_one() {
    let env = Env::new();
    install_valid(&env.teff_home());
    let script = ScriptedProvider::new(vec![]);
    let (mut front, handle) = open(&env, &script).await;
    let events = command(&mut front, "skills", "").await;
    let menu = menu_event(&events, "skills").expect("the menu opens");
    let rows = menu_rows(menu);
    assert_eq!(rows.iter().filter(|(k, _)| k != "workflow-reference").count(), 27);
    let docker = rows.iter().find(|(k, _)| k == "docker-compose").unwrap();
    assert_eq!(docker.1, ["docker-compose", "global", "auto", "yes", "0", "-"]);

    let events = menu_action(&mut front, "skills", Some("docker-compose"), "space", None).await;
    assert_eq!(findings(&events), ["Hid skill docker-compose (takes effect in the next session)"]);
    let rows = menu_rows(menu_event(&events, "skills").expect("the menu reopens"));
    assert_eq!(rows.iter().find(|(k, _)| k == "docker-compose").unwrap().1[3], "no");
    let events = menu_action(&mut front, "skills", Some("docker-compose"), "space", None).await;
    assert_eq!(findings(&events), ["Showed skill docker-compose (takes effect in the next session)"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn browse_hide_and_show_are_the_list_and_the_two_toggles() {
    let env = Env::new();
    install_valid(&env.teff_home());
    let script = ScriptedProvider::new(vec![]);
    let (mut front, handle) = open(&env, &script).await;

    let bare = menu_rows(menu_event(&command(&mut front, "skills", "").await, "skills").expect("bare opens the menu"));
    let browse = menu_rows(menu_event(&command(&mut front, "skills", "browse").await, "skills").expect("browse opens the menu"));
    assert_eq!(browse, bare);
    assert_eq!(browse.iter().filter(|(k, _)| k != "workflow-reference").count(), 27);

    let hid = findings(&command(&mut front, "skills", "hide docker-compose").await);
    assert_eq!(hid, ["Hid skill docker-compose (takes effect in the next session)"]);
    assert_eq!(
        env.library().setting(&env.project().id, "skills.disabled").unwrap().as_deref(),
        Some("[\"docker-compose\"]")
    );
    let again = findings(&command(&mut front, "skills", "hide docker-compose").await);
    assert_eq!(again, ["Skill docker-compose is already hidden"]);
    let list = findings(&command(&mut front, "skills", "list").await);
    assert!(list.iter().find(|l| l.starts_with("docker-compose")).unwrap().contains(" no "));
    let showed = findings(&command(&mut front, "skills", "show docker-compose").await);
    assert_eq!(showed, ["Showed skill docker-compose (takes effect in the next session)"]);
    let again = findings(&command(&mut front, "skills", "show docker-compose").await);
    assert_eq!(again, ["Skill docker-compose is already shown"]);
    // The `-` and `:` forms are the same as the space form.
    let said = findings(&command(&mut front, "skills-hide", "git-rebase").await);
    assert_eq!(said, ["Hid skill git-rebase (takes effect in the next session)"]);
    let said = findings(&command(&mut front, "skills:show", "git-rebase").await);
    assert_eq!(said, ["Showed skill git-rebase (takes effect in the next session)"]);
    finish(front, handle).await;
}

#[tokio::test]
async fn skill_commands_are_rows_of_kind_skill_with_a_short_summary() {
    use teff_core::protocol::CommandKind;
    let env = Env::new();
    install_valid(&env.teff_home());
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    let (_, events) = start(&mut front).await;
    let Some(Event::CommandList { commands }) = events.last() else { panic!("{events:?}") };
    let skills: Vec<&str> =
        commands.iter().filter(|c| c.kind == CommandKind::Skill).map(|c| c.name.as_str()).collect();
    assert!(skills.contains(&"docker-compose") && skills.contains(&"terraform-plan"), "{skills:?}");
    assert!(!skills.contains(&"git-rebase"), "a skill without a command has no row: {skills:?}");
    for row in commands.iter().filter(|c| c.kind == CommandKind::Skill) {
        assert!(!row.hidden && !row.summary.is_empty() && row.summary.chars().count() <= 60, "{row:?}");
        assert!(row.canonical.is_none() && row.parent.is_none(), "{row:?}");
    }
    let docker = commands.iter().find(|c| c.name == "docker-compose").unwrap();
    assert!(docker.summary.starts_with("Run and debug multi-container"), "{docker:?}");
    assert!(commands.iter().any(|c| c.kind == CommandKind::Command && c.name == "skills" && !c.hidden));
    finish(front, handle).await;
}

#[tokio::test]
async fn with_no_skills_the_menu_carries_an_empty_state_and_no_action() {
    let env = Env::new();
    let script = ScriptedProvider::new(vec![]);
    let (mut front, handle) = open(&env, &script).await;
    let events = command(&mut front, "skills", "").await;
    let Some(Event::Menu { empty, rows, .. }) = menu_event(&events, "skills") else { panic!("{events:?}") };
    assert!(rows.is_empty());
    let empty = empty.as_ref().expect("an empty state");
    assert_eq!(empty.status, "No skills yet.");
    assert_eq!(empty.key, None);
    assert_eq!(empty.action, None);
    assert_eq!(
        empty.cli.as_deref(),
        Some("put a SKILL.md folder in ~/.teff/skills or <project>/.teff/skills")
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn an_armed_skill_loads_the_body_and_the_arguments_with_the_next_prompt() {
    let env = Env::new();
    install_valid(&env.teff_home());
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = open(&env, &script).await;
    let said = findings(&command(&mut front, "skills", "invoke docker-compose fix the healthcheck").await);
    assert_eq!(said, ["skill docker-compose is loaded with your next prompt"]);
    assert!(findings(&command(&mut front, "terraform-plan", "").await).len() == 1, "a user-only skill has its command");
    let events = command(&mut front, "git-rebase", "").await;
    assert!(errors(&events).iter().any(|e| e.contains("git-rebase")), "command: false has none: {events:?}");
    prompt(&mut front, "an unrelated question").await;
    finish(front, handle).await;

    let section = last_message(&script.requests()[0]);
    assert!(section.contains("skill docker-compose (loaded)\ndirectory: "), "{section}");
    assert!(section.contains("arguments: fix the healthcheck"), "{section}");
    assert!(section.contains("skill terraform-plan (loaded)"), "{section}");
    let mut used = rows(&env, "SELECT skill, how FROM skill_invocations");
    used.sort();
    assert_eq!(used, [("docker-compose".to_string(), "user".to_string()), ("terraform-plan".to_string(), "user".to_string())]);
}

#[tokio::test]
async fn invoking_by_subcommand_and_an_unknown_name() {
    let env = Env::new();
    install_valid(&env.teff_home());
    let script = ScriptedProvider::new(vec![]);
    let (mut front, handle) = open(&env, &script).await;
    let said = findings(&command(&mut front, "skills", "invoke git-rebase squash these").await);
    assert_eq!(said, ["skill git-rebase is loaded with your next prompt"], "invoke works for a skill without a command");
    let problems = errors(&command(&mut front, "skills", "invoke nope").await);
    assert!(problems[0].starts_with("unknown skill `nope`; enabled skills: "), "{problems:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_skill_command_with_arguments_starts_a_turn_with_them_as_the_prompt() {
    let env = Env::new();
    install_valid(&env.teff_home());
    let script = ScriptedProvider::new(vec![text_reply("ok")]);
    let (mut front, handle) = open(&env, &script).await;
    let op = Op::SlashCommand { name: "docker-compose".into(), args: "fix the healthcheck".into() };
    front.ops.send(op).await.unwrap();
    let events = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    assert!(!findings(&events).iter().any(|l| l.contains("loaded with your next prompt")), "no arming line: the turn ran: {events:?}");
    finish(front, handle).await;

    let requests = script.requests();
    assert_eq!(requests.len(), 1);
    let sent = last_message(&requests[0]);
    assert!(sent.contains("skill docker-compose (loaded)\ndirectory: "), "{sent}");
    // The prompt is the last history message; the dynamic block is appended after it.
    let msgs = &requests[0].messages;
    let user = texts(&msgs[msgs.len() - 2].parts);
    assert_eq!(user, "fix the healthcheck", "{msgs:?}");
    assert!(!sent.contains("arguments:"), "{sent}");
    assert_eq!(rows(&env, "SELECT how, skill FROM skill_invocations"), [("user".to_string(), "docker-compose".to_string())]);
    assert_eq!(rows(&env, "SELECT outcome, how FROM skill_invocations"), [("ok".to_string(), "user".to_string())]);
}

#[tokio::test]
async fn a_blank_argument_keeps_arming_and_a_disabled_skill_is_not_a_prompt_command() {
    let env = Env::new();
    install_valid(&env.teff_home());
    let script = ScriptedProvider::new(vec![]);
    let (mut front, handle) = open(&env, &script).await;
    let said = findings(&command(&mut front, "docker-compose", "   ").await);
    assert_eq!(said, ["skill docker-compose is loaded with your next prompt"]);
    command(&mut front, "skills", "disable terraform-plan").await;
    assert!(errors(&command(&mut front, "new", "").await).is_empty());
    let after = errors(&command(&mut front, "terraform-plan", "now").await);
    assert!(after[0].contains("unknown skill `terraform-plan`"), "{after:?}");
    assert!(script.requests().is_empty(), "no turn ran");
    finish(front, handle).await;
}

#[tokio::test]
async fn a_new_session_reloads_the_skills_a_toggle_changed() {
    let env = Env::new();
    install_valid(&env.teff_home());
    env.library().touch(&env.project()).unwrap();
    env.library().set_setting(&env.project().id, "skills.disabled", "[\"terraform-plan\"]").unwrap();
    let script = ScriptedProvider::new(vec![text_reply("ok"), text_reply("ok")]);
    let (mut front, handle) = open(&env, &script).await;
    assert!(!errors(&command(&mut front, "terraform-plan", "").await).is_empty(), "disabled at the start: no command");
    command(&mut front, "skills", "disable docker-compose").await;
    command(&mut front, "skills", "enable terraform-plan").await;
    prompt(&mut front, "hello").await;
    let events = command(&mut front, "new", "").await;
    assert!(errors(&events).is_empty(), "{events:?}");
    prompt(&mut front, "hello again").await;
    let said = findings(&command(&mut front, "terraform-plan", "").await);
    assert_eq!(said, ["skill terraform-plan is loaded with your next prompt"], "enabled: its command works");
    let refused = errors(&command(&mut front, "docker-compose", "").await);
    assert!(refused[0].contains("unknown skill `docker-compose`"), "{refused:?}");
    finish(front, handle).await;

    let requests = script.requests();
    let (before, after) = (system(&requests[0]), system(&requests[1]));
    assert!(before.contains("docker-compose: ") && !before.contains("terraform-plan: "), "{before}");
    assert!(!after.contains("docker-compose: ") && after.contains("terraform-plan: "), "{after}");
    assert!(requests[1].tools.iter().any(|t| t.name == "skill"));
}

#[tokio::test]
async fn a_turn_that_fails_settles_its_skill_invocation_as_error() {
    let env = Env::new();
    install_valid(&env.teff_home());
    // The script ends after the skill call: the next model request fails the turn.
    let script = ScriptedProvider::new(vec![tool_reply("", &[("c1", "skill", json!({"name": "docker-compose"}))])]);
    let (mut front, handle) = open(&env, &script).await;
    front.ops.send(Op::UserPrompt { text: PROMPT.into(), images: vec![] }).await.unwrap();
    let events = until(&mut front, |e| matches!(e, Event::TurnEnded { .. })).await;
    assert!(!errors(&events).is_empty(), "the turn failed: {events:?}");
    finish(front, handle).await;
    assert_eq!(rows(&env, "SELECT outcome, how FROM skill_invocations"), [("error".to_string(), "model".to_string())]);
}
