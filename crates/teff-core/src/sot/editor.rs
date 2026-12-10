//! `/sot` (plan 26.2): the keyword table with its keys, the rename and delete confirmations,
//! `/sot init`'s proposal, and the text forms `list`, `add`, `on`, `off`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use serde::Deserialize;

use super::check::{check_write, deny_reason};
use super::counts::{self, Usage, tagged_files, untagged, untagged_counts, usage};
use super::vocab::{Keyword, Vocabulary, check_description, check_name, compile};
use super::{SotError, SotState};
use crate::commands::{
    Command, CommandSpec, close_menu, complain, menu_key, menu_key_prompt, menu_row, open_menu, say,
    say_lines,
};
use crate::engine::CommandCx;
use crate::protocol::{Menu, MenuAct, MenuPrompt, Role};
use crate::utility::{self, Recorder};

pub const SOT_MENU: &str = "sot";
/// `rename OLD to NEW in {n} files?`
pub const RENAME_MENU: &str = "sot.rename";
/// `NAME is in use; make it inactive?`
pub const DELETE_MENU: &str = "sot.delete";
/// `/sot init`'s proposal.
pub const INIT_MENU: &str = "sot.init";
/// The row of untagged items below the keywords.
const UNTAGGED_ROW: &str = "untagged";
/// Most keywords `/sot init` may propose.
const MAX_PROPOSED: usize = 15;
const INIT_MAX_OUTPUT: u32 = 4096;
const SAVED: &str = "Saved the keyword vocabulary (takes effect in the next session)";

#[derive(Default)]
struct Pending {
    /// Old name, new name, the files carrying the old tag.
    rename: Option<(String, String, Vec<String>)>,
    delete: Option<String>,
    proposal: Option<Vec<Keyword>>,
}

pub struct SotCommand {
    spec: CommandSpec,
    state: Arc<SotState>,
    pending: Mutex<Pending>,
}

/// One proposed keyword as `/sot init` asks for it.
#[derive(Debug, Deserialize)]
struct Proposed {
    name: String,
    description: String,
    #[serde(default)]
    paths: Vec<String>,
}

impl SotCommand {
    pub fn new(state: Arc<SotState>) -> Self {
        SotCommand {
            spec: CommandSpec::new(
                "sot",
                "Edit the project's source-of-truth keywords",
                "/sot [init | list | add NAME description | on NAME | off NAME]",
            )
            .with_args(&["init", "list", "add", "on", "off"]),
            state,
            pending: Mutex::new(Pending::default()),
        }
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(|p| p.into_inner())
    }

    // -----------------------------------------------------------------------------------
    // The table

    fn open(&self, cx: &CommandCx<'_>, selected: Option<String>, note: Option<String>) {
        if let Some(w) = self.state.warning() {
            complain(cx, w);
        }
        let v = self.state.snapshot();
        let files = tagged_files(self.state.root());
        let mut rows: Vec<_> = v
            .all()
            .iter()
            .map(|k| {
                let mut row = menu_row(
                    &k.name,
                    vec![k.name.clone(), k.description.clone(), state_word(k.active).into()],
                );
                row.dim = !k.active;
                row
            })
            .collect();
        let un = untagged_counts(self.state.db().map(|d| d.as_ref()));
        if !un.is_zero() {
            let mut row = menu_row(
                UNTAGGED_ROW,
                vec![
                    "untagged:".into(),
                    format!("{} files, {} decisions, {} memories", un.files, un.decisions, un.memories),
                    String::new(),
                ],
            );
            row.dim = true;
            rows.push(row);
        }
        let selected = selected
            .filter(|s| v.get(s).is_some() || s == UNTAGGED_ROW)
            .or_else(|| v.all().first().map(|k| k.name.clone()));
        let footer = note.or_else(|| match selected.as_deref() {
            Some(name) if name != UNTAGGED_ROW => Some(self.footer(&v, &files, name)),
            Some(_) => Some("u lists the untagged items".into()),
            None => Some("no keywords yet: n adds one, /sot init proposes a set".into()),
        });
        let prompt = |label: &str, initial: &str| MenuPrompt {
            label: label.into(),
            initial: initial.into(),
            secret: false,
            ..MenuPrompt::default()
        };
        open_menu(
            cx,
            "sot",
            Menu {
                menu: SOT_MENU.into(),
                title: "Source-of-truth keywords".into(),
                columns: vec!["KEYWORD".into(), "DESCRIPTION".into(), "STATE".into()],
                rows,
                keys: vec![
                    menu_key_prompt("n", "new", prompt("NAME: description", "")),
                    menu_key_prompt("e", "edit", prompt("{cell:0} description", "{cell:1}")),
                    menu_key("space", "on/off"),
                    menu_key_prompt("r", "rename", prompt("rename {cell:0} to", "{cell:0}")),
                    menu_key("d", "delete"),
                    menu_key_prompt("p", "paths", prompt("{cell:0} globs, comma-separated", "")),
                    menu_key("u", "untagged"),
                    menu_key("enter", "counts"),
                    menu_key("esc", "close"),
                ],
                footer,
                selected,
                ..Menu::default()
            },
        );
    }

