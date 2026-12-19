//! `/compile-memory` and `/memory`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use futures_util::future::BoxFuture;
use rusqlite::params;
use teff_store::now_ms;

use super::compile::Compiler;
use super::dedupe::InsertOutcome;
use super::ids::mem_display;
use super::ledger::{Known, known_many};
use super::snapshot::{ImportContext, export_jsonl, export_markdown, import_jsonl};
use super::store::{
    Filter, Hit, HitKind, Memory, MemoryStore, MemoryType, NewMemory, Staleness, Trust, check_content, short_id,
};
use super::{MemoryError, ModelsCell};
use crate::commands::{Command, CommandSpec, complain, menu_key, menu_row, open_menu, say, say_lines};
use crate::engine::CommandCx;
use crate::protocol::{Menu, MenuAct, MenuSearch, Role};
use crate::sot::SotState;

pub const COMPILE_COMMAND: &str = "compile-memory";
pub const MEMORY_COMMAND: &str = "memory";
pub const MEMORY_MENU: &str = "memory";

/// Rows of `/memory search`.
const SEARCH_LIMIT: usize = 20;
/// Rows on one page of `/memory list`.
const LIST_PAGE: usize = 20;
/// Characters of a prompt in a one-line view.
const LINE_CHARS: usize = 100;
/// Milliseconds in a day, for `/memory expire`.
const DAY_MS: i64 = 86_400_000;
const USAGE: &str = "/memory [list [--type T] [--tag K] [--stale] | remember TEXT | search QUERY | show ID | \
merge KEEP DROP | rename ID TEXT | accept ID | expire ID DAYS|never | delete ID [--purge] | export [PATH] [--md] | import PATH | \
agent ROLE [clear]]";

pub struct CompileCommand {
    spec: CommandSpec,
    compiler: Compiler,
    models: Arc<ModelsCell>,
}

impl CompileCommand {
    pub fn new(compiler: Compiler, models: Arc<ModelsCell>) -> Self {
        CompileCommand {
            spec: CommandSpec::new(
                COMPILE_COMMAND,
                "Compile decisions and failed turns into memories",
                "/compile-memory",
            ),
            compiler,
            models,
        }
    }
}

impl Command for CompileCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let models = cx.models().clone();
            self.models.set(models.clone());
            let project = cx.project().name.clone();
            let result = self
                .compiler
                .run(models.as_ref(), Some(cx.session()), &project, cx.folder())
                .await;
            match result {
                Ok(report) => {
                    say(cx, &report.line());
                    if report.agent > 0 {
                        say(cx, &format!("{} failed subagent turns stored as agent memory", report.agent));
                    }
                    if report.skipped > 0 {
                        complain(cx, &format!("{} groups skipped: the model's answer never validated", report.skipped));
                    }
                    for w in &report.warnings {
                        complain(cx, w);
                    }
                }
                Err(e) => complain(cx, &e.to_string()),
            }
        })
    }
}

/// The type, staleness and search filters of the menu.
#[derive(Default)]
struct View {
    kind: Option<MemoryType>,
    staleness: Option<Staleness>,
    query: String,
}

pub struct MemoryCommand {
    spec: CommandSpec,
    store: Arc<MemoryStore>,
    sot: Option<Arc<SotState>>,
    models: Arc<ModelsCell>,
    view: Mutex<View>,
}

fn cut(text: &str, n: usize) -> String {
    let one: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() <= n {
        one
    } else {
        format!("{}…", one.chars().take(n - 1).collect::<String>())
    }
}

fn tags_cell(m: &Memory) -> String {
    if m.sot_tags.is_empty() { "-".into() } else { m.sot_tags.join(",") }
}

fn line(m: &Memory, marks: &str) -> String {
    let stale = if m.staleness == Staleness::Fresh { String::new() } else { format!(" ({})", m.staleness.as_str()) };
    let marks = if marks.is_empty() { String::new() } else { format!(" ({marks})") };
    format!(
        "[{}] {} {} {}/{}{stale}{marks}  {}",
        m.short_id(),
        m.kind.as_str(),
        tags_cell(m),
        m.trust.as_str(),
        m.verify.as_str(),
        m.content
    )
}

