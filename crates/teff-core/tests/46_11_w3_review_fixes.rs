//! 46-11: the confirmed findings of the 46-W3 review.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;
#[path = "suite/config_common/mod.rs"]
mod config_common;

use commands_common::{command, finish, menu_event, start};
use teff_core::protocol::Event;
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cache_clear_key_says_back_to_default() {
    let env = commands_common::Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;
    let events = command(&mut front, "cache", "").await;
    let Some(Event::Menu { keys, .. }) = menu_event(&events, "cache") else { panic!("no /cache menu: {events:?}") };
    let label = keys.iter().find(|k| k.key == "d").map(|k| k.label.as_str());
    assert_eq!(label, Some("back to default"));
    finish(front, handle).await;
}
