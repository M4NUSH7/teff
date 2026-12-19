//! The settings screen: controls and their stops, the groups, the search, the words, the scope and the model list.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use commands_common::*;
use serde_json::Value;
use teff_core::commands::controls::for_key;
use teff_core::commands::settings_groups::GROUPS;
use teff_core::commands::settings_units;
use teff_core::config::rules::{self, ValueKind};
use teff_core::config::schema::stops::apply_stops;
use teff_core::config::schema::{ConfigFile, Key, Registry, Tier, path_matches};
use teff_core::config::{self, Target};
use teff_core::models::Models;
use teff_core::protocol::{ControlKind, Event, FrontEnd, Menu, MenuRow, RowMark};
use teff_core::protocol::Role;
use teff_core::testing::ScriptedProvider;

fn visible() -> Vec<&'static Key> {
    Registry::shared().all().iter().filter(|k| !k.hidden).collect()
}

fn key_of(path: &str) -> &'static Key {
    Registry::shared().get(path).unwrap_or_else(|| panic!("no key {path} in the registry"))
}

fn strings(words: &[&str]) -> Vec<String> {
    words.iter().map(|w| (*w).to_string()).collect()
}

/// The text a default stands for in the stops of a choice or a switch.
fn default_text(key: &Key) -> Option<String> {
    match key.default.as_ref()? {
        toml::Value::String(s) => Some(s.clone()),
        toml::Value::Boolean(b) => Some(b.to_string()),
        other => Some(other.to_string()),
    }
}

fn position_of(values: &[String], wanted: Option<String>) -> Option<usize> {
    let wanted = wanted?;
    values.iter().position(|v| v.as_str() == wanted)
}

/// A stop or a default as a number; a duration key reads `30m` as milliseconds.
fn number(kind: ValueKind, text: &str) -> f64 {
    let parsed = match kind {
        ValueKind::DurationMs { .. } => rules::duration_ms(text).map(|n| n as f64).or_else(|| text.parse().ok()),
        _ => text.parse().ok(),
    };
    parsed.unwrap_or_else(|| panic!("{text} is not a number"))
}

