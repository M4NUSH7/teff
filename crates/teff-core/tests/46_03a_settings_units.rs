//! 46-03a: the advanced settings view shows quantities in human units and picks a long choice with one keypress; files keep the raw values.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use commands_common::{Env, command, errors, finish, menu_action, menu_event, menu_rows, override_session, start};
use serde_json::json;
use teff_core::commands::settings_units::{human, parse};
use teff_core::protocol::{Event, FrontEnd, MenuRow};

/// A key stored in milliseconds, one in dollars, one from 0 to 1, and a choice of seven options.
const MS: &str = "hooks.timeout_ms";
const USD: &str = "workflow.budget.session_usd";
const RATIO: &str = "workflow.gate.pass";
const LONG: &str = "workflow.ci.provider";

/// The screen opened, then Enter on the long choice: the `config.pick` events.
async fn open_picker(front: &mut FrontEnd) -> Vec<Event> {
    start(front).await;
    command(front, "config", "").await;
    menu_action(front, "config", Some(LONG), "enter", None).await
}

fn row_of<'a>(event: &'a Event, key: &str) -> &'a MenuRow {
    let Event::Menu { rows, .. } = event else { panic!("not a menu: {event:?}") };
    rows.iter().find(|r| r.key == key).unwrap_or_else(|| panic!("no row {key}"))
}

#[test]
fn duration_cells() {
    assert_eq!(human(MS, &json!(1500)), "1.5 s");
    assert_eq!(human(MS, &json!(120_000)), "2 min");
    let short = human(MS, &json!(250));
    assert!(["0.3 s", "250 ms"].contains(&short.as_str()), "{short}");
    assert_eq!(human(MS, &json!(90_000)), "90 s");
}

#[test]
fn money_and_percent_cells() {
    assert_eq!(human(USD, &json!(5.0)), "$5.00");
    assert_eq!(human(RATIO, &json!(0.65)), "65%");
    assert_eq!(human("subagents.max", &json!(3)), "3", "any other value keeps its cell text");
}

#[test]
fn parse_accepts_human_and_raw() {
    assert_eq!(parse(MS, "1.5 s"), Ok(json!(1500)));
    assert_eq!(parse(MS, "1500"), Ok(json!(1500)));
    assert_eq!(parse(MS, "2 min"), Ok(json!(120_000)));
    assert_eq!(parse(USD, "$5"), Ok(json!(5.0)));
    assert_eq!(parse(USD, "5.0"), Ok(json!(5.0)));
    assert_eq!(parse(RATIO, "65%"), Ok(json!(0.65)));
    assert_eq!(parse(RATIO, "0.65"), Ok(json!(0.65)));
}

#[test]
fn parse_rejects_out_of_bound() {
    let err = parse(RATIO, "150%").unwrap_err();
    assert!(err.contains("0-1"), "{err}");
}

#[tokio::test]
async fn long_choice_opens_numbered_picker() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    let picker = open_picker(&mut front).await;
    let menu = menu_event(&picker, "config.pick").expect("a picker");
    let Event::Menu { rows, keys, .. } = menu else { unreachable!() };
    assert_eq!(rows.len(), 7, "seven options");
    let labels: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
    for number in ["1", "2", "3", "4", "5", "6", "7"] {
        assert!(labels.contains(&number), "no key {number}: {labels:?}");
    }
    assert!(!labels.contains(&"8"), "one key per row: {labels:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn picker_key_writes_at_once() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    let picker = open_picker(&mut front).await;
    let Some(Event::Menu { selected, .. }) = menu_event(&picker, "config.pick") else { panic!("a picker: {picker:?}") };
    let chose = menu_action(&mut front, "config.pick", selected.as_deref(), "3", None).await;
    assert!(errors(&chose).is_empty(), "{chose:?}");
    let file = std::fs::read_to_string(env.home().join("workflow.toml")).unwrap();
    assert!(file.contains("provider = \"gitlab-ci\""), "the third option is written: {file}");
    let screen = menu_event(&chose, "config").expect("back on the screen");
    let shown = menu_rows(screen).into_iter().find(|r| r.0 == LONG).expect("the row");
    assert_eq!(shown.1[1], "gitlab-ci", "the next event shows it");
    finish(front, handle).await;
}

#[tokio::test]
async fn short_choice_still_cycles() {
    let env = Env::new();
    let (mut front, handle, _) = override_session(&env);
    start(&mut front).await;
    let opened = command(&mut front, "config", "").await;
    let screen = menu_event(&opened, "config").expect("the screen");
    let three = row_of(screen, "workflow.checks.test_at_end").prompt.clone().expect("a cycle");
    assert_eq!(three.choices, ["affected", "full", "off"]);
    let six = row_of(screen, "workflow.repo.provider").prompt.clone().expect("six options still cycle");
    assert_eq!(six.choices.len(), 6);
    assert!(row_of(screen, LONG).prompt.is_none(), "seven options do not");
    finish(front, handle).await;
}

#[tokio::test]
async fn write_keeps_the_file_comments() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("workflow.toml"), "# workflow notes\n[ci]\n# which pipeline runs\nprovider = \"auto\"\n").unwrap();
    let (mut front, handle, _) = override_session(&env);
    let picker = open_picker(&mut front).await;
    let Some(Event::Menu { selected, .. }) = menu_event(&picker, "config.pick") else { panic!("a picker: {picker:?}") };
    let chose = menu_action(&mut front, "config.pick", selected.as_deref(), "2", None).await;
    assert!(errors(&chose).is_empty(), "{chose:?}");
    let file = std::fs::read_to_string(env.home().join("workflow.toml")).unwrap();
    assert!(file.contains("# workflow notes") && file.contains("# which pipeline runs"), "{file}");
    assert!(file.contains("provider = \"github-actions\""), "the raw stored value: {file}");
    finish(front, handle).await;
}
