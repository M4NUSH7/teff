//! `/skills` and one `/<skill-name>` command per skill that wants one (plan 12).

use std::collections::BTreeSet;
use std::sync::Arc;

use futures_util::future::BoxFuture;
use teff_store::Db;

use super::log::usage;
use super::matcher::Armed;
use super::{SkillSet, Skills, disabled_names, store_disabled};
use crate::commands::{Command, CommandSpec, Registry, close_menu, complain, menu_key, menu_row, open_menu, say, say_lines};
use crate::engine::CommandCx;
use crate::protocol::{Event, Menu, MenuAct, MenuEmpty};

pub const SKILLS_COMMAND: &str = "skills";
pub const SKILLS_MENU: &str = "skills";

const USAGE: &str = "/skills [browse | list | hide NAME | show NAME | enable NAME | disable NAME | invoke NAME [ARGS]]";
const EMPTY_STATUS: &str = "No skills yet.";
const EMPTY_CLI: &str = "put a SKILL.md folder in ~/.teff/skills or <project>/.teff/skills";
/// Characters of a skill hook in a command summary.
const SUMMARY_CHARS: usize = 60;
/// What the ENABLED cell and the list column say for a project skill that is not pinned.
const AWAITING: &str = "awaiting trust";
/// Row id prefix of those skills, so a name shared with a loaded skill never collides.
const AWAITING_ID: &str = "awaiting:";

/// Registers `/skills` and the command of each enabled skill that has one and whose name is
/// free. Load warnings are shown by `/skills list`.
pub fn register(registry: &Registry, skills: &SkillSet, armed: &Arc<Armed>, warnings: Vec<String>) {
    registry.register(Arc::new(SkillsCommand::new(skills.clone(), armed.clone(), warnings)));
    sync(registry, skills, armed);
}

/// Registers the command of each enabled skill that has one and whose name is free; the
/// engine runs `/<skill> args` as a prompt before the command is reached.
pub fn sync(registry: &Registry, skills: &SkillSet, armed: &Arc<Armed>) {
    for skill in skills.get().enabled().filter(|s| s.command) {
        if registry.find(&skill.name).is_none() {
            registry.register(Arc::new(SkillCommand::new(skills.clone(), armed.clone(), &skill.name, &skill.hook)));
            skills.note_command(&skill.name);
        }
    }
}

/// Arms the skill for the user's next prompt, whose skill section carries the body and the
/// arguments, logged there as `user`.
fn invoke(cx: &CommandCx<'_>, skills: &Skills, armed: &Armed, name: &str, args: &str) {
    if skills.get(name).is_none() {
        if skills.awaiting().any(|s| s.name == name) {
            return complain(cx, &format!("skill `{name}` {AWAITING}: run `teff skills trust {name}`"));
        }
        let names: Vec<&str> = skills.enabled().map(|s| s.name.as_str()).collect();
        return complain(cx, &format!("unknown skill `{name}`; enabled skills: {}", names.join(", ")));
    }
    armed.arm(cx.session(), name, args);
    say(cx, &format!("skill {name} is loaded with your next prompt"));
}

/// The sentence after a hide or show; the text lives here because the confirmation builders of
/// `commands::confirm` have no skill form.
fn toggled_sentence(name: &str, enable: bool, changed: bool) -> String {
    match (enable, changed) {
        (true, true) => format!("Showed skill {name} (takes effect in the next session)"),
        (false, true) => format!("Hid skill {name} (takes effect in the next session)"),
        (true, false) => format!("Skill {name} is already shown"),
        (false, false) => format!("Skill {name} is already hidden"),
    }
}

pub struct SkillCommand {
    spec: CommandSpec,
    name: String,
    skills: SkillSet,
    armed: Arc<Armed>,
}

impl SkillCommand {
    pub fn new(skills: SkillSet, armed: Arc<Armed>, name: &str, hook: &str) -> Self {
        let summary: String = if hook.is_empty() { name } else { hook }.chars().take(SUMMARY_CHARS).collect();
        SkillCommand {
            spec: CommandSpec::new(name, &summary, &format!("/{name} [args]")).skill(),
            name: name.to_string(),
            skills,
            armed,
        }
    }
}

impl Command for SkillCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move { invoke(cx, &self.skills.get(), &self.armed, &self.name, args) })
    }
}