    /// `{f} files, {d} decisions, {m} memories use {NAME}`, then the keyword's globs.
    fn footer(&self, v: &Vocabulary, files: &BTreeMap<String, Vec<String>>, name: &str) -> String {
        let u = usage(files, self.state.db().map(|d| d.as_ref()), name);
        let mut line = format!(
            "{} files, {} decisions, {} memories use {name}",
            u.files, u.decisions, u.memories
        );
        if let Some(k) = v.get(name).filter(|k| !k.paths.is_empty()) {
            line.push_str(&format!("; paths: {}", k.paths.join(", ")));
        }
        line
    }

    /// Applies an edit, saves, and reopens the table on `selected`.
    fn edit(
        &self,
        cx: &CommandCx<'_>,
        selected: Option<String>,
        f: impl FnOnce(&mut Vocabulary) -> Result<(), SotError>,
    ) {
        match self.state.update(f) {
            Ok(()) => {
                say(cx, SAVED);
                self.open(cx, selected, None);
            }
            Err(e) => {
                complain(cx, &e.to_string());
                self.open(cx, selected, None);
            }
        }
    }

    async fn on_table(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let row = act.row.clone();
        let name = row.clone().filter(|r| r != UNTAGGED_ROW);
        let input = act.input.as_deref().map(str::trim);
        match act.key.as_str() {
            "n" => {
                let Some(text) = input else { return };
                match parse_new(text) {
                    Ok(k) => {
                        let at = Some(k.name.clone());
                        self.edit(cx, at, |v| v.add(k));
                    }
                    Err(e) => {
                        complain(cx, &e);
                        self.open(cx, row, None);
                    }
                }
            }
            "e" => {
                let (Some(name), Some(text)) = (name, input) else { return };
                let at = Some(name.clone());
                self.edit(cx, at, |v| v.set_description(&name, text));
            }
            "space" => {
                let Some(name) = name else { return };
                let active = self.state.is_active(&name);
                let at = Some(name.clone());
                self.edit(cx, at, |v| v.set_state(&name, !active));
            }
            "p" => {
                let (Some(name), Some(text)) = (name, input) else { return };
                let globs: Vec<String> = text.split(',').map(|g| g.trim().to_string()).collect();
                let at = Some(name.clone());
                self.edit(cx, at, |v| v.set_paths(&name, globs));
            }
            "r" => {
                let (Some(name), Some(to)) = (name, input) else { return };
                self.ask_rename(cx, &name, to);
            }
            "d" => {
                let Some(name) = name else { return };
                self.delete(cx, &name);
            }
            "u" => self.list_untagged(cx).await,
            "enter" => self.open(cx, row, None),
            _ => {}
        }
    }

    async fn list_untagged(&self, cx: &mut CommandCx<'_>) {
        let items = untagged(self.state.db().map(|d| d.as_ref()));
        if items.is_empty() {
            say(cx, "no untagged items");
            return;
        }
        let lines: Vec<String> = items.iter().map(|(kind, r)| format!("untagged {kind}: {r}")).collect();
        say_lines(cx, &lines).await;
    }

    // -----------------------------------------------------------------------------------
    // Rename

