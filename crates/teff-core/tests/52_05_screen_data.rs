//! What the screens are handed: rows in words, controls, the context bar, the health marks and the saved sentences.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::path::Path;
use std::process::Command as Process;
use std::sync::Arc;
use std::time::Duration;

use commands_common::*;
use futures_util::future::BoxFuture;
use regex::Regex;
use serde_json::Value;
use teff_core::commands::controls::for_key;
use teff_core::commands::settings_first::value_text;
use teff_core::commands::settings_groups::GROUPS;
use teff_core::commands::settings_index::CATEGORIES;
use teff_core::commands::{Command, CommandSpec, Registry as Commands, say, section};
use teff_core::config::rules::ValueKind;
use teff_core::config::schema::Registry;
use teff_core::config::{self, Target};
use teff_core::engine::CommandCx;
use teff_core::models::{ModelChoice, Models, PickError, Picked};
use teff_core::protocol::{ControlKind, Event, FrontEnd, Menu, MenuRow, Op, RowMark, StatsTone, StatsView};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with, text_reply};
use teff_core::trouble;
use teff_provider::fallback::ModelKey;
use teff_provider::{Price, ProviderError, StopReason, StreamEvent, Usage};

/// A menu event as one value.
fn menu_of(event: &Event) -> Option<Menu> {
    match event {
        Event::Menu { menu, title, columns, rows, keys, footer, selected, search, empty, tabs, tab } => Some(Menu {
            menu: menu.clone(),
            title: title.clone(),
            columns: columns.clone(),
            rows: rows.clone(),
            keys: keys.clone(),
            footer: footer.clone(),
            selected: selected.clone(),
            search: search.clone(),
            empty: empty.clone(),
            tabs: tabs.clone(),
            tab: *tab,
        }),
        _ => None,
    }
}

fn menus_in(events: &[Event]) -> Vec<Menu> {
    events.iter().filter_map(menu_of).collect()
}

/// The last menu of `events` with this id.
fn menu_at(events: &[Event], id: &str) -> Menu {
    menus_in(events).into_iter().rev().find(|m| m.menu == id).unwrap_or_else(|| panic!("no menu {id} in {events:?}"))
}

/// The row of a config key: its row key, or its hint in an old search result.
fn row_for<'a>(menu: &'a Menu, key: &str) -> &'a MenuRow {
    let found = menu.rows.iter().find(|r| r.key == key || r.hint.as_deref() == Some(key));
    found.unwrap_or_else(|| panic!("no row {key}: {:?}", menu.rows))
}

/// The label of a row: its first cell.
fn label_of(row: &MenuRow) -> String {
    row.cells.first().map(|c| c.trim().to_string()).unwrap_or_default()
}

/// The value of a row in words: its second cell.
fn value_of(row: &MenuRow) -> String {
    row.cells.get(1).map(|c| c.trim().to_string()).unwrap_or_default()
}

fn help_of(row: &MenuRow) -> String {
    row.help.clone().unwrap_or_default()
}

/// Every word a row shows: cells, hint and help line.
fn words_of(row: &MenuRow) -> String {
    format!("{} | {} | {}", row.cells.join(" | "), row.hint.clone().unwrap_or_default(), help_of(row))
}

fn stats_views(events: &[Event]) -> Vec<StatsView> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::StatsView { view } => Some(view.clone()),
            _ => None,
        })
        .collect()
}

async fn screens_on(front: &mut FrontEnd) {
    front.ops.send(Op::Screens { on: true }).await.unwrap();
}

fn write_file(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn global_file(env: &Env, name: &str, text: &str) {
    write_file(&env.home().join(name), text);
}

fn project_file(env: &Env, name: &str, text: &str) {
    write_file(&env.root.join(".teff").join(name), text);
}

fn set(env: &Env, key: &str, value: &str, target: Target) {
    config::set(&env.teff_home(), &env.project(), key, value, target).unwrap_or_else(|e| panic!("set {key}: {e}"));
}

/// A models list with a fixed model in use and fixed choices.
struct Fake {
    inner: StaticModels,
    current: ModelKey,
    choices: Vec<ModelChoice>,
}

impl Models for Fake {
    fn pick(&self, role: teff_core::protocol::Role) -> Result<Picked, PickError> {
        self.inner.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err);
    }

    fn price(&self, _key: &ModelKey, _usage: &Usage) -> Option<f64> {
        None
    }

    fn current(&self, _role: teff_core::protocol::Role) -> Option<ModelKey> {
        Some(self.current.clone())
    }

    fn choices(&self) -> Vec<ModelChoice> {
        self.choices.clone()
    }
}