/// One line of the menu and of `/skills list`.
struct Row {
    id: String,
    name: String,
    awaiting: bool,
    scope: &'static str,
    invocation: &'static str,
    enabled: bool,
    uses: i64,
    last: String,
}

/// The ENABLED cell of a row.
fn enabled_cell(r: &Row) -> &'static str {
    match (r.awaiting, r.enabled) {
        (true, _) => AWAITING,
        (false, true) => "yes",
        (false, false) => "no",
    }
}

pub struct SkillsCommand {
    spec: CommandSpec,
    skills: SkillSet,
    armed: Arc<Armed>,
    warnings: Vec<String>,
}

impl SkillsCommand {
    pub fn new(skills: SkillSet, armed: Arc<Armed>, warnings: Vec<String>) -> Self {
        SkillsCommand {
            spec: CommandSpec::new(SKILLS_COMMAND, "List, enable, disable and invoke skills", USAGE)
                .with_args(&["browse", "list", "hide", "show", "enable", "disable", "invoke"]),
            skills,
            armed,
            warnings,
        }
    }

    /// The names switched off in the project's stored setting.
    fn stored_off(cx: &CommandCx<'_>) -> BTreeSet<String> {
        disabled_names(cx.library(), &cx.project().id).into_iter().collect()
    }

    async fn rows(&self, db: Arc<Db>, off: BTreeSet<String>) -> Vec<Row> {
        let used = tokio::task::spawn_blocking(move || usage(&db)).await.ok().and_then(Result::ok).unwrap_or_default();
        let skills = self.skills.get();
        let loaded = skills.all().map(|s| (s, false));
        let waiting = skills.awaiting().map(|s| (s, true));
        loaded
            .chain(waiting)
            .map(|(s, awaiting)| {
                let u = used.get(&s.name).cloned().unwrap_or_default();
                Row {
                    id: if awaiting { format!("{AWAITING_ID}{}", s.name) } else { s.name.clone() },
                    name: s.name.clone(),
                    awaiting,
                    scope: s.scope.as_str(),
                    invocation: s.invocation.as_str(),
                    enabled: !awaiting && !off.contains(&s.name),
                    uses: if awaiting { 0 } else { u.count },
                    last: if awaiting { "-".into() } else { u.last.unwrap_or_else(|| "-".into()) },
                }
            })
            .collect()
    }

    /// What `rows` needs from the context, taken before waiting so no borrow of it is held.
    fn snapshot(cx: &CommandCx<'_>) -> (Arc<Db>, BTreeSet<String>) {
        (cx.db().clone(), Self::stored_off(cx))
    }

    fn open(&self, cx: &CommandCx<'_>, rows: &[Row], selected: Option<String>, note: Option<String>) {
        let selected = selected.filter(|s| rows.iter().any(|r| &r.id == s)).or_else(|| rows.first().map(|r| r.id.clone()));
        let x_hint = match selected.as_ref().and_then(|id| rows.iter().find(|r| &r.id == id)) {
            Some(r) if !r.enabled && !r.awaiting => "show",
            _ => "hide",
        };
        let footer = note.or_else(|| {
            (!rows.is_empty()).then(|| format!("{} skills; a toggle applies at the next session", rows.len()))
        });
        // [SOT:menu:empty] no skills: the status and the CLI line, with no action key.
        let empty = rows.is_empty().then(|| MenuEmpty {
            status: EMPTY_STATUS.into(),
            key: None,
            action: None,
            cli: Some(EMPTY_CLI.into()),
        });
        let table = rows
            .iter()
            .map(|r| {
                let cells = vec![
                    r.name.clone(),
                    r.scope.into(),
                    r.invocation.into(),
                    enabled_cell(r).into(),
                    r.uses.to_string(),
                    r.last.clone(),
                ];
                let mut row = menu_row(&r.id, cells);
                row.dim = !r.enabled;
                row
            })
            .collect();
        open_menu(
            cx,
            SKILLS_COMMAND,
            Menu {
                menu: SKILLS_MENU.into(),
                title: "Skills".into(),
                columns: ["skill", "where", "how it runs", "on", "uses", "last used"].map(String::from).to_vec(),
                rows: table,
                keys: vec![menu_key("enter", "use"), menu_key("x", x_hint), menu_key("esc", "close")],
                footer,
                selected,
                empty,
                ..Menu::default()
            },
        );
    }