fn default_number(key: &Key) -> Option<f64> {
    match key.default.as_ref()? {
        toml::Value::Integer(n) => Some(*n as f64),
        toml::Value::Float(f) => Some(*f),
        toml::Value::String(s) => Some(number(key.kind.0, s)),
        _ => None,
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

fn as_menu(event: &Event) -> Option<Menu> {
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

/// The last menu of `events` with this id.
fn menu_at(events: &[Event], id: &str) -> Option<Menu> {
    events.iter().rev().filter_map(as_menu).find(|m| m.menu == id)
}

fn first_menu(events: &[Event]) -> Menu {
    events.iter().find_map(as_menu).unwrap_or_else(|| panic!("no menu in {events:?}"))
}

fn words(run: &str) -> String {
    run.trim().trim_start_matches('/').to_lowercase()
}

fn row_of<'a>(menu: &'a Menu, key: &str) -> Option<&'a MenuRow> {
    menu.rows.iter().find(|r| r.key == key || r.hint.as_deref() == Some(key))
}

async fn open_settings(front: &mut FrontEnd, args: &str) -> Menu {
    let events = command(front, "settings", args).await;
    menu_at(&events, "settings").unwrap_or_else(|| panic!("/settings {args} opens the menu `settings`: {events:?}"))
}

async fn start_session(env: &Env) -> (FrontEnd, teff_core::session::SessionHandle) {
    let (mut front, handle) = session(env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    (front, handle)
}

fn set(env: &Env, key: &str, value: &str, target: Target) {
    config::set(&env.teff_home(), &env.project(), key, value, target).unwrap_or_else(|e| panic!("set {key}: {e}"));
}

fn file_name(key: &Key) -> &'static str {
    match key.file {
        ConfigFile::Config => "config.toml",
        ConfigFile::Workflow => "workflow.toml",
    }
}

/// What a row shows as text: its cells and the label of the stop in use.
fn shown(row: &MenuRow) -> Vec<String> {
    let mut out: Vec<String> = row.cells.iter().map(|c| c.trim().to_string()).collect();
    if let Some(control) = &row.control
        && let Some(stop) = control.current.and_then(|i| control.stops.get(i))
    {
        out.push(stop.label.clone());
    }
    out
}

fn text_of(events: &[Event]) -> String {
    format!("{events:?}")
}

#[test]
fn two_choices_are_a_toggle() {
    let mut seen = 0;
    for key in visible() {
        let values = match key.kind.0 {
            ValueKind::Bool => strings(&["true", "false"]),
            ValueKind::Choice(options) if options.len() == 2 => strings(options),
            _ => continue,
        };
        let labels = if key.kind.0 == ValueKind::Bool { strings(&["on", "off"]) } else { values.clone() };
        seen += 1;
        let control = for_key(key, None).unwrap_or_else(|| panic!("{} has no control", key.path));
        assert_eq!(control.kind, ControlKind::Toggle, "{}", key.path);
        let got: Vec<(&str, &str)> = control.stops.iter().map(|s| (s.value.as_str(), s.label.as_str())).collect();
        let want: Vec<(&str, &str)> = values.iter().map(String::as_str).zip(labels.iter().map(String::as_str)).collect();
        assert_eq!(got, want, "{}", key.path);
        assert_eq!(control.current, None, "{}: no value in use", key.path);
        assert_eq!(control.recommended, position_of(&values, default_text(key)), "{}: the default is recommended", key.path);
    }
    assert!(seen > 0, "the registry has switches");
}

#[test]
fn three_to_five_choices_are_a_slider() {
    let mut seen = 0;
    for key in visible() {
        let ValueKind::Choice(options) = key.kind.0 else { continue };
        if !(3..=5).contains(&options.len()) {
            continue;
        }
        seen += 1;
        let control = for_key(key, None).unwrap_or_else(|| panic!("{} has no control", key.path));
        assert_eq!(control.kind, ControlKind::Slider, "{}", key.path);
        let values: Vec<String> = control.stops.iter().map(|s| s.value.clone()).collect();
        let labels: Vec<String> = control.stops.iter().map(|s| s.label.clone()).collect();
        assert_eq!(values, strings(options), "{}: the words in registry order", key.path);
        assert_eq!(labels, strings(options), "{}", key.path);
        assert_eq!(control.recommended, position_of(&values, default_text(key)), "{}", key.path);
    }
    assert!(seen > 0, "the registry has such keys");
}

#[test]
fn more_than_five_choices_have_no_control() {
    let enforce = key_of("plan.enforce");
    assert!(for_key(enforce, None).is_some(), "a switch has a control");
    for path in ["workflow.ci.provider", "hooks.event", "workflow.repo.provider"] {
        let key = key_of(path);
        assert!(matches!(key.kind.0, ValueKind::Choice(options) if options.len() > 5), "{path}");
        assert!(for_key(key, None).is_none(), "{path} keeps the picker");
    }
    for key in visible() {
        if matches!(key.kind.0, ValueKind::Choice(options) if options.len() > 5) {
            assert!(for_key(key, None).is_none(), "{}", key.path);
        }
    }
}

/// The keys with a control and the stops it offers.
fn controlled() -> Vec<(&'static Key, Vec<String>)> {
    visible()
        .into_iter()
        .filter(|k| !k.path.contains('*'))
        .filter_map(|k| for_key(k, None).map(|c| (k, c.stops.into_iter().map(|s| s.value).collect())))
        .collect()
}

#[test]
fn every_stop_is_accepted_by_the_rules() {
    let all = controlled();
    assert!(!all.is_empty(), "keys have controls");
    for (key, values) in all {
        for text in values {
            let typed = serde_json::from_str::<Value>(&text).unwrap_or_else(|_| Value::String(text.clone()));
            let checked = rules::check(key.path, &typed)
                .or_else(|first| rules::check(key.path, &Value::String(text.clone())).map_err(|_| first));
            assert!(checked.is_ok(), "{} refuses its own stop {text}: {checked:?}", key.path);
        }
    }
}

#[test]
fn stops_hold_the_default_and_are_three_to_five() {
    for path in ["subagents.max", "context.compact_at", "workflow.budget.session_usd", "general.resize_settle_ms"] {
        assert!(!key_of(path).stops.is_empty(), "{path} has stops");
    }
    for key in Registry::shared().all() {
        if key.stops.is_empty() {
            continue;
        }
        assert!(!key.path.contains('*') && !key.template, "{}: the rule leaves this key out", key.path);
        if key.path == "cache.ttl" {
            assert_eq!(key.stops, ["5m", "1h"], "a lifetime has no default: each agent type has its own");
            continue;
        }
        assert!((3..=5).contains(&key.stops.len()), "{}: {:?}", key.path, key.stops);
        let kind = key.kind.0;
        let numbers: Vec<f64> = key.stops.iter().map(|s| number(kind, s)).collect();
        assert!(numbers.windows(2).all(|w| w[0] < w[1]), "{}: ascending {:?}", key.path, key.stops);
        let default = default_number(key).unwrap_or_else(|| panic!("{} has stops and no default", key.path));
        assert!(numbers.iter().any(|n| close(*n, default)), "{}: the default {default} is a stop {:?}", key.path, key.stops);
        let control = for_key(key, None).unwrap_or_else(|| panic!("{} has stops and no control", key.path));
        assert_eq!(control.kind, ControlKind::Slider, "{}", key.path);
        assert!(!control.typed, "{}: a number with stops is not typed on the screen", key.path);
        assert_eq!(control.recommended, numbers.iter().position(|n| close(*n, default)), "{}", key.path);
        for stop in &control.stops {
            let value = settings_units::parse(key.path, &stop.value).unwrap_or_else(|e| panic!("{}: {e}", key.path));
            assert_eq!(stop.label, settings_units::human(key.path, &value), "{}: the label of {}", key.path, stop.value);
        }
    }
}

fn stops_of(key: Key) -> Vec<f64> {
    let kind = key.kind.0;
    let keys = apply_stops(vec![key]);
    keys[0].stops.iter().map(|s| number(kind, s)).collect()
}

fn assert_numbers(got: &[f64], want: &[f64], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: {got:?}");
    for (g, w) in got.iter().zip(want) {
        assert!(close(*g, *w), "{what}: {got:?} is not {want:?}");
    }
}

#[test]
fn ratio_rule_and_multiple_rule() {
    let ratio = Key::config("x.ratio", ValueKind::Float { min: 0.0, max: 1.0 }, "a share").d_float(0.65);
    assert_numbers(&stops_of(ratio), &[0.45, 0.55, 0.65, 0.75, 0.85], "a ratio");
    let multiple = Key::config("x.multi", ValueKind::Int { min: 0, max: 2000 }, "a count").d_int(400);
    assert_numbers(&stops_of(multiple), &[100.0, 200.0, 400.0, 800.0, 1600.0], "a multiple");
}

#[test]
fn zero_default_rule() {
    let zero = Key::config("x.zero", ValueKind::Int { min: 0, max: 1000 }, "a count").d_int(0);
    assert_numbers(&stops_of(zero), &[0.0, 1.0, 2.0, 5.0], "a zero default");
}

#[test]
fn hand_stops_are_checked() {
    let hand: [(&str, &[f64]); 3] = [
        ("subagents.max", &[1.0, 2.0, 3.0, 5.0, 8.0]),
        ("workflow.budget.session_usd", &[1.0, 5.0, 10.0, 25.0, 50.0]),
        ("general.resize_settle_ms", &[0.0, 150.0, 400.0, 1000.0]),
    ];
    for (path, want) in hand {
        let key = key_of(path);
        let got: Vec<f64> = key.stops.iter().map(|s| number(key.kind.0, s)).collect();
        assert_numbers(&got, want, path);
        let default = default_number(key).expect("a default");
        assert!(got.iter().any(|n| close(*n, default)), "{path}: the default is a stop");
        match key.kind.0 {
            ValueKind::Int { min, max } => assert!(got.iter().all(|n| *n >= min as f64 && *n <= max as f64), "{path}"),
            ValueKind::Float { min, max } => assert!(got.iter().all(|n| *n >= min && *n <= max), "{path}"),
            other => panic!("{path}: {other:?}"),
        }
    }
}

#[test]
fn value_outside_the_stops_is_custom() {
    let key = key_of("subagents.max");
    let custom = for_key(key, Some(&toml::Value::Integer(4))).expect("a slider");
    assert_eq!(custom.current, None, "4 is not a stop");
    let three = custom.stops.iter().position(|s| s.value == "3").expect("3 is a stop");
    assert_eq!(custom.recommended, Some(three), "the shipped default is recommended");
    assert!(!custom.typed, "a value outside the stops is read from the file, not typed");
    let five = for_key(key, Some(&toml::Value::Integer(5))).expect("a slider");
    assert_eq!(five.current, five.stops.iter().position(|s| s.value == "5"), "5 is a stop");
    assert!(five.current.is_some());
}

#[tokio::test]
async fn file_tier_number_is_written_with_comments_kept() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    let file = env.home().join("config.toml");
    std::fs::write(&file, "# before the number\n[general]\nresize_settle_ms = 400\n# after the number\n").unwrap();
    let (mut front, handle) = start_session(&env).await;
    let menu = open_settings(&mut front, "general.resize_settle_ms").await;
    let row = row_of(&menu, "general.resize_settle_ms").unwrap_or_else(|| panic!("a row for the key: {:?}", menu.rows));
    let control = row.control.clone().expect("a number with stops is a slider");
    assert!(control.stops.iter().any(|s| s.value == "150"), "{control:?}");
    let events = menu_action(&mut front, "settings", Some(row.key.as_str()), &control.key, Some("150")).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("resize_settle_ms = 150"), "{text}");
    assert!(text.contains("# before the number") && text.contains("# after the number"), "the comments stay: {text}");
    finish(front, handle).await;
}