fn key_of(provider: &str, model: &str) -> ModelKey {
    ModelKey { provider: provider.into(), model: model.into() }
}

fn choice(provider: &str, model: &str, context: u64) -> ModelChoice {
    ModelChoice {
        image_input: false,
        key: key_of(provider, model),
        variant: None,
        context,
        tools: true,
        reasoning: false,
        price: Some(Price { input: 3.0, output: 15.0, cache_read: None, cache_write: None }),
        has_key: true,
    }
}

fn fake_session(env: &Env, script: ScriptedProvider, current: ModelKey, choices: Vec<ModelChoice>) -> (FrontEnd, SessionHandle) {
    let models = Arc::new(Fake { inner: StaticModels::new(Arc::new(script.clone())), current, choices });
    engine_with(&env.root, script, Approvals::Interactive, move |b| {
        b.models(models);
    })
}

/// The menus of these commands, with the screens on.
async fn menus_of(front: &mut FrontEnd, commands: &[(&str, &str)]) -> Vec<Menu> {
    screens_on(front).await;
    let mut out = Vec::new();
    for (name, args) in commands {
        out.extend(menus_in(&command(front, name, args).await));
    }
    out
}

/// The menus this unit changes, reached by their commands.
const OWN: [(&str, &str); 15] = [
    ("settings", ""),
    ("settings", "models"),
    ("settings", "work"),
    ("settings", "git"),
    ("settings", "context"),
    ("settings", "screen"),
    ("settings", "changed"),
    ("settings", "budget"),
    ("harness", ""),
    ("cache", ""),
    ("hooks", ""),
    ("output-style", ""),
    ("workflow", "roles"),
    ("context", "budget"),
    ("model", ""),
];

/// A session with two hooks and a lifetime set, so every menu has rows.
fn full_env() -> Env {
    let env = Env::new();
    global_file(
        &env,
        "config.toml",
        "[cache]\nttl = \"36m\"\n\n[[hooks]]\nevent = \"turn_end\"\nrun = \"echo hi\"\n\n[[hooks]]\nevent = \"session_end\"\nrun = \"echo bye\"\n",
    );
    env
}

