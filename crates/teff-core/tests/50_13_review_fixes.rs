//! The review fixes of the commands: the background row of `/help keys` and the period of the stats screen.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use commands_common::*;
use teff_core::protocol::{Event, FrontEnd, Op, StatsView};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with};

fn session(env: &Env) -> (FrontEnd, SessionHandle) {
    engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {})
}

fn texts(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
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

#[tokio::test]
async fn help_keys_shows_the_trailing_background_form() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    let events = command(&mut front, "help", "keys").await;
    let all = texts(&events).join("\n");
    assert!(all.contains("! ... &  run a shell command in the background, like ! npm run dev &"), "{all}");
    assert!(!all.contains("&npm run dev"), "the leading form is not offered: {all}");
    finish(front, handle).await;
}

#[tokio::test]
async fn period_from_the_session_tab_moves_to_the_project() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    front.ops.send(Op::Screens { on: true }).await.unwrap();
    let view = stats_views(&command(&mut front, "context", "").await).pop().expect("/context opens the stats view");
    assert_eq!(view.tab, 0, "the screen opens on the Session tab");
    let period = view.period.clone().expect("the period is a slider");
    let other = (period.current.unwrap_or(0) + 1) % period.stops.len();
    let value = period.stops[other].value.clone();
    let saved = menu_action(&mut front, &view.menu, None, "period", Some(value.as_str())).await;
    let again = stats_views(&saved).pop().expect("the view is sent again");
    assert_eq!(again.tab, 1, "a window needs the Project level, as the w key does: {saved:?}");
    assert_eq!(again.period.and_then(|p| p.current), Some(other), "{saved:?}");
    finish(front, handle).await;
}