    /// The renamed vocabulary and the rewritten files, checked with `check_write`.
    fn plan_rename(&self, from: &str, to: &str) -> Result<(Vocabulary, Vec<(String, String)>), String> {
        let mut renamed = self.state.snapshot();
        renamed.rename(from, to).map_err(|e| e.to_string())?;
        let files = tagged_files(self.state.root()).remove(from).unwrap_or_default();
        let (old_tag, new_tag) = (format!("[SOT:{from}]"), format!("[SOT:{to}]"));
        let mut rewritten = Vec::new();
        let mut violations = Vec::new();
        for rel in files {
            let abs = self.state.root().join(&rel);
            let text = std::fs::read_to_string(&abs).map_err(|e| format!("cannot read {rel}: {e}"))?;
            let next = text.replace(&old_tag, &new_tag);
            violations.extend(check_write(&renamed, &rel, Some(&text), &next));
            rewritten.push((rel, next));
        }
        if !violations.is_empty() {
            return Err(format!("rename refused: {}", deny_reason(&violations)));
        }
        Ok((renamed, rewritten))
    }

    fn ask_rename(&self, cx: &CommandCx<'_>, from: &str, to: &str) {
        if to == from {
            return self.open(cx, Some(from.into()), None);
        }
        let files = match self.plan_rename(from, to) {
            Ok((_, files)) => files.into_iter().map(|(rel, _)| rel).collect::<Vec<_>>(),
            Err(e) => {
                complain(cx, &e);
                return self.open(cx, Some(from.into()), None);
            }
        };
        let rows = files.iter().map(|f| menu_row(f, vec![f.clone()])).collect();
        let title = format!("rename {from} to {to} in {} files?", files.len());
        self.pending().rename = Some((from.into(), to.into(), files));
        open_menu(
            cx,
            "sot",
            Menu {
                menu: RENAME_MENU.into(),
                title,
                columns: vec!["FILE".into()],
                rows,
                keys: vec![menu_key("y", "yes"), menu_key("n", "no")],
                footer: Some("the tags, sot.toml and the stored tags change together".into()),
                selected: None,
                ..Menu::default()
            },
        );
    }

    fn on_rename(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some((from, to, _)) = self.pending().rename.take() else { return };
        close_menu(cx, RENAME_MENU);
        if act.key != "y" {
            return self.open(cx, Some(from), None);
        }
        match self.rename(&from, &to) {
            Ok(n) => {
                say(cx, &format!("renamed {from} to {to} in {n} files"));
                say(cx, SAVED);
                self.open(cx, Some(to), None);
            }
            Err(e) => {
                complain(cx, &e);
                self.open(cx, Some(from), None);
            }
        }
    }

    /// Rewrites the tags (atomic per file), then `sot.toml`, then the stored tags in one
    /// transaction. Everything is planned and checked again first.
    fn rename(&self, from: &str, to: &str) -> Result<usize, String> {
        let (renamed, files) = self.plan_rename(from, to)?;
        for (rel, text) in &files {
            crate::tools::write_atomically(&self.state.root().join(rel), text.as_bytes())
                .map_err(|e| format!("cannot write {rel}: {e}"))?;
        }
        renamed.save(self.state.root()).map_err(|e| e.to_string())?;
        self.state.replace(renamed);
        if let Some(db) = self.state.db() {
            let (f, t) = (from.to_string(), to.to_string());
            db.write(move |tx| Ok(counts::rename_rows(tx, &f, &t)?))
                .map_err(|e| format!("the files and sot.toml are renamed, the stored tags are not: {e}"))?;
        }
        Ok(files.len())
    }

    // -----------------------------------------------------------------------------------
    // Delete

    fn delete(&self, cx: &CommandCx<'_>, name: &str) {
        let files = tagged_files(self.state.root());
        let u: Usage = usage(&files, self.state.db().map(|d| d.as_ref()), name);
        if u.is_zero() {
            let n = name.to_string();
            match self.state.update(|v| v.remove(&n)) {
                Ok(()) => say(cx, &format!("deleted {name}")),
                Err(e) => complain(cx, &e.to_string()),
            }
            return self.open(cx, None, None);
        }
        let title = format!(
            "{name} is used by {} files, {} decisions, {} memories; make it inactive instead?",
            u.files, u.decisions, u.memories
        );
        self.pending().delete = Some(name.into());
        open_menu(
            cx,
            "sot",
            Menu {
                menu: DELETE_MENU.into(),
                title,
                columns: vec!["KEYWORD".into()],
                rows: vec![menu_row(name, vec![name.into()])],
                keys: vec![menu_key("y", "make inactive"), menu_key("n", "keep")],
                footer: Some("a keyword in use is not deleted".into()),
                selected: Some(name.into()),
                ..Menu::default()
            },
        );
    }