#[tokio::test]
async fn no_menu_shows_a_raw_key() {
    let env = full_env();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let mut menus = menus_of(&mut front, &OWN).await;
    menus.extend(menus_in(&command(&mut front, "model", "worker").await));
    let raw = Regex::new(r"[a-z_]+\.[a-z_.]+").unwrap();
    let range = Regex::new(r"\([^()]*\|[^()]*\)").unwrap();
    assert!(menus.len() >= OWN.len(), "every command opens a menu: {}", menus.len());
    for menu in &menus {
        let id = &menu.menu;
        for row in &menu.rows {
            for cell in &row.cells {
                assert!(!raw.is_match(cell) && !range.is_match(cell), "{id}: `{cell}` is a raw key or a raw range in {row:?}");
            }
        }
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn old_keys_still_work() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    command(&mut front, "harness", "").await;
    for (key, target) in [("space", "session"), ("s", "project"), ("S", "global")] {
        let events = menu_action(&mut front, "harness", Some("harness.rtk"), key, None).await;
        assert!(errors(&events).is_empty(), "{key}: {events:?}");
        assert!(!findings(&events).is_empty(), "{key} says what it did ({target}): {events:?}");
    }
    let saved = std::fs::read_to_string(env.root.join(".teff").join("config.toml")).unwrap_or_default();
    assert!(saved.contains("rtk = false"), "s writes the project file: {saved}");
    let saved = std::fs::read_to_string(env.home().join("config.toml")).unwrap_or_default();
    assert!(saved.contains("rtk = false"), "S writes the user file: {saved}");

    command(&mut front, "cache", "").await;
    for key in ["c", "d"] {
        let events = menu_action(&mut front, "cache", Some("worker"), key, None).await;
        assert!(menus_in(&events).iter().any(|m| m.menu == "cache.scope"), "{key} asks where: {events:?}");
    }

    command(&mut front, "hooks", "").await;
    let events = menu_action(&mut front, "hooks", None, "a", None).await;
    assert!(menus_in(&events).iter().any(|m| m.menu == "hooks.template"), "a offers the templates: {events:?}");

    command(&mut front, "workflow", "roles").await;
    let events = menu_action(&mut front, "workflow", Some("workflow.gate.pass"), "e", Some("0.9")).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let written = std::fs::read_to_string(env.root.join(".teff").join("workflow.toml")).unwrap_or_default();
    assert!(written.contains("pass = 0.9"), "e writes the project file: {written}");
    let events = menu_action(&mut front, "workflow", Some("workflow.roles.worker"), "enter", None).await;
    assert!(menus_in(&events).iter().any(|m| m.menu == "workflow.role"), "enter opens the role: {events:?}");
    let events = menu_action(&mut front, "workflow.role", None, "a", None).await;
    assert!(menus_in(&events).iter().any(|m| m.menu == "workflow.add"), "a offers the models: {events:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn harness_rows_have_controls() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let menu = menu_at(&command(&mut front, "harness", "").await, "harness");
    assert_eq!(menu.rows.len(), 26);
    let mut groups: Vec<String> = Vec::new();
    for row in &menu.rows {
        let group = row.group.clone().unwrap_or_else(|| panic!("a row with no group: {row:?}"));
        if groups.last() != Some(&group) {
            groups.push(group);
        }
    }
    assert_eq!(groups, ["For every command", "What the model reads", "Plan and judge", "Context"]);
    for row in &menu.rows {
        let key = &row.key;
        let label = label_of(row);
        assert!(!label.is_empty() && label != *key && !label.contains('.'), "{key}: a plain label, not `{label}`");
        let found = Registry::shared().get(key).unwrap_or_else(|| panic!("no key {key} in the registry"));
        assert_eq!(row.control.is_some(), for_key(found, None).is_some(), "{key}: a control where the key has stops");
        if key.starts_with("harness.") {
            let control = row.control.as_ref().unwrap_or_else(|| panic!("{key} has no control"));
            assert_eq!(control.kind, ControlKind::Toggle, "{key}");
            let labels: Vec<&str> = control.stops.iter().map(|s| s.label.as_str()).collect();
            assert_eq!(labels, ["on", "off"], "{key}");
        }
    }
    let label_of_key = |key: &str| menu.keys.iter().find(|k| k.key == key).map(|k| k.label.clone());
    assert_eq!(label_of_key("s").as_deref(), Some("save for this project"));
    assert_eq!(label_of_key("S").as_deref(), Some("save for all projects"));
    assert!(menu.keys.iter().any(|k| k.label == "change"), "a key labelled change: {:?}", menu.keys);
    finish(front, handle).await;
}

#[tokio::test]
async fn session_and_unsaved_values_are_said() {
    let env = Env::new();
    global_file(&env, "workflow.toml", "version = 2\n\n[policy]\nlock = [\"plan.enforce\"]\n");
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let opened = command(&mut front, "harness", "").await;
    let locked = menu_at(&opened, "harness");
    let enforce = help_of(row_for(&locked, "plan.enforce"));
    assert!(enforce.contains("locked by your organisation"), "{enforce}");
    assert!(enforce.ends_with("plan.enforce"), "the help line ends with the key: {enforce}");
    assert!(!help_of(row_for(&locked, "plan.roles.worker")).contains("locked"), "only the named key");

    let off = menu_at(&menu_action(&mut front, "harness", Some("harness.rtk"), "space", None).await, "harness");
    let rtk = help_of(row_for(&off, "harness.rtk"));
    assert!(rtk.contains("off for this session only"), "{rtk}");
    assert!(rtk.ends_with("harness.rtk"), "{rtk}");

    let held = menu_at(&menu_action(&mut front, "harness", Some("context.compact_at"), "enter", Some("0.4")).await, "harness");
    let compact = row_for(&held, "context.compact_at");
    assert_eq!(value_of(compact), "40%");
    assert!(help_of(compact).contains("not saved yet"), "{compact:?}");
    assert!(help_of(compact).ends_with("context.compact_at"), "{compact:?}");
    finish(front, handle).await;

    let env = Env::new();
    global_file(&env, "config.toml", "[harness]\nrtk = false\n");
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    command(&mut front, "harness", "").await;
    let on = menu_at(&menu_action(&mut front, "harness", Some("harness.rtk"), "space", None).await, "harness");
    let rtk = help_of(row_for(&on, "harness.rtk"));
    assert!(rtk.contains("on for this session only"), "{rtk}");
    assert!(rtk.ends_with("harness.rtk"), "{rtk}");
    finish(front, handle).await;
}

#[tokio::test]
async fn cache_output_hooks_rows() {
    let env = Env::new();
    global_file(&env, "config.toml", "[cache]\nttl = \"36m\"\n\n[[hooks]]\nevent = \"turn_end\"\nrun = \"echo hi\"\n\n[[hooks]]\nevent = \"turn_end\"\nrun = \"exit 1\"\n");
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![text_reply("done")]));
    start(&mut front).await;

    let cache = menu_at(&command(&mut front, "cache", "").await, "cache");
    let worker = row_for(&cache, "worker");
    assert!(value_of(worker).contains("36 min"), "{worker:?}");
    assert!(value_of(row_for(&cache, "orchestrator")).contains("36 min"), "one setting for every agent type");
    let key_label = |key: &str| cache.keys.iter().find(|k| k.key == key).map(|k| k.label.clone());
    assert_eq!(key_label("c").as_deref(), Some("customize"));
    assert_eq!(key_label("d").as_deref(), Some("back to default"));

    let style = menu_at(&command(&mut front, "output-style", "").await, "output-style");
    let efficient = row_for(&style, "efficient");
    assert!(efficient.hint.as_deref().is_some_and(|h| h.contains("findings")), "the sentence is the hint: {efficient:?}");
    assert!(row_for(&style, "descriptive").hint.as_deref().is_some_and(|h| h.contains("reasoning")));
    assert_eq!(efficient.mark, RowMark::On, "the style in use is marked: {efficient:?}");
    assert_ne!(row_for(&style, "descriptive").mark, RowMark::On);
    assert!(style.rows.iter().all(|r| !r.cells.iter().any(|c| c.trim() == "*")), "no star cell: {:?}", style.rows);
    command(&mut front, "output-style-descriptive", "").await;
    let style = menu_at(&command(&mut front, "output-style", "").await, "output-style");
    assert_eq!(row_for(&style, "descriptive").mark, RowMark::On, "{style:?}");
    assert_ne!(row_for(&style, "efficient").mark, RowMark::On);

    turn(&mut front, "go").await;
    let mut hooks = menu_at(&command(&mut front, "hooks", "").await, "hooks");
    for _ in 0..40 {
        if hooks.rows.iter().all(|r| r.mark != RowMark::None) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        hooks = menu_at(&command(&mut front, "hooks", "").await, "hooks");
    }
    assert_eq!(hooks.rows.len(), 2, "one row per hook, in the order configured: {:?}", hooks.rows);
    assert_eq!(hooks.rows[0].mark, RowMark::On, "{:?}", hooks.rows[0]);
    assert_eq!(hooks.rows[1].mark, RowMark::Fail, "{:?}", hooks.rows[1]);
    let add = hooks.keys.iter().find(|k| k.key == "a").map(|k| k.label.clone());
    assert_eq!(add.as_deref(), Some("add from a template"));
    finish(front, handle).await;
}