/// Opens the key's row, presses Enter on it and returns the menu and all the text the press printed.
async fn enter_on(front: &mut FrontEnd, key: &str) -> (Menu, String) {
    let menu = open_settings(front, key).await;
    let row = row_of(&menu, key).unwrap_or_else(|| panic!("a row for {key}: {:?}", menu.rows));
    assert!(row.control.is_none(), "{key}: only the files hold it, so no control");
    let events = menu_action(front, "settings", Some(row.key.as_str()), "enter", None).await;
    (menu.clone(), text_of(&events))
}

#[tokio::test]
async fn file_tier_text_still_names_the_file() {
    let text_key = |k: &&Key| k.tier == Some(Tier::File) && k.kind.0 == ValueKind::Text && !k.path.contains('*');
    let key = visible()
        .into_iter()
        .filter(text_key)
        .find(|k| !k.path.starts_with("hooks.") && !k.path.starts_with("workflow.stage."))
        .or_else(|| visible().into_iter().find(text_key))
        .expect("a text key of the file tier");
    let env = Env::new();
    let (mut front, handle) = start_session(&env).await;
    let (_, text) = enter_on(&mut front, key.path).await;
    let message = format!("{} is set in {} as {}", key.path, file_name(key), key.file_path());
    assert!(text.contains(&message), "{message}: {text}");
    assert!(text.contains(&format!("teff config {} <value>", key.path)), "{text}");
    finish(front, handle).await;
}

