//! Role definitions (proposal 11.1, plan 7): the prompt a subagent starts from and the skills
//! preloaded into it. Built-in defaults for all five roles; files override them.

use std::path::{Path, PathBuf};
use teff_store::TeffHome;

use super::{SkillSet, Skills, frontmatter};
use crate::protocol::Role;
use crate::subagents::RolePrompts;

const ROLES: [Role; 5] = [Role::Orchestrator, Role::Implementor, Role::Worker, Role::Reviewer, Role::Utility];

const BUILT_IN: [&str; 5] = [
    include_str!("roles/orchestrator.md"),
    include_str!("roles/implementor.md"),
    include_str!("roles/worker.md"),
    include_str!("roles/reviewer.md"),
    include_str!("roles/utility.md"),
];

fn slot(role: Role) -> usize {
    ROLES.iter().position(|r| *r == role).unwrap_or(0)
}

/// The file stem and `role` value of a role.
pub fn role_name(role: Role) -> &'static str {
    match role {
        Role::Orchestrator => "orchestrator",
        Role::Implementor => "implementor",
        Role::Worker => "worker",
        Role::Reviewer => "reviewer",
        Role::Utility => "utility",
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleDef {
    pub role: Role,
    pub description: String,
    pub prompt: String,
    /// Skill names whose bodies go into the subagent's project block.
    pub preload: Vec<String>,
    /// The file, or `built-in`.
    pub source: PathBuf,
}

pub struct RoleDefs {
    defs: Vec<RoleDef>,
    skills: Option<SkillSet>,
}

impl RoleDefs {
    /// The built-ins, then `~/.teff/agents/<role>.md`, then `<root>/.teff/agents/<role>.md`;
    /// a malformed file is skipped with a warning and the layer below stays.
    pub fn load(home: &TeffHome, root: &Path) -> (Self, Vec<String>) {
        let mut warnings = Vec::new();
        let mut defs = Vec::new();
        for (role, text) in ROLES.into_iter().zip(BUILT_IN) {
            let mut def = parse(role, text, None, Path::new("built-in"), &mut warnings).unwrap_or_else(|_| RoleDef {
                role,
                description: role_name(role).into(),
                prompt: String::new(),
                preload: Vec::new(),
                source: PathBuf::from("built-in"),
            });
            for folder in [home.agents(), root.join(".teff").join("agents")] {
                let file = folder.join(format!("{}.md", role_name(role)));
                if !file.is_file() {
                    continue;
                }
                let read = std::fs::read_to_string(&file).map_err(|e| e.to_string());
                match read.and_then(|text| parse(role, &text, Some(&def), &file, &mut warnings)) {
                    Ok(over) => def = over,
                    Err(why) => warnings.push(format!("role {}: {why}; skipped", file.display())),
                }
            }
            defs.push(def);
        }
        (RoleDefs { defs, skills: None }, warnings)
    }

    /// The skills `RolePrompts::preload` reads bodies from.
    pub fn with_skills(mut self, skills: impl Into<SkillSet>) -> Self {
        self.skills = Some(skills.into());
        self
    }

    /// The description and preload names of a role's built-in file, before any user file.
    pub fn builtin_role(role: Role) -> (String, Vec<String>) {
        let mut ignored = Vec::new();
        match parse(role, BUILT_IN[slot(role)], None, Path::new("built-in"), &mut ignored) {
            Ok(def) => (def.description, def.preload),
            Err(_) => (role_name(role).into(), Vec::new()),
        }
    }

    /// The prompt a `prompt` path or an `agents/<name>.md` file holds, without frontmatter; empty is an error.
    pub fn read_prompt(path: &Path) -> Result<String, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let text = text.replace("\r\n", "\n");
        let body = match text.strip_prefix("---\n").and_then(|rest| rest.split_once("\n---")) {
            Some((_, after)) => after.trim_start_matches(['\n', '-']).trim().to_string(),
            None => text.trim().to_string(),
        };
        if body.is_empty() { Err(format!("{} has no prompt text", path.display())) } else { Ok(body) }
    }

    pub fn get(&self, role: Role) -> &RoleDef {
        &self.defs[slot(role)]
    }

    /// `(name, body)` of each preloaded skill that exists and is enabled.
    pub fn preload_bodies(&self, role: Role, skills: &Skills) -> Vec<(String, String)> {
        self.get(role)
            .preload
            .iter()
            .filter_map(|name| skills.get(name).map(|s| (name.clone(), s.body.clone())))
            .collect()
    }
}

impl RolePrompts for RoleDefs {
    fn prompt(&self, role: Role) -> Option<String> {
        Some(self.get(role).prompt.clone())
    }

    fn skill_bodies(&self, names: &[String]) -> Vec<(String, String)> {
        let Some(set) = &self.skills else { return Vec::new() };
        let skills = set.get();
        names.iter().filter_map(|name| skills.get(name).map(|s| (name.clone(), s.body.clone()))).collect()
    }

    fn preload(&self, role: Role) -> Vec<(String, String)> {
        self.skills.as_ref().map(|s| self.preload_bodies(role, &s.get())).unwrap_or_default()
    }
}

/// One role file. `base` supplies the description a file leaves out.
fn parse(role: Role, text: &str, base: Option<&RoleDef>, source: &Path, warnings: &mut Vec<String>) -> Result<RoleDef, String> {
    let (front, body) = frontmatter::split(text, &["role", "description", "preload", "model"])?;
    let name = role_name(role);
    if let Some(said) = front.get("role").and_then(|v| v.text())
        && said.trim() != name
    {
        return Err(format!("`role` says `{}`, the file is for `{name}`", said.trim()));
    }
    if front.contains_key("model") {
        warnings.push(format!("role {}: `model` is ignored; the model comes from workflow.json", source.display()));
    }
    let description = front
        .get("description")
        .and_then(|v| v.text())
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .or_else(|| base.map(|b| b.description.clone()))
        .ok_or("`description` is required")?;
    let preload = front.get("preload").map_or_else(Vec::new, |v| match (v.items(), v.text()) {
        (Some(items), _) => items.to_vec(),
        (None, Some(t)) => t.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        (None, None) => Vec::new(),
    });
    if body.is_empty() {
        return Err("the prompt (the text after the frontmatter) is empty".into());
    }
    Ok(RoleDef { role, description, prompt: body, preload, source: source.to_path_buf() })
}