fn hit_line(h: &Hit) -> String {
    let label = match h.kind {
        HitKind::Memory => "memory",
        HitKind::Decision => "decision",
    };
    format!("{label} [{}]  {}", short_id(&h.id), cut(&h.text, LINE_CHARS))
}

/// The next type in the menu's cycle: none, each type, none.
fn next_kind(now: Option<MemoryType>) -> Option<MemoryType> {
    match now {
        None => Some(MemoryType::ALL[0]),
        Some(k) => MemoryType::ALL.iter().position(|t| *t == k).and_then(|i| MemoryType::ALL.get(i + 1)).copied(),
    }
}

/// The next staleness in the menu's cycle: all, fresh, stale, all.
fn next_staleness(now: Option<Staleness>) -> Option<Staleness> {
    match now {
        None => Some(Staleness::Fresh),
        Some(Staleness::Fresh) => Some(Staleness::Stale),
        _ => None,
    }
}

impl MemoryCommand {
    pub fn new(store: Arc<MemoryStore>, sot: Option<Arc<SotState>>, models: Arc<ModelsCell>) -> Self {
        MemoryCommand {
            spec: CommandSpec::new(
                MEMORY_COMMAND,
                "Browse and edit the project's compiled memories",
                USAGE,
            )
            .with_args(&["list", "remember", "search", "show", "merge", "rename", "accept", "expire", "delete", "export", "import", "agent"]),
            store,
            sot,
            models,
            view: Mutex::new(View::default()),
        }
    }