fn git_in(root: &Path, args: &[&str]) -> bool {
    Process::new("git").arg("-C").arg(root).args(args).output().is_ok_and(|o| o.status.success())
}

/// A repository on `main` with one commit; false when git cannot run here.
fn repo(root: &Path) -> bool {
    let steps: [&[&str]; 6] = [
        &["init", "-b", "main"],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.invalid"],
        &["config", "commit.gpgsign", "false"],
        &["config", "core.autocrlf", "false"],
        &["config", "core.safecrlf", "false"],
    ];
    if !steps.iter().all(|s| git_in(root, s)) {
        eprintln!("skip: git cannot run here");
        return false;
    }
    std::fs::write(root.join("initial.rs"), "fn main() {}\n").unwrap();
    git_in(root, &["add", "initial.rs"]) && git_in(root, &["commit", "-m", "chore: initial"])
}

#[tokio::test]
async fn workflow_screens_are_rows() {
    let env = Env::new();
    let in_repo = repo(&env.root);
    set(&env, "workflow.roles.worker", "[\"scripted/scripted-1\"]", Target::Global);
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    screens_on(&mut front).await;

    let roles = menu_at(&command(&mut front, "workflow", "roles").await, "workflow");
    let worker = row_for(&roles, "workflow.roles.worker");
    assert!(!label_of(worker).is_empty() && !label_of(worker).contains('.'), "a plain label: {worker:?}");
    assert!(value_of(worker).contains("scripted/scripted-1"), "the value in words: {worker:?}");
    assert!(help_of(worker).ends_with("workflow.roles.worker"), "the help line ends with the key: {worker:?}");
    let role = menu_at(&menu_action(&mut front, "workflow", Some("workflow.roles.worker"), "enter", None).await, "workflow.role");
    assert!(!role.rows.is_empty(), "the role lists its model: {role:?}");
    for row in &role.rows {
        assert!(row.cells.iter().all(|c| c.trim().parse::<u32>().is_err()), "no numbered column: {row:?}");
    }

    if in_repo {
        let git = menu_at(&command(&mut front, "workflow", "git").await, "screen-git");
        assert!(git.rows.iter().all(|r| r.cells.len() == 2), "a label and a value on every row: {:?}", git.rows);
        assert!(git.rows.iter().any(|r| value_of(r).contains("main")), "the branch is a value: {:?}", git.rows);
    }

    env.db()
        .write(|tx| {
            tx.execute(
                "INSERT INTO sessions (id,role,mode,output_style,created_at,updated_at) VALUES ('seed','orchestrator','auto','efficient',0,0)",
                [],
            )?;
            for (id, task, phase, verdict, behaviour, at) in
                [("g1", "T1", "plan", "yes", "proceed", 1000_i64), ("g2", "T2", "review", "no", "replan", 2000_i64)]
            {
                tx.execute(
                    "INSERT INTO gate_decisions (id,session_id,turn,task_id,phase,attempt,verdict,weight,behaviour,hard,soft,missing,conflicts,evidence_refs,evidence,latency_ms,outcome,outcome_notes,created_at,outcome_at) VALUES (?1,'seed',1,?2,?3,1,?4,0.7,?5,'[]','[]','[]','[]','[]',NULL,NULL,NULL,NULL,?6,NULL)",
                    rusqlite::params![id, task, phase, verdict, behaviour, at],
                )?;
            }
            Ok(())
        })
        .unwrap();
    let events = command(&mut front, "workflow", "gate").await;
    assert!(!findings(&events).iter().any(|l| l.starts_with("last ")), "the decisions are rows, not printed text: {events:?}");
    let gate = menu_at(&events, "gate");
    let (bad, good) = (row_for(&gate, "g2"), row_for(&gate, "g1"));
    assert_eq!((bad.mark, good.mark), (RowMark::Fail, RowMark::On), "{bad:?} {good:?}");
    assert!(words_of(bad).contains("T2") && words_of(bad).contains("review"), "mark, name, time, result: {bad:?}");
    assert!(bad.cells.len() <= 4, "no raw columns: {bad:?}");
    let details = menu_action(&mut front, "gate", Some("g1"), "enter", None).await;
    assert!(findings(&details).iter().any(|l| l == "decision  g1"), "enter opens the details: {details:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn context_parts_add_up() {
    let env = Env::new();
    let usage = Usage {
        input: 200,
        output: 10,
        cache_read: 50,
        cache_write: 25,
        reasoning: 0,
        cost_usd: None,
        response_id: None,
        cache_write_known: true,
    };
    let script = ScriptedProvider::new(vec![vec![
        StreamEvent::TextDelta("answer".into()),
        StreamEvent::Usage(usage),
        StreamEvent::Done { stop: StopReason::EndTurn, model_served: None },
    ]]);
    let (mut front, handle) = fake_session(&env, script, StaticModels::key(), vec![choice("scripted", "scripted-1", 100_000)]);
    start(&mut front).await;
    turn(&mut front, "question").await;
    screens_on(&mut front).await;
    let events = command(&mut front, "context", "").await;
    let view = stats_views(&events).pop().expect("/context opens the stats view");
    let labels: Vec<&str> = view.bar.iter().map(|p| p.label.as_str()).collect();
    assert_eq!(
        labels,
        ["Messages", "Tool results", "Files and instructions", "Tools", "System prompt", "Memory", "Vocabulary", "Free"]
    );
    let tones: Vec<StatsTone> = view.bar.iter().map(|p| p.tone).collect();
    let want = [
        StatsTone::Plain,
        StatsTone::Shell,
        StatsTone::Ok,
        StatsTone::Agent,
        StatsTone::Path,
        StatsTone::Warn,
        StatsTone::Number,
        StatsTone::Line,
    ];
    assert_eq!(tones, want);
    let whole: u64 = view.bar.iter().map(|p| p.tokens).sum();
    assert_eq!(whole, 100_000, "the parts add up to the window: {:?}", view.bar);
    let used: u64 = view.bar[..7].iter().map(|p| p.tokens).sum();
    assert_eq!(used, 275, "what the call sent: {:?}", view.bar);
    assert_eq!(view.bar[7].tokens, 100_000 - 275, "free is the rest");
    let permille: u32 = view.bar.iter().map(|p| u32::from(p.permille)).sum();
    assert_eq!(permille, 1000, "the shares add up to the whole: {:?}", view.bar);
    assert!(view.bar[0].tokens > 0, "the messages hold tokens: {:?}", view.bar);
    finish(front, handle).await;
}

#[tokio::test]
async fn unknown_window_has_no_percent() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    screens_on(&mut front).await;
    let events = command(&mut front, "context", "").await;
    let view = stats_views(&events).pop().expect("/context opens the stats view");
    assert_eq!(view.bar.len(), 7, "no Free part: {:?}", view.bar);
    assert!(view.bar.iter().all(|p| p.label != "Free"), "{:?}", view.bar);
    let texts: Vec<String> = view.lines.iter().map(|l| l.value.iter().map(|s| s.text.as_str()).collect::<String>()).collect();
    let line = texts
        .iter()
        .find(|t| t.contains("window is not known"))
        .unwrap_or_else(|| panic!("a line says the window is not known: {texts:?}"));
    let shape = Regex::new(r"^\s*\d[\d.,]*[kM]? tokens {3}the size of this model's window is not known\s*$").unwrap();
    assert!(shape.is_match(line), "`{line}`");
    assert!(!line.contains('%'), "no percent without a window: `{line}`");
    finish(front, handle).await;
}

