//! The `skill` tool: the body with its directory on the first line, references by path, the
//! failure for an unknown or disabled name, and the `model` invocation row.

use crate::tools_common;
use crate::skills_support as support;

use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use support::*;
use teff_core::protocol::{Role, ToolStatus};
use teff_core::skills::{InvocationLog, SKILL_TOOL, SkillTools, Skills};
use teff_core::tool::{ActionKind, Tool, ToolProvider};
use teff_store::TeffHome;
use tools_common::{Env, run, session_agent, subagent};

fn rig(env: &Env, disabled: &[String]) -> (SkillTools, Arc<Skills>) {
    let home = TeffHome::at(env.home.clone());
    install_valid(&home);
    let (skills, _) = Skills::load(&home, &env.root, disabled);
    let skills = Arc::new(skills);
    let log = Arc::new(InvocationLog::new(Some(env.db.clone())));
    (SkillTools::new(skills.clone(), log), skills)
}

fn tool(provider: &SkillTools) -> Arc<dyn Tool> {
    provider.tools(&session_agent()).remove(0)
}

#[test]
fn every_agent_has_the_tool_when_a_skill_is_enabled_and_none_otherwise() {
    let env = Env::new();
    let (provider, _) = rig(&env, &[]);
    for agent in [session_agent(), subagent(Role::Worker, false), subagent(Role::Reviewer, false)] {
        let tools = provider.tools(&agent);
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].def().name, SKILL_TOOL);
        assert!(tools[0].def().read_only);
    }
    let empty = Env::new();
    let (none, _) = Skills::load(&TeffHome::at(empty.home.clone()), &empty.root, &["workflow-reference".to_string()]);
    let provider = SkillTools::new(Arc::new(none), Arc::new(InvocationLog::new(None)));
    assert!(provider.tools(&session_agent()).is_empty());
}

#[tokio::test]
async fn a_call_returns_the_body_with_its_directory_first_and_logs_model() {
    let env = Env::new();
    let (provider, skills) = rig(&env, &[]);
    let docker = skills.get("docker-compose").unwrap();
    let out = run(&tool(&provider), json!({"name": "docker-compose"}), &env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Ok);
    assert_eq!(out.content.lines().next(), Some(format!("directory: {}", docker.dir.display()).as_str()));
    assert!(out.content.contains("# Docker Compose"), "{}", out.content);
    assert!(Path::new(&docker.dir).join("reference.md").is_file(), "references sit beside the body");
    env.db.flush().unwrap();
    let rows: Vec<(String, String, String, u32)> = env
        .db
        .read(|c| {
            let mut stmt = c.prepare("SELECT how, skill, hash, turn FROM skill_invocations")?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .unwrap();
    assert_eq!(rows, [("model".to_string(), "docker-compose".to_string(), docker.hash.clone(), 1)]);
}

#[tokio::test]
async fn an_unknown_or_disabled_name_fails_with_the_enabled_names() {
    let env = Env::new();
    let (provider, _) = rig(&env, &["git-rebase".to_string()]);
    for name in ["nope", "git-rebase"] {
        let out = run(&tool(&provider), json!({"name": name}), &env.cx("c1")).await;
        assert_eq!(out.status, ToolStatus::Failed, "{name}");
        assert!(out.content.starts_with(&format!("unknown skill `{name}`; enabled skills: ")), "{}", out.content);
        assert!(out.content.contains("docker-compose") && !out.content.contains("git-rebase,"), "{}", out.content);
    }
    let out = run(&tool(&provider), json!({}), &env.cx("c1")).await;
    assert_eq!(out.status, ToolStatus::Failed);
    env.db.flush().unwrap();
    let n: i64 = env.db.read(|c| Ok(c.query_row("SELECT COUNT(*) FROM skill_invocations", [], |r| r.get(0))?)).unwrap();
    assert_eq!(n, 0, "a failed call is not an invocation");
}

#[test]
fn the_call_is_described_as_a_read_with_no_path() {
    let env = Env::new();
    let (provider, _) = rig(&env, &[]);
    let actions = tool(&provider).actions(&json!({"name": "docker-compose"}), &env.cx("c1")).unwrap();
    assert_eq!(actions.len(), 1);
    assert_eq!(actions[0].kind, ActionKind::Read);
    assert!(actions[0].paths.is_empty());
}