    fn on_delete(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some(name) = self.pending().delete.take() else { return };
        close_menu(cx, DELETE_MENU);
        if act.key == "y" {
            let n = name.clone();
            self.edit(cx, Some(name), |v| v.set_state(&n, false));
        } else {
            self.open(cx, Some(name), None);
        }
    }

    // -----------------------------------------------------------------------------------
    // /sot init

    async fn init(&self, cx: &mut CommandCx<'_>) {
        if self.state.snapshot().is_broken() {
            return complain(cx, &SotError::Broken.to_string());
        }
        say(cx, "asking the orchestrator model for a vocabulary…");
        let prompt = init_prompt(self.state.root());
        let models = cx.models().clone();
        let (db, session) = (cx.db().clone(), cx.session().clone());
        let rec = Recorder {
            db: &db,
            session: &session,
            turn: 0,
        };
        let found = utility::complete_json::<Vec<Proposed>>(
            models.as_ref(),
            Role::Orchestrator,
            INIT_SYSTEM,
            &prompt,
            INIT_MAX_OUTPUT,
            |list: &Vec<Proposed>| validate_proposal(list),
            Some(rec),
        )
        .await;
        let proposal = match found {
            Ok(list) => list,
            Err(e) => return complain(cx, &format!("/sot init: {e}")),
        };
        let have = self.state.snapshot();
        let keywords: Vec<Keyword> = proposal
            .into_iter()
            .filter(|p| have.get(&p.name).is_none())
            .map(|p| Keyword {
                name: p.name,
                description: p.description.trim().to_string(),
                active: true,
                paths: p.paths,
            })
            .collect();
        if keywords.is_empty() {
            return say(cx, "/sot init: nothing new to propose");
        }
        let rows = keywords
            .iter()
            .map(|k| {
                menu_row(
                    &k.name,
                    vec![k.name.clone(), k.description.clone(), "proposed".into()],
                )
            })
            .collect();
        let footer = format!("{} keywords proposed; a accepts all and saves, esc discards", keywords.len());
        self.pending().proposal = Some(keywords);
        open_menu(
            cx,
            "sot",
            Menu {
                menu: INIT_MENU.into(),
                title: "Proposed keywords".into(),
                columns: vec!["KEYWORD".into(), "DESCRIPTION".into(), "STATE".into()],
                rows,
                keys: vec![menu_key("a", "accept all"), menu_key("esc", "discard")],
                footer: Some(footer),
                selected: None,
                ..Menu::default()
            },
        );
    }

    fn on_init(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        match act.key.as_str() {
            "a" => {
                let Some(keywords) = self.pending().proposal.take() else { return };
                close_menu(cx, INIT_MENU);
                let n = keywords.len();
                match self.state.update(|v| keywords.into_iter().try_for_each(|k| v.add(k))) {
                    Ok(()) => {
                        say(cx, &format!("added {n} keywords"));
                        say(cx, SAVED);
                    }
                    Err(e) => complain(cx, &e.to_string()),
                }
                self.open(cx, None, None);
            }
            "esc" => {
                self.pending().proposal = None;
                say(cx, "proposal discarded");
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------------------
    // Text forms

    async fn list(&self, cx: &mut CommandCx<'_>) {
        if let Some(w) = self.state.warning() {
            complain(cx, w);
        }
        let v = self.state.snapshot();
        if v.is_empty() {
            return say(cx, "no keywords; /sot add NAME description, or /sot init");
        }
        let width = v.all().iter().map(|k| k.name.len()).max().unwrap_or(0);
        let lines: Vec<String> = v
            .all()
            .iter()
            .map(|k| format!("{:<width$}  {:<8}  {}", k.name, state_word(k.active), k.description))
            .collect();
        say_lines(cx, &lines).await;
    }

    fn text_edit(&self, cx: &CommandCx<'_>, f: impl FnOnce(&mut Vocabulary) -> Result<(), SotError>, done: String) {
        match self.state.update(f) {
            Ok(()) => {
                say(cx, &done);
                say(cx, SAVED);
            }
            Err(e) => complain(cx, &e.to_string()),
        }
    }
}

impl Command for SotCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let args = args.trim();
            let (sub, rest) = match args.split_once(char::is_whitespace) {
                Some((s, r)) => (s, r.trim()),
                None => (args, ""),
            };
            match sub {
                "" => self.open(cx, None, None),
                "init" => self.init(cx).await,
                "list" => self.list(cx).await,
                "add" => {
                    let (name, description) = match rest.split_once(char::is_whitespace) {
                        Some((n, d)) => (n, d.trim()),
                        None => (rest, ""),
                    };
                    let k = Keyword {
                        name: name.to_string(),
                        description: description.to_string(),
                        active: true,
                        paths: Vec::new(),
                    };
                    self.text_edit(cx, |v| v.add(k), format!("added {name}"));
                }
                "on" | "off" if !rest.is_empty() => {
                    let on = sub == "on";
                    let done = format!("{rest} is {}", state_word(on));
                    self.text_edit(cx, |v| v.set_state(rest, on), done);
                }
                _ => complain(cx, &format!("usage: {}", self.spec.usage)),
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            match act.menu.as_str() {
                SOT_MENU => self.on_table(act, cx).await,
                RENAME_MENU => self.on_rename(act, cx),
                DELETE_MENU => self.on_delete(act, cx),
                INIT_MENU => self.on_init(act, cx),
                _ => {}
            }
        })
    }
}