#[tokio::test]
async fn workflow_version_is_not_editable() {
    let env = Env::new();
    let (mut front, handle) = start_session(&env).await;
    let (menu, text) = enter_on(&mut front, "workflow.version").await;
    let row = row_of(&menu, "workflow.version").expect("a row");
    assert!(row.prompt.is_none(), "{row:?}");
    assert!(text.contains("workflow.version is set in workflow.toml as version"), "{text}");
    finish(front, handle).await;
}

#[tokio::test]
async fn model_rows_are_grouped_by_provider() {
    let env = Env::new();
    let (mut front, handle, _models) = override_session(&env);
    start(&mut front).await;
    let events = command(&mut front, "model", "").await;
    let menu = first_menu(&events);
    assert!(!menu.rows.is_empty(), "{events:?}");
    let mut groups: Vec<String> = Vec::new();
    for row in &menu.rows {
        let group = row.group.clone().unwrap_or_else(|| panic!("a row with no provider: {row:?}"));
        if groups.last() != Some(&group) {
            groups.push(group);
        }
    }
    assert_eq!(groups.len(), 2, "each provider is one block: {groups:?}");
    assert!(groups.contains(&"other".to_string()) && groups.contains(&"scripted".to_string()), "{groups:?}");
    let marked: Vec<&MenuRow> = menu.rows.iter().filter(|r| r.mark == RowMark::On).collect();
    assert_eq!(marked.len(), 1, "one model is in use: {:?}", menu.rows);
    assert!(marked[0].key.contains("scripted-1") || marked[0].cells.iter().any(|c| c.contains("scripted-1")), "{:?}", marked[0]);
    let words = |r: &MenuRow| format!("{} | {}", r.cells.join(" | "), r.hint.clone().unwrap_or_default());
    for row in &menu.rows {
        assert!(row.cells.len() >= 2 || row.hint.as_deref().is_some_and(|h| !h.trim().is_empty()), "the window and the price class are shown: {row:?}");
    }
    let paid = menu.rows.iter().find(|r| r.group.as_deref() == Some("scripted")).expect("a scripted row");
    assert!(words(paid).contains('$'), "the price class of a paid model: {paid:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn inline_prompts_are_unchanged() {
    let env = Env::new();
    let (mut front, handle) = start_session(&env).await;
    let bool_menu = open_settings(&mut front, "plan.enforce").await;
    let row = row_of(&bool_menu, "plan.enforce").expect("a row for plan.enforce");
    let prompt = row.prompt.clone().expect("a switch edits inline");
    assert_eq!(prompt.choices, ["true", "false"]);

    let two = open_settings(&mut front, "general.output_style").await;
    let row = row_of(&two, "general.output_style").expect("a row for general.output_style");
    assert_eq!(row.prompt.clone().expect("a choice edits inline").choices, ["efficient", "descriptive"]);

    let six = open_settings(&mut front, "workflow.repo.provider").await;
    let row = row_of(&six, "workflow.repo.provider").expect("a row for workflow.repo.provider");
    let ValueKind::Choice(options) = key_of("workflow.repo.provider").kind.0 else { panic!("a choice") };
    assert_eq!(row.prompt.clone().expect("six choices edit inline").choices, strings(options));
    finish(front, handle).await;
}

const ESSENTIALS: [&str; 10] = [
    "Lead model", "Worker model", "Effort", "Model mix", "Process", "Commit", "Run budget", "Memory", "Decisions",
    "Output style",
];

#[tokio::test]
async fn settings_open_on_essentials() {
    let env = Env::new();
    let (mut front, handle) = start_session(&env).await;
    let menu = open_settings(&mut front, "").await;
    let names: Vec<&str> = menu.tabs.iter().map(|t| t.label.as_str()).collect();
    assert_eq!(names, ["Essentials", "Models", "Work", "Git", "Context", "Screen", "Changed"]);
    for tab in &menu.tabs {
        assert_eq!(words(&tab.run), format!("settings {}", tab.label.to_lowercase()), "{tab:?}");
    }
    assert_eq!(menu.tab, 0);
    let rows: Vec<&str> = menu.rows.iter().map(|r| r.cells.first().map_or("", |c| c.trim())).collect();
    assert_eq!(rows.get(..ESSENTIALS.len()), Some(ESSENTIALS.as_slice()), "the essentials rows come first with their plain names");
    assert!(rows.len() > ESSENTIALS.len(), "the settings list holds every row for the screen to rank: {rows:?}");
    finish(front, handle).await;
}

type Rows = &'static [(&'static str, &'static str)];

const EXPECTED: [(&str, Rows); 6] = [
    (
        "Essentials",
        &[
            ("Lead model", "workflow.roles.default"),
            ("Worker model", "workflow.roles.worker"),
            ("Effort", "workflow.effort.*"),
            ("Model mix", "workflow.profile"),
            ("Process", "workflow.preset"),
            ("Commit", "workflow.git.commit"),
            ("Run budget", "workflow.budget.session_usd"),
            ("Memory", "memory.mode"),
            ("Decisions", "judge.mode"),
            ("Output style", "general.output_style"),
        ],
    ),
    (
        "Models",
        &[
            ("Lead model", "workflow.roles.default"),
            ("Worker model", "workflow.roles.worker"),
            ("Planner model", "workflow.roles.orchestrator"),
            ("Writer model", "workflow.roles.implementor"),
            ("Reviewer model", "workflow.roles.reviewer"),
            ("Helper model", "workflow.roles.utility"),
            ("Effort", "workflow.effort.*"),
            ("Model mix", "workflow.profile"),
            ("Subagents at once", "subagents.max"),
            ("Decisions", "judge.mode"),
        ],
    ),
    (
        "Work",
        &[
            ("Process", "workflow.preset"),
            ("Plan before changing", "plan.enforce"),
            ("Split large plans", "workflow.waves.enabled"),
            ("Reviews", "workflow.review.when"),
            ("Review with another model", "workflow.review.independent_model"),
            ("Security scan", "workflow.checks.security.enabled"),
            ("Tests at the end", "workflow.checks.test_at_end"),
            ("Test command", "workflow.checks.test"),
            ("Lint command", "workflow.checks.lint"),
            ("Type check command", "workflow.checks.typecheck"),
        ],
    ),
    (
        "Git",
        &[
            ("Let teff use git", "workflow.git.enabled"),
            ("Commit", "workflow.git.commit"),
            ("Push", "workflow.git.push"),
            ("Base branch", "workflow.git.base"),
            ("Branches", "workflow.git.mode"),
            ("Unsaved changes", "workflow.git.dirty_tree"),
            ("Merge finished work", "workflow.git.ship"),
        ],
    ),
    (
        "Context",
        &[
            ("Memory", "memory.mode"),
            ("Notes added per turn", "context.memory_budget"),
            ("Save notes at the end", "memory.compile.session_end"),
            ("Compact the context at", "context.compact_at"),
            ("Prompt cache", "cache.enabled"),
            ("Keep the cache for", "cache.ttl"),
            ("Shorten shell output", "harness.rtk"),
            ("Trim long output", "harness.cut"),
        ],
    ),
    (
        "Screen",
        &[
            ("Output style", "general.output_style"),
            ("Screen", "general.screen"),
            ("Clear on start", "general.clear_on_start"),
        ],
    ),
];

#[test]
fn every_group_key_is_in_the_registry() {
    assert_eq!(GROUPS.len(), 6, "six groups");
    let updates = GROUPS.iter().flat_map(|g| g.rows).filter(|r| r.name == "Keep RTK current" && r.key == "harness.rtk_update").count();
    assert_eq!(updates, 1, "`Keep RTK current` joins one group");
    for (group, (name, rows)) in GROUPS.iter().zip(EXPECTED) {
        assert_eq!(group.name, name);
        let got: Vec<(&str, &str)> = group.rows.iter().filter(|r| r.key != "harness.rtk_update").map(|r| (r.name, r.key)).collect();
        assert_eq!(got, rows, "{name}: the rows, in order");
        let mut seen: Vec<&str> = Vec::new();
        for row in group.rows {
            assert!(!seen.contains(&row.key), "{name}: {} is listed twice", row.key);
            seen.push(row.key);
            let keys: Vec<&Key> = if row.key.contains('*') {
                Registry::shared().all().iter().filter(|k| path_matches(row.key, k.path)).collect()
            } else {
                Registry::shared().get(row.key).into_iter().collect()
            };
            assert!(!keys.is_empty(), "{name}: {} is not in the registry", row.key);
            assert!(keys.iter().all(|k| !k.hidden), "{name}: {} is hidden", row.key);
        }
    }
}

/// The keys the config files hold alone: `workflow.version`, the update check that does nothing yet, the stages, the hooks, the effort keys and the text keys of the file tier.
fn file_only(key: &Key) -> bool {
    key.path == "workflow.version"
        || key.path == "general.update_check"
        || path_matches("workflow.stage.*", key.path)
        || key.path.starts_with("hooks.")
        || key.path.starts_with("workflow.effort.")
        || (key.tier == Some(Tier::File) && matches!(key.kind.0, ValueKind::Text | ValueKind::Model | ValueKind::ModelList))
}

#[tokio::test]
async fn search_finds_every_other_setting() {
    assert_eq!(GROUPS.len(), 6, "six groups");
    let grouped: Vec<&str> = GROUPS.iter().flat_map(|g| g.rows.iter().map(|r| r.key)).collect();
    let others: Vec<&Key> =
        visible().into_iter().filter(|k| !k.path.contains('*') && !grouped.contains(&k.path) && !file_only(k)).collect();
    assert!(!others.is_empty());
    let env = Env::new();
    let (mut front, handle) = start_session(&env).await;
    let mut missing: Vec<&str> = Vec::new();
    for key in others {
        let events = command(&mut front, "settings", key.path).await;
        match menu_at(&events, "settings") {
            Some(menu) if row_of(&menu, key.path).is_some() => {}
            _ => missing.push(key.path),
        }
    }
    assert!(missing.is_empty(), "a search for these keys finds no row: {missing:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn file_only_keys_name_the_file() {
    let env = Env::new();
    let (mut front, handle) = start_session(&env).await;
    for (path, message) in [
        ("hooks.event", "hooks.event is set in config.toml as hooks.event"),
        ("workflow.version", "workflow.version is set in workflow.toml as version"),
    ] {
        let (_, text) = enter_on(&mut front, path).await;
        assert!(text.contains(message), "{message}: {text}");
        assert!(text.contains(&format!("teff config {path} <value>")), "{text}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn changed_lists_what_differs() {
    let env = Env::new();
    let (mut front, handle) = start_session(&env).await;
    let none = command(&mut front, "settings", "changed").await;
    let menu = menu_at(&none, "settings").expect("/settings changed opens the menu");
    assert_eq!(menu.tabs.get(menu.tab).map(|t| t.label.as_str()), Some("Changed"));
    assert!(menu.rows.is_empty(), "{:?}", menu.rows);
    assert!(text_of(&none).contains("Nothing differs from the defaults"), "{none:?}");

    set(&env, "subagents.max", "5", Target::Global);
    set(&env, "context.compact_at", "0.5", Target::Global);
    set(&env, "workflow.effort.worker", "high", Target::Global);
    let menu = open_settings(&mut front, "changed").await;
    assert_eq!(menu.rows.len(), 3, "two keys and one effort row: {:?}", menu.rows);
    assert!(menu.rows.iter().all(|r| r.changed), "{:?}", menu.rows);
    let efforts = menu.rows.iter().filter(|r| r.cells.first().is_some_and(|c| c.trim() == "Effort")).count();
    assert_eq!(efforts, 1, "effort is one row: {:?}", menu.rows);
    finish(front, handle).await;
}

#[tokio::test]
async fn words_replace_raw_values() {
    let env = Env::new();
    let (mut front, handle) = start_session(&env).await;
    let check = |menu: &Menu, key: &str, word: &str| {
        let row = row_of(menu, key).unwrap_or_else(|| panic!("a row for {key}: {:?}", menu.rows));
        assert!(shown(row).iter().any(|c| c == word), "{key} shows `{word}`: {:?}", shown(row));
    };
    let menu = open_settings(&mut front, "workflow.git.commit").await;
    check(&menu, "workflow.git.commit", "each task");
    let menu = open_settings(&mut front, "workflow.git.ship").await;
    check(&menu, "workflow.git.ship", "merge commit");
    assert!(shown(row_of(&menu, "workflow.git.ship").unwrap()).iter().all(|c| c != "merge-no-ff"), "the raw word is not shown");
    let menu = open_settings(&mut front, "plan.enforce").await;
    check(&menu, "plan.enforce", "on");

    set(&env, "workflow.git.commit", "per_plan", Target::Global);
    let menu = open_settings(&mut front, "workflow.git.commit").await;
    check(&menu, "workflow.git.commit", "each plan");
    set(&env, "workflow.git.commit", "manual", Target::Global);
    let menu = open_settings(&mut front, "workflow.git.commit").await;
    check(&menu, "workflow.git.commit", "never");
    set(&env, "plan.enforce", "false", Target::Global);
    let menu = open_settings(&mut front, "plan.enforce").await;
    check(&menu, "plan.enforce", "off");
    set(&env, "general.resize_settle_ms", "1500", Target::Global);
    let menu = open_settings(&mut front, "general.resize_settle_ms").await;
    check(&menu, "general.resize_settle_ms", "1.5 s");
    finish(front, handle).await;
}

fn scope_label(menu: &Menu) -> String {
    menu.keys.iter().find(|k| k.key == "ctrl+g").map(|k| k.label.clone()).unwrap_or_default()
}

#[tokio::test]
async fn scope_key_switches_the_target() {
    let env = Env::new();
    let (mut front, handle) = start_session(&env).await;
    let menu = open_settings(&mut front, "context.compact_at").await;
    assert_eq!(scope_label(&menu), "saved for you");
    let row = row_of(&menu, "context.compact_at").expect("a row for the key");
    let key = row.key.clone();
    let control = row.control.clone().expect("a ratio with stops is a slider");

    let events = menu_action(&mut front, "settings", Some(key.as_str()), "ctrl+g", None).await;
    let flipped = menu_at(&events, "settings").expect("the screen is drawn again");
    assert_eq!(scope_label(&flipped), "saved for this project");

    let other = control
        .stops
        .iter()
        .enumerate()
        .find(|(i, _)| Some(*i) != control.current && Some(*i) != control.recommended)
        .map(|(_, s)| s.value.clone())
        .expect("a stop that is not the default");
    let events = menu_action(&mut front, "settings", Some(key.as_str()), &control.key, Some(other.as_str())).await;
    assert!(errors(&events).is_empty(), "{events:?}");
    let project_file = env.project().root.join(".teff").join("config.toml");
    let written = std::fs::read_to_string(&project_file).unwrap_or_default();
    assert!(written.contains("compact_at"), "the project file holds it: {written}");
    let global = std::fs::read_to_string(env.home().join("config.toml")).unwrap_or_default();
    assert!(!global.contains("compact_at"), "the user file does not: {global}");

    let events = menu_action(&mut front, "settings", Some(key.as_str()), "ctrl+g", None).await;
    let back = menu_at(&events, "settings").expect("the screen is drawn again");
    assert_eq!(scope_label(&back), "saved for you");
    finish(front, handle).await;
}

#[tokio::test]
async fn model_tabs_open_the_role() {
    let env = Env::new();
    set(&env, "workflow.roles.default", "[\"scripted/scripted-1\"]", Target::Global);
    set(&env, "workflow.roles.worker", "[\"other/free-model:free\"]", Target::Global);
    let (mut front, handle, models) = override_session(&env);
    models.set_override(Role::Worker, Some(free_key())).unwrap();
    start(&mut front).await;

    let lead = first_menu(&command(&mut front, "model", "").await);
    let labels: Vec<&str> = lead.tabs.iter().map(|t| t.label.as_str()).collect();
    assert_eq!(labels, ["Lead", "Worker", "Planner", "Writer", "Reviewer", "Helper"]);
    let runs: Vec<String> = lead.tabs.iter().map(|t| words(&t.run)).collect();
    assert_eq!(
        runs,
        ["model main", "model worker", "model orchestrator", "model implementor", "model reviewer", "model utility"]
    );
    assert_eq!(lead.tab, 0);
    let in_use = |menu: &Menu, model: &str| -> MenuRow {
        let marked: Vec<&MenuRow> = menu.rows.iter().filter(|r| r.mark == RowMark::On).collect();
        assert_eq!(marked.len(), 1, "one model is in use: {:?}", menu.rows);
        assert!(marked[0].key.contains(model) || marked[0].cells.iter().any(|c| c.contains(model)), "{:?}", marked[0]);
        marked[0].clone()
    };
    let row = in_use(&lead, "scripted-1");
    assert_eq!(lead.selected.as_deref(), Some(row.key.as_str()), "the list opens on the model in use");

    let worker = first_menu(&command(&mut front, "model", "worker").await);
    assert_eq!(worker.tab, 1);
    let row = in_use(&worker, "free-model");
    assert_eq!(worker.selected.as_deref(), Some(row.key.as_str()), "the worker's list opens on its model");
    finish(front, handle).await;
}