    fn view(&self) -> std::sync::MutexGuard<'_, View> {
        self.view.lock().unwrap_or_else(|p| p.into_inner())
    }

    // -----------------------------------------------------------------------------------
    // The menu

    fn open(&self, cx: &CommandCx<'_>, selected: Option<String>, note: Option<String>) {
        let (kind, staleness, query) = {
            let v = self.view();
            (v.kind, v.staleness, v.query.clone())
        };
        let searching = !query.trim().is_empty();
        let (rows, selected, title, footer) = if searching {
            let hits = match self.store.search(&query, SEARCH_LIMIT) {
                Ok(h) => h,
                Err(e) => return complain(cx, &e.to_string()),
            };
            let rows: Vec<_> = hits
                .iter()
                .map(|h| {
                    let label = match h.kind {
                        HitKind::Memory => "memory",
                        HitKind::Decision => "decision",
                    };
                    let mut row = menu_row(&h.id, vec![label.into(), h.tags.join(","), cut(&h.text, LINE_CHARS)]);
                    row.hint = Some(short_id(&h.id).to_string());
                    row
                })
                .collect();
            let selected = selected
                .filter(|s| hits.iter().any(|h| &h.id == s))
                .or_else(|| hits.first().map(|h| h.id.clone()));
            let title = format!("Memories: search `{}`", query.trim());
            let footer = note.unwrap_or_else(|| format!("{} matches", hits.len()));
            (rows, selected, title, footer)
        } else {
            let filter = Filter {
                kind,
                staleness,
                ..Default::default()
            };
            let memories = match self.store.list(&filter) {
                Ok(m) => m,
                Err(e) => return complain(cx, &e.to_string()),
            };
            let marks = self.marks(&memories);
            let rows: Vec<_> = memories
                .iter()
                .zip(&marks)
                .map(|(m, marks)| {
                    let staleness = if marks.is_empty() { m.staleness.as_str().to_string() } else { format!("{} ({marks})", m.staleness.as_str()) };
                    let mut row = menu_row(
                        &m.id,
                        vec![m.kind.as_str().into(), tags_cell(m), m.content.clone()],
                    );
                    row.hint = Some(format!("{}  {}, {}, {staleness}", m.short_id(), m.trust.as_str(), m.verify.as_str()));
                    row.dim = m.staleness != Staleness::Fresh || m.trust == Trust::Imported || !marks.is_empty();
                    row
                })
                .collect();
            let selected = selected
                .filter(|s| memories.iter().any(|m| &m.id == s))
                .or_else(|| memories.first().map(|m| m.id.clone()));
            let title = format!(
                "Memories: {}, {}",
                kind.map_or("all types", MemoryType::as_str),
                staleness.map_or("all", Staleness::as_str)
            );
            let footer = note.unwrap_or_else(|| {
                if memories.is_empty() {
                    "no memories here: /compile-memory writes them from your decisions and failed turns".into()
                } else {
                    format!("{} memories", memories.len())
                }
            });
            (rows, selected, title, footer)
        };
        open_menu(
            cx,
            MEMORY_COMMAND,
            Menu {
                menu: MEMORY_MENU.into(),
                title,
                columns: ["type", "tags", "memory"].map(String::from).to_vec(),
                rows,
                keys: vec![
                    menu_key("t", "type filter"),
                    menu_key("s", "stale"),
                    menu_key("enter", "show"),
                    menu_key("a", "accept imported"),
                    menu_key("d", "delete"),
                    menu_key("esc", "close"),
                ],
                footer: Some(footer),
                selected,
                search: Some(MenuSearch { query, hint: "Search memories".into() }),
                ..Menu::default()
            },
        );
    }

    async fn on_menu(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let row = act.row.clone();
        match act.key.as_str() {
            "t" => {
                let next = next_kind(self.view().kind);
                self.view().kind = next;
                self.open(cx, row, None);
            }
            "s" => {
                let next = next_staleness(self.view().staleness);
                self.view().staleness = next;
                self.open(cx, row, None);
            }
            "search" => {
                self.view().query = act.input.clone().unwrap_or_default();
                self.open(cx, None, None);
            }
            "enter" => {
                let Some(id) = row.clone() else { return };
                match self.show_lines(&id) {
                    Ok(lines) => say_lines(cx, &lines).await,
                    Err(e) => complain(cx, &e.to_string()),
                }
                self.open(cx, row, None);
            }
            "a" => {
                let Some(id) = row.clone() else { return };
                match self.store.accept(&id) {
                    Ok(true) => say(cx, &format!("accepted {}", short_id(&id))),
                    Ok(false) => complain(cx, &format!("{} is not an imported memory", short_id(&id))),
                    Err(e) => complain(cx, &e.to_string()),
                }
                self.open(cx, row, None);
            }
            "d" => {
                let Some(id) = row else { return };
                match self.store.delete(&id, false) {
                    Ok(()) => say(cx, &format!("deleted {}", short_id(&id))),
                    Err(e) => complain(cx, &e.to_string()),
                }
                self.open(cx, None, None);
            }
            _ => {}
        }
    }

    // -----------------------------------------------------------------------------------
    // The text forms

    /// Why the model does not see each of `list`, one text per memory: the ledger's word and the end of its life; empty when it does.
    fn marks(&self, list: &[Memory]) -> Vec<String> {
        let ids: Vec<&str> = list.iter().map(|m| m.id.as_str()).collect();
        let answers = known_many(self.store.db(), &ids);
        let now = now_ms();
        list.iter()
            .map(|m| {
                let mut parts = Vec::new();
                match answers.get(&m.id) {
                    Some(Known::Yes) => {}
                    Some(Known::Changed) => parts.push("changed outside teff"),
                    Some(Known::No) | None => parts.push("unsigned"),
                }
                // a stale memory has ended too, and says so already
                if m.staleness != Staleness::Stale && m.valid_to.is_some_and(|t| t <= now) {
                    parts.push("ended");
                }
                parts.join(", ")
            })
            .collect()
    }

    fn show_lines(&self, key: &str) -> Result<Vec<String>, MemoryError> {
        let m = self.store.resolve(key)?;
        let mut lines = vec![
            format!("[{}] {}", m.id, m.content),
            format!(
                "type {}, confidence {:.2}, {}, trust {}, verify {}{}",
                m.kind.as_str(),
                m.confidence,
                m.staleness.as_str(),
                m.trust.as_str(),
                m.verify.as_str(),
                m.origin.as_ref().map_or(String::new(), |o| format!(", imported from {o}"))
            ),
            format!("tags: {}", if m.sot_tags.is_empty() { "none".to_string() } else { m.sot_tags.join(", ") }),
            format!("symbols: {}", if m.symbols.is_empty() { "none".to_string() } else { m.symbols.join(", ") }),
        ];
        if m.sources.is_empty() {
            lines.push("provenance: none".into());
        } else {
            lines.push("provenance:".into());
            for source in &m.sources {
                lines.push(format!("  {}", self.provenance(source)));
            }
        }
        if let Some(why) = self.marks(std::slice::from_ref(&m)).pop().filter(|w| !w.is_empty()) {
            lines.push(format!("not given to the model: {why}"));
        }
        let links = self.store.links(&m.id)?;
        if !links.is_empty() {
            lines.push("links:".into());
            for l in links {
                let (arrow, other) = if l.source == m.id { ("->", &l.target) } else { ("<-", &l.source) };
                let text = self.store.get(other)?.map_or_else(String::new, |o| cut(&o.content, LINE_CHARS));
                lines.push(format!("  {} {arrow} [{}] {text}", l.kind.as_str(), short_id(other)));
            }
        }
        Ok(lines)
    }

    /// A decision id shows its prompt; `session:turn` shows the turn's summary.
    fn provenance(&self, source: &str) -> String {
        if let Some((session, turn)) = source.split_once(':')
            && let Ok(turn) = turn.parse::<u32>()
        {
            return match self.store.summary(session, turn) {
                Ok(Some((status, text))) => format!("turn {turn} {status}: {}", cut(&text, LINE_CHARS)),
                _ => format!("turn {turn} (summary gone)"),
            };
        }
        match self.store.decision(source) {
            Ok(Some((input, _))) => format!("request {}: {}", short_id(source), cut(&input, LINE_CHARS)),
            _ => format!("request {} (gone)", short_id(source)),
        }
    }

    fn parse_list(rest: &str) -> Result<(Filter, usize), String> {
        let mut f = Filter::default();
        let mut page = 1usize;
        let mut numbered = false;
        let mut words = rest.split_whitespace();
        while let Some(w) = words.next() {
            match w {
                "--type" => {
                    let t = words.next().ok_or("--type needs a type")?;
                    f.kind = Some(MemoryType::parse(t).ok_or_else(|| {
                        format!("unknown type `{t}`; one of {}", MemoryType::ALL.map(MemoryType::as_str).join(", "))
                    })?);
                }
                "--tag" => f.tag = Some(words.next().ok_or("--tag needs a keyword")?.to_string()),
                "--stale" => f.staleness = Some(Staleness::Stale),
                other => {
                    let parsed = other.parse::<usize>().ok().filter(|n| *n >= 1);
                    match parsed {
                        Some(n) if !numbered => {
                            page = n;
                            numbered = true;
                        }
                        _ => return Err(format!("unknown option `{other}`")),
                    }
                }
            }
        }
        Ok((f, page))
    }

    fn resolve_path(cx: &CommandCx<'_>, raw: &str) -> PathBuf {
        let p = PathBuf::from(raw);
        if p.is_absolute() { p } else { cx.root().join(p) }
    }

    async fn text(&self, args: &str, cx: &mut CommandCx<'_>) {
        let args = args.trim();
        let (sub, rest) = args.split_once(char::is_whitespace).map_or((args, ""), |(a, b)| (a, b.trim()));
        let outcome: Result<Vec<String>, String> = match sub {
            "list" => Self::parse_list(rest).and_then(|(f, page)| {
                let found = self.store.list(&f).map_err(|e| e.to_string())?;
                if found.is_empty() {
                    return Ok(vec!["no memories".to_string()]);
                }
                let start = (page - 1).saturating_mul(LIST_PAGE);
                let end = start.saturating_add(LIST_PAGE).min(found.len());
                let slice = found.get(start..end).unwrap_or(&[]);
                if slice.is_empty() {
                    return Ok(vec!["no memories".to_string()]);
                }
                let marks = self.marks(slice);
                let mut lines: Vec<String> = slice.iter().zip(&marks).map(|(m, marks)| line(m, marks)).collect();
                let mut page_line = format!("{end} of {}", found.len());
                if end < found.len() {
                    page_line.push_str(&format!("  next: /memory list {}", page + 1));
                }
                lines.push(page_line);
                Ok(lines)
            }),
            "remember" if !rest.is_empty() => self.remember(rest),
            "search" if !rest.is_empty() => self
                .store
                .search(rest, SEARCH_LIMIT)
                .map(|hits| if hits.is_empty() { vec!["nothing found".to_string()] } else { hits.iter().map(hit_line).collect() })
                .map_err(|e| e.to_string()),
            "show" if !rest.is_empty() => self.show_lines(rest).map_err(|e| e.to_string()),
            "merge" => self.merge(rest),
            "rename" => self.rename(rest),
            "accept" => self.accept(rest),
            "expire" => self.expire(rest),
            "delete" => self.delete(rest),
            "export" => self.export(cx, rest),
            "import" if !rest.is_empty() => self.import(cx, rest),
            "agent" => self.agent(rest),
            _ => Err(format!("usage: {USAGE}")),
        };
        match outcome {
            Ok(lines) => say_lines(cx, &lines).await,
            Err(e) => complain(cx, &e),
        }
    }

    fn merge(&self, rest: &str) -> Result<Vec<String>, String> {
        let [keep, drop] = rest.split_whitespace().collect::<Vec<_>>()[..] else {
            return Err("usage: /memory merge KEEP DROP".into());
        };
        let (keep, drop) = (self.store.resolve(keep).map_err(|e| e.to_string())?, self.store.resolve(drop).map_err(|e| e.to_string())?);
        self.store.merge(&keep.id, &drop.id).map_err(|e| e.to_string())?;
        Ok(vec![format!("merged {} into {}", drop.short_id(), keep.short_id())])
    }

    fn remember(&self, rest: &str) -> Result<Vec<String>, String> {
        let content = rest.trim();
        check_content(content)?;
        let mut n = NewMemory::new(content, MemoryType::Fact).by(super::ledger::Writer::User);
        n.trust = Trust::User;
        n.sources = vec!["user".to_string()];
        let (id, reply) = match self.store.insert_unique(n).map_err(|e| e.to_string())? {
            InsertOutcome::Created(id) => (id, "remembered"),
            InsertOutcome::Duplicate { existing, .. } => (existing, "already remembered as"),
        };
        let m = self.store.get(&id).map_err(|e| e.to_string())?.ok_or_else(|| format!("memory {id} is gone"))?;
        Ok(vec![format!("{reply} {}", mem_display(&m.id, m.created_at))])
    }

    fn rename(&self, rest: &str) -> Result<Vec<String>, String> {
        let (key, text) = rest.split_once(char::is_whitespace).ok_or("usage: /memory rename ID TEXT")?;
        let m = self.store.resolve(key).map_err(|e| e.to_string())?;
        self.store.rename(&m.id, text.trim()).map_err(|e| e.to_string())?;
        Ok(vec![format!("renamed {}", m.short_id())])
    }

    fn accept(&self, rest: &str) -> Result<Vec<String>, String> {
        let key = rest.split_whitespace().next().filter(|_| rest.split_whitespace().count() == 1);
        let m = self.store.resolve(key.ok_or("usage: /memory accept ID")?).map_err(|e| e.to_string())?;
        if self.store.accept(&m.id).map_err(|e| e.to_string())? {
            Ok(vec![format!("accepted {}", m.short_id())])
        } else {
            Err(format!("{} is not an imported memory", m.short_id()))
        }
    }

    /// `expire ID DAYS|never`: sets or clears `valid_to`; the row is kept and the model stops seeing it once the date passes.
    fn expire(&self, rest: &str) -> Result<Vec<String>, String> {
        const EXPIRE_USAGE: &str = "usage: /memory expire ID DAYS|never";
        let [key, when] = rest.split_whitespace().collect::<Vec<_>>()[..] else { return Err(EXPIRE_USAGE.into()) };
        let days = if when == "never" { None } else { Some(when.parse::<u32>().map_err(|_| EXPIRE_USAGE.to_string())?) };
        let m = self.store.resolve(key).map_err(|e| e.to_string())?;
        if days != Some(0) && self.replaced(&m)? {
            return Err(format!("{} was replaced or is stale; add a new memory instead", m.short_id()));
        }
        let until = days.map(|d| now_ms() + i64::from(d) * DAY_MS);
        let id = m.id.clone();
        self.store
            .db()
            .write(move |tx| {
                tx.execute("UPDATE memories SET valid_to = ?1, updated_at = ?2 WHERE id = ?3", params![until, now_ms(), id])?;
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        Ok(vec![match days {
            None => format!("{} no longer ends", m.short_id()),
            Some(0) => format!("{} ended", m.short_id()),
            Some(d) => format!("{} ends in {d} days", m.short_id()),
        }])
    }

    /// Whether another memory supersedes `m`, or `m` is stale: its end is not an expiry to take back.
    fn replaced(&self, m: &Memory) -> Result<bool, String> {
        if m.staleness == Staleness::Stale {
            return Ok(true);
        }
        let id = m.id.clone();
        self.store
            .db()
            .read(move |c| Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM memories WHERE supersedes = ?1)", [&id], |r| r.get::<_, bool>(0))?))
            .map_err(|e| e.to_string())
    }

    fn delete(&self, rest: &str) -> Result<Vec<String>, String> {
        let mut purge = false;
        let mut key = None;
        for w in rest.split_whitespace() {
            if w == "--purge" {
                purge = true;
            } else if key.replace(w).is_some() {
                return Err("usage: /memory delete ID [--purge]".into());
            }
        }
        let m = self.store.resolve(key.ok_or("usage: /memory delete ID [--purge]")?).map_err(|e| e.to_string())?;
        self.store.delete(&m.id, purge).map_err(|e| e.to_string())?;
        Ok(vec![format!("{} {}", if purge { "purged" } else { "deleted" }, m.short_id())])
    }

    fn export(&self, cx: &CommandCx<'_>, rest: &str) -> Result<Vec<String>, String> {
        let markdown = rest.split_whitespace().any(|w| w == "--md");
        let path = rest.split_whitespace().filter(|w| *w != "--md").collect::<Vec<_>>().join(" ");
        let path = if path.is_empty() {
            cx.folder().join(if markdown { "memory-export.md" } else { "memory-export.jsonl" })
        } else {
            Self::resolve_path(cx, &path)
        };
        let text = if markdown {
            export_markdown(&self.store)
        } else {
            export_jsonl(&self.store, &cx.project().name)
        }
        .map_err(|e| e.to_string())?;
        crate::tools::write_atomically(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(vec![format!("exported to {}", path.display())])
    }

    fn import(&self, cx: &CommandCx<'_>, rest: &str) -> Result<Vec<String>, String> {
        let path = Self::resolve_path(cx, rest);
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let report = import_jsonl(&self.store, &text, &ImportContext::for_project(&self.store, self.sot.clone()))
            .map_err(|e| e.to_string())?;
        Ok(vec![report.line()])
    }

    fn agent(&self, rest: &str) -> Result<Vec<String>, String> {
        let mut words = rest.split_whitespace();
        let name = words.next().ok_or("usage: /memory agent ROLE [clear]")?;
        let role = serde_json::from_value::<Role>(serde_json::Value::String(name.to_lowercase()))
            .map_err(|_| format!("unknown role `{name}`; one of orchestrator, implementor, worker, reviewer, utility"))?;
        match words.next() {
            Some("clear") => Ok(vec![format!("cleared {} memories of {name}", self.store.clear_agent(role).map_err(|e| e.to_string())?)]),
            Some(other) => Err(format!("unknown option `{other}`")),
            None => {
                let all = self.store.agent_memories(role).map_err(|e| e.to_string())?;
                Ok(if all.is_empty() {
                    vec![format!("no memories for {name}")]
                } else {
                    all.iter().map(|a| format!("[{}] {}  {}", short_id(&a.id), a.kind, a.content)).collect()
                })
            }
        }
    }
}

impl Command for MemoryCommand {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            self.models.set(cx.models().clone());
            if args.trim().is_empty() {
                self.open(cx, None, None);
            } else {
                self.text(args, cx).await;
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if act.menu == MEMORY_MENU {
                self.on_menu(act, cx).await;
            }
        })
    }
}