fn state_word(active: bool) -> &'static str {
    if active { "active" } else { "inactive" }
}

/// `NAME: description`.
fn parse_new(text: &str) -> Result<Keyword, String> {
    let (name, description) = text
        .split_once(':')
        .ok_or_else(|| "type NAME: description".to_string())?;
    let name = name.trim().to_string();
    check_name(&name)?;
    let description = check_description(description)?;
    Ok(Keyword {
        name,
        description,
        active: true,
        paths: Vec::new(),
    })
}

const INIT_SYSTEM: &str = "You propose the source-of-truth vocabulary of a software project: \
a closed list of keywords that name its main areas, used to tag files as [SOT:KEYWORD]. \
Answer with only a JSON array of at most 15 objects {\"name\": string, \"description\": string, \
\"paths\": [string]}. A name matches [A-Z][A-Z0-9_]{0,31}; a description is one line of 1 to \
120 characters; paths are project-relative globs such as \"src/auth/**\". Keep the tags \
already in use.";

/// The top two folder levels with their file counts, and the tags already in the repo.
fn init_prompt(root: &std::path::Path) -> String {
    let mut folders: BTreeMap<String, usize> = BTreeMap::new();
    let mut top_files = 0usize;
    let mut walker = crate::index::walker(root);
    walker.filter_entry(|e| e.file_name() != ".git");
    for entry in walker.build().flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(root)
            .unwrap_or(entry.path())
            .to_string_lossy()
            .replace('\\', "/");
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.len() == 1 {
            top_files += 1;
            continue;
        }
        *folders.entry(format!("{}/", parts[0])).or_default() += 1;
        if parts.len() > 2 {
            *folders.entry(format!("{}/{}/", parts[0], parts[1])).or_default() += 1;
        }
    }
    let mut out = format!("Folders (files under each), {top_files} files at the top level:\n");
    for (folder, n) in folders.iter().take(400) {
        out.push_str(&format!("{folder} {n}\n"));
    }
    let tags = tagged_files(root);
    if tags.is_empty() {
        out.push_str("\nNo [SOT:...] tags are in use yet.\n");
    } else {
        out.push_str("\nTags already in use (files carrying each):\n");
        for (tag, files) in &tags {
            out.push_str(&format!("[SOT:{tag}] {}\n", files.len()));
        }
    }
    out
}

fn validate_proposal(list: &[Proposed]) -> Result<(), String> {
    if list.is_empty() {
        return Err("the list is empty".into());
    }
    if list.len() > MAX_PROPOSED {
        return Err(format!("{} keywords; at most {MAX_PROPOSED}", list.len()));
    }
    for (i, p) in list.iter().enumerate() {
        check_name(&p.name)?;
        check_description(&p.description).map_err(|e| format!("{}: {e}", p.name))?;
        compile(&p.paths).map_err(|e| format!("{}: {e}", p.name))?;
        if list[..i].iter().any(|q| q.name == p.name) {
            return Err(format!("{} is proposed twice", p.name));
        }
    }
    Ok(())
}