#[tokio::test]
async fn budget_rows_have_values() {
    let env = Env::new();
    global_file(&env, "workflow.toml", "version = 2\n\n[budget]\nsession_usd = 0.0\n");
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let menu = menu_at(&command(&mut front, "context", "budget").await, "budget");
    for row in menu.rows.iter().filter(|r| !r.dim) {
        assert!(!value_of(row).is_empty(), "a row with no value: {row:?}");
    }
    assert!(menu.rows.iter().any(|r| value_of(r).eq_ignore_ascii_case("no limit")), "a value that does not exist reads no limit: {:?}", menu.rows);
    finish(front, handle).await;

    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let menu = menu_at(&command(&mut front, "context", "budget").await, "budget");
    assert!(menu.rows.iter().all(|r| !value_of(r).eq_ignore_ascii_case("no limit")), "{:?}", menu.rows);
    assert!(menu.rows.iter().any(|r| value_of(r).contains("$5.00")), "the limit is a value: {:?}", menu.rows);
    finish(front, handle).await;
}

#[tokio::test]
async fn model_names_are_whole() {
    let env = Env::new();
    let names = ["gateway-reasoning-large-context-alpha", "gateway-reasoning-large-context-bravo", "gateway-reasoning-large-context-charlie"];
    let choices: Vec<ModelChoice> = names.iter().map(|n| choice("gateway", n, 200_000)).collect();
    let (mut front, handle) = fake_session(&env, ScriptedProvider::new(vec![]), key_of("gateway", names[0]), choices);
    start(&mut front).await;
    let menu = menu_at(&command(&mut front, "model", "").await, "models");
    assert!(menu.columns.iter().all(|c| c.trim().is_empty()), "no header: {:?}", menu.columns);
    for name in names {
        let row = menu
            .rows
            .iter()
            .find(|r| label_of(r) == name)
            .unwrap_or_else(|| panic!("a row named {name} and nothing more: {:?}", menu.rows));
        assert_eq!(row.group.as_deref(), Some("gateway"), "the provider stands in the heading: {row:?}");
        assert_eq!(row.cells.len(), 3, "the name, the window and the price class: {row:?}");
        assert_eq!(row.cells[1].trim(), "200k", "{row:?}");
        let class = row.cells[2].trim();
        assert!(!class.is_empty() && class.chars().all(|c| c == '$'), "a price class: {row:?}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn model_footer_names_real_keys() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let menu = menu_at(&command(&mut front, "model", "").await, "models");
    let single: Vec<&str> = menu.keys.iter().map(|k| k.key.as_str()).filter(|k| k.chars().count() == 1).collect();
    assert!(single.is_empty(), "a letter is typed into the search, not a key: {single:?}");
    let footer = menu.footer.clone().unwrap_or_default();
    let tokens: Vec<&str> = footer.split(|c: char| !c.is_alphanumeric()).collect();
    assert!(!tokens.contains(&"s") && !tokens.contains(&"f"), "the footer names keys that do not exist: {footer}");
    let first = menu.rows.first().map(|r| r.key.clone()).expect("a row");
    let events = menu_action(&mut front, "models", Some(first.as_str()), "enter", None).await;
    assert!(menus_in(&events).iter().any(|m| m.menu == "models.scope"), "enter is accepted: {events:?}");
    finish(front, handle).await;
}

#[test]
fn every_choice_has_words() {
    let mut raw: Vec<String> = Vec::new();
    for key in Registry::shared().all().iter().filter(|k| !k.hidden && !k.path.contains('*')) {
        let ValueKind::Choice(options) = key.kind.0 else { continue };
        for option in options {
            let shown = value_text(key.path, &Value::String((*option).to_string()));
            if shown.contains('_') {
                raw.push(format!("{} = {option} shows {shown}", key.path));
            }
        }
    }
    assert!(raw.is_empty(), "choice values shown raw: {raw:?}");
}

#[tokio::test]
async fn custom_value_names_its_file() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let key = "context.compact_at";

    set(&env, key, "0.6", Target::Global);
    let menu = menu_at(&command(&mut front, "settings", key).await, "settings");
    let row = row_for(&menu, key);
    let control = row.control.as_ref().expect("a ratio with stops has a control");
    assert_eq!((control.kind, control.current, control.typed), (ControlKind::Slider, None, false), "{control:?}");
    assert_eq!(value_of(row), "60%");
    let help = help_of(row).replace('\\', "/");
    assert!(help.ends_with("config.toml"), "the help line ends with the file: {help}");
    assert!(help.contains("teff-home") || help.contains("~/.teff"), "the user file: {help}");

    set(&env, key, "0.7", Target::Project);
    let menu = menu_at(&command(&mut front, "settings", key).await, "settings");
    let row = row_for(&menu, key);
    assert_eq!(value_of(row), "70%");
    let help = help_of(row).replace('\\', "/");
    assert!(help.ends_with(".teff/config.toml"), "{help}");
    assert!(!help.contains("teff-home") && !help.contains("~/.teff"), "the file that wins is the project's: {help}");

    set(&env, "workflow.git.commit", "manual", Target::Global);
    let menu = menu_at(&command(&mut front, "settings", "workflow.git.commit").await, "settings");
    let row = row_for(&menu, "workflow.git.commit");
    assert!(row.control.as_ref().is_some_and(|c| c.current.is_some()), "a fixed choice has no custom value: {row:?}");
    assert!(!help_of(row).contains(".toml"), "{row:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn cache_lifetime_says_what_is_used() {
    let cases = [
        ("anthropic", "claude-haiku-4-5", "Anthropic takes 5 min or 1 hour: 1 hour in use"),
        ("openai", "gpt-4.1", "OpenAI sets its own cache lifetime"),
    ];
    for (provider, model, said) in cases {
        let env = Env::new();
        set(&env, "workflow.roles.default", &format!("[\"{provider}/{model}\"]"), Target::Global);
        set(&env, "cache.ttl", "36m", Target::Global);
        let (mut front, handle) =
            fake_session(&env, ScriptedProvider::new(vec![]), key_of(provider, model), vec![choice(provider, model, 200_000)]);
        start(&mut front).await;
        let menu = menu_at(&command(&mut front, "settings", "cache.ttl").await, "settings");
        let row = row_for(&menu, "cache.ttl");
        assert_eq!(value_of(row), "36 min", "{provider}: {row:?}");
        let help = help_of(row);
        assert!(help.starts_with(said), "{provider}: `{help}` starts with `{said}`");
        finish(front, handle).await;
    }
}

#[tokio::test]
async fn search_shows_the_value() {
    let env = Env::new();
    set(&env, "general.resize_settle_ms", "150", Target::Global);
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let key = "general.resize_settle_ms";
    let menu = menu_at(&command(&mut front, "settings", key).await, "settings");
    let row = row_for(&menu, key);
    assert!(!label_of(row).is_empty() && !label_of(row).contains('.'), "a plain label: {row:?}");
    assert_eq!(value_of(row), "150 ms");
    let control = row.control.as_ref().expect("a number with stops has a control");
    assert_eq!(control.kind, ControlKind::Slider);
    assert!(control.current.is_some(), "150 is a stop: {control:?}");
    let hint = row.hint.clone().unwrap_or_default().to_lowercase();
    let places: Vec<String> = GROUPS.iter().map(|g| g.name.to_lowercase()).chain(CATEGORIES.iter().map(|c| (*c).to_string())).collect();
    assert!(places.contains(&hint), "the group is the hint, not the key: `{hint}`");
    assert!(help_of(row).ends_with(key), "the key is in the help line: {row:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn settings_word_opens_its_place() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    let harness = command(&mut front, "settings", "harness").await;
    assert!(menus_in(&harness).iter().any(|m| m.menu == "harness"), "`harness` opens the Harness menu: {harness:?}");

    let rtk = menu_at(&command(&mut front, "settings", "rtk").await, "settings");
    assert!(!rtk.rows.is_empty(), "the word finds rows: {:?}", rtk.tabs);
    assert!(rtk.search.as_ref().is_some_and(|s| s.query.is_empty() || s.query == "rtk"), "a tab or a search: {:?}", rtk.search);

    let commit = menu_at(&command(&mut front, "settings", "commit").await, "settings");
    assert!(commit.search.as_ref().is_some_and(|s| s.query == "commit"), "two tabs hold it: a search: {:?}", commit.search);
    assert!(!commit.rows.is_empty());
    finish(front, handle).await;
}

/// A health check that prints its lines as the installed one does.
struct Doctor {
    spec: CommandSpec,
}

impl Command for Doctor {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            section(cx, "installation");
            say(cx, "ok    rtk  version 0.51.0 found");
            say(
                cx,
                &format!(
                    "warn  git  {}",
                    trouble::build("git is not set up", "this folder has no repository", "run git init in the project folder")
                ),
            );
            say(
                cx,
                &format!(
                    "fail  config  {}",
                    trouble::build("the config file cannot be read", "line 3 has a value of the wrong kind", "fix that line, or delete the file")
                ),
            );
        })
    }
}

