//! `x` in the skills screen toggles a skill: a hidden one is shown again.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;
#[path = "suite/skills_support.rs"]
mod skills_support;

use commands_common::*;
use skills_support::write_skill;
use teff_core::protocol::Event;
use teff_core::testing::ScriptedProvider;

const NAME: &str = "toggle-me";

/// The `on` cell of the skill's row in the last skills menu of `events`.
fn on_cell(events: &[Event]) -> String {
    let menu = events
        .iter()
        .rev()
        .find(|e| matches!(e, Event::Menu { menu, .. } if menu == "skills"))
        .unwrap_or_else(|| panic!("no skills menu in {events:?}"));
    let rows = menu_rows(menu);
    let (_, cells) = rows.iter().find(|(key, _)| key == NAME).unwrap_or_else(|| panic!("no row {NAME} in {rows:?}"));
    cells[3].clone()
}

#[tokio::test]
async fn x_on_a_hidden_skill_shows_it_again() {
    let env = Env::new();
    write_skill(&env.teff_home().skills(), NAME, NAME, "Rules for the toggle test.", "", "TOGGLE-BODY");
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let shown = on_cell(&command(&mut front, "skills", "").await);
    let hidden = on_cell(&menu_action(&mut front, "skills", Some(NAME), "x", None).await);
    assert_ne!(hidden, shown, "the first x hides the skill");
    let again = menu_action(&mut front, "skills", Some(NAME), "x", None).await;
    assert_eq!(on_cell(&again), shown, "a second x shows the skill again: {:?}", findings(&again));
    finish(front, handle).await;
}