    /// Stores the new enabled state of `name`; the line to show.
    fn set(cx: &CommandCx<'_>, skills: &Skills, name: &str, enable: bool) -> Result<String, String> {
        if skills.all().all(|s| s.name != name) {
            return Err(format!("No skill named {name}"));
        }
        let mut off = Self::stored_off(cx);
        let changed = if enable { off.remove(name) } else { off.insert(name.to_string()) };
        store_disabled(cx.library(), &cx.project().id, &off)?;
        Ok(toggled_sentence(name, enable, changed))
    }

    async fn list(&self, cx: &mut CommandCx<'_>) {
        let (db, off) = Self::snapshot(cx);
        let rows = self.rows(db, off).await;
        let mut lines = vec![format!("{:<28} {:<8} {:<6} {:<14} {:>4}  {}", "name", "scope", "invoke", "enabled", "uses", "last")];
        for r in &rows {
            lines.push(format!("{:<28} {:<8} {:<6} {:<14} {:>4}  {}", r.name, r.scope, r.invocation, enabled_cell(r), r.uses, r.last));
        }
        if rows.is_empty() {
            lines.push("no skills found".into());
        }
        say_lines(cx, &lines).await;
        for w in &self.warnings {
            complain(cx, w);
        }
    }

    async fn on_menu(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(name) = act.row.clone() else { return };
        if let Some(waiting) = name.strip_prefix(AWAITING_ID) {
            return say(cx, &format!("skill {waiting} {AWAITING}: run `teff skills trust {waiting}`"));
        }
        match act.key.as_str() {
            "x" => {
                let enable = Self::stored_off(cx).contains(&name);
                match Self::set(cx, &self.skills.get(), &name, enable) {
                    Ok(line) => say(cx, &line),
                    Err(e) => complain(cx, &e),
                }
            }
            "enter" => {
                let _ = cx.events().try_send(Event::PromptDraft { text: format!("/{name} ") });
                close_menu(cx, SKILLS_MENU);
                return;
            }
            _ => return,
        }
        let (db, off) = Self::snapshot(cx);
        let rows = self.rows(db, off).await;
        self.open(cx, &rows, Some(name), None);
    }
}

impl Command for SkillsCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let args = args.trim();
            let (sub, rest) = args.split_once(char::is_whitespace).map_or((args, ""), |(a, b)| (a, b.trim()));
            match sub {
                "" | "browse" => {
                    let (db, off) = Self::snapshot(cx);
                    let rows = self.rows(db, off).await;
                    self.open(cx, &rows, None, None);
                }
                "list" => self.list(cx).await,
                "enable" | "disable" | "show" | "hide" if !rest.is_empty() => match Self::set(cx, &self.skills.get(), rest, matches!(sub, "enable" | "show")) {
                    Ok(line) => say(cx, &line),
                    Err(e) => complain(cx, &e),
                },
                "invoke" if !rest.is_empty() => {
                    let (name, extra) = rest.split_once(char::is_whitespace).map_or((rest, ""), |(a, b)| (a, b.trim()));
                    invoke(cx, &self.skills.get(), &self.armed, name, extra);
                }
                _ => complain(cx, &format!("usage: {USAGE}")),
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if act.menu == SKILLS_MENU {
                self.on_menu(act, cx).await;
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_empty_state_names_only_teff_folders_and_has_no_action() {
        for folder in ["~/.teff/skills", "<project>/.teff/skills"] {
            assert!(EMPTY_CLI.contains(folder), "{folder}: {EMPTY_CLI}");
        }
        for other in [".agents", ".agents-extra"] {
            assert!(!EMPTY_CLI.contains(other), "{other}: {EMPTY_CLI}");
        }
        assert_eq!(EMPTY_STATUS, "No skills yet.");
    }

    #[test]
    fn the_toggle_sentences_name_the_skill_and_the_next_session() {
        assert_eq!(toggled_sentence("git-rebase", false, true), "Hid skill git-rebase (takes effect in the next session)");
        assert_eq!(toggled_sentence("git-rebase", true, true), "Showed skill git-rebase (takes effect in the next session)");
        assert_eq!(toggled_sentence("git-rebase", false, false), "Skill git-rebase is already hidden");
        assert_eq!(toggled_sentence("git-rebase", true, false), "Skill git-rebase is already shown");
    }
}