#[tokio::test]
async fn health_rows_have_marks() {
    let env = Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |b| {
        let registry = b.get::<Commands>().expect("the registry is installed");
        registry.register(Arc::new(Doctor { spec: CommandSpec::new("doctor", "Check the installation and project", "/doctor") }));
    });
    start(&mut front).await;
    screens_on(&mut front).await;
    let menu = menu_at(&command(&mut front, "help", "health").await, "screen-doctor");
    let find = |name: &str| menu.rows.iter().find(|r| words_of(r).contains(name)).unwrap_or_else(|| panic!("no row for {name}: {:?}", menu.rows));
    let (ok, warn, fail) = (find("rtk"), find("git"), find("config"));
    assert_eq!((ok.mark, warn.mark, fail.mark), (RowMark::On, RowMark::Warn, RowMark::Fail), "{:?}", menu.rows);
    for (row, wrong, step) in [
        (warn, "this folder has no repository", "run git init in the project folder"),
        (fail, "line 3 has a value of the wrong kind", "fix that line, or delete the file"),
    ] {
        let words = words_of(row);
        assert!(words.contains(wrong) && words.contains(step), "what is wrong and the step that fixes it: {words}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn saved_in_words() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let said = findings(&save_setting(&mut front, "workflow.waves.enabled", "true").await);
    let want = "Split large plans is now on, for all projects, from the next session".to_string();
    assert!(said.contains(&want), "{said:?}");
    let said = findings(&save_setting(&mut front, "harness.cut", "false").await);
    let want = "Trim long output is now off, for all projects".to_string();
    assert!(said.contains(&want), "{said:?}");
    assert!(!said.iter().any(|l| l.contains("from the next session")), "a setting read at once has no later start: {said:?}");
    finish(front, handle).await;

    let env = Env::new();
    project_file(&env, "config.toml", "[harness]\ncut = true\n");
    project_file(&env, "workflow.toml", "version = 2\n\n[waves]\nenabled = false\n");
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let said = findings(&save_setting(&mut front, "harness.cut", "false").await);
    let want = "Trim long output is now off, for this project".to_string();
    assert!(said.contains(&want), "{said:?}");
    let said = findings(&save_setting(&mut front, "workflow.waves.enabled", "true").await);
    let want = "Split large plans is now on, for this project, from the next session".to_string();
    assert!(said.contains(&want), "{said:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn each_menu_has_its_search_words() {
    let env = full_env();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let mut menus = menus_of(&mut front, &OWN).await;
    menus.extend(menus_in(&command(&mut front, "help", "").await));
    menus.extend(menus_in(&command(&mut front, "help", "keys").await));
    let hint_of = |menu: &Menu| menu.search.as_ref().map(|s| s.hint.clone());
    for menu in &menus {
        let id = &menu.menu;
        if let Some(hint) = hint_of(menu) {
            assert!(hint.starts_with("Search ") && !hint.contains("type to"), "{id}: `{hint}`");
        }
    }
    let want = [("settings", "Search all settings"), ("models", "Search models"), ("screen-help", "Search commands")];
    for (id, hint) in want {
        let found: Vec<&Menu> = menus.iter().filter(|m| m.menu == id).collect();
        assert!(!found.is_empty(), "no menu {id}");
        for menu in found {
            assert_eq!(hint_of(menu).as_deref(), Some(hint), "{id}");
        }
    }
    finish(front, handle).await;
}
