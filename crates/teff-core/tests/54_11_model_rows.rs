//! Frozen tests of the one model row: name, input price and output price, the same in both pickers (54-11).

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::sync::Arc;

use commands_common::*;
use teff_core::commands::MODEL_COLUMNS;
use teff_core::models::{ModelChoice, Models, PickError, Picked};
use teff_core::protocol::{Event, FrontEnd, MenuRow, Role};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with};
use teff_provider::fallback::ModelKey;
use teff_provider::{Price, ProviderError, Usage};

const LONG: &str = "a-very-long-model-name-that-does-not-fit-any-narrow-terminal";

struct Priced {
    inner: StaticModels,
}

impl Models for Priced {
    fn pick(&self, role: Role) -> Result<Picked, PickError> {
        self.inner.pick(role)
    }

    fn report(&self, key: &ModelKey, err: &ProviderError) {
        self.inner.report(key, err);
    }

    fn price(&self, key: &ModelKey, usage: &Usage) -> Option<f64> {
        self.inner.price(key, usage)
    }

    fn current(&self, role: Role) -> Option<ModelKey> {
        (role == Role::Orchestrator).then(StaticModels::key)
    }

    fn choices(&self) -> Vec<ModelChoice> {
        let price = |input, output| Some(Price { input, output, cache_read: None, cache_write: None });
        let cached = Some(Price { input: 3.0, output: 15.0, cache_read: Some(0.3), cache_write: Some(3.75) });
        let one = |provider: &str, model: &str, price| ModelChoice {
            image_input: false,
            key: ModelKey { provider: provider.into(), model: model.into() },
            variant: None,
            context: 200_000,
            tools: true,
            reasoning: false,
            price,
            has_key: true,
        };
        vec![
            one("acme", "cheap", price(0.075, 0.3)),
            one("acme", "gratis", price(0.0, 0.0)),
            one("acme", "unpriced", None),
            one("acme", LONG, price(0.075, 0.3)),
            ModelChoice { key: StaticModels::key(), ..one("scripted", "scripted-1", cached) },
        ]
    }
}

fn session(env: &Env) -> (FrontEnd, SessionHandle) {
    let models = Arc::new(Priced { inner: StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))) });
    engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    })
}

fn menu_parts<'a>(events: &'a [Event], id: &str) -> (&'a [String], &'a [MenuRow]) {
    match menu_event(events, id) {
        Some(Event::Menu { columns, rows, .. }) => (columns.as_slice(), rows.as_slice()),
        _ => panic!("no menu {id}: {events:?}"),
    }
}

fn row_of<'a>(rows: &'a [MenuRow], key: &str) -> &'a MenuRow {
    rows.iter().find(|r| r.key == key).unwrap_or_else(|| panic!("no row {key}: {rows:?}"))
}

async fn model_list(front: &mut FrontEnd) -> Vec<Event> {
    command(front, "model", "").await
}

async fn settings_picker(front: &mut FrontEnd) -> Vec<Event> {
    let opened = open_setting(front, "workflow.roles.default").await;
    let menu = menu_event(&opened, SETTINGS_MENU).unwrap_or_else(|| panic!("no settings screen: {opened:?}"));
    let key = setting_row(menu, "workflow.roles.default").key.clone();
    menu_action(front, SETTINGS_MENU, Some(&key), "enter", None).await
}

#[tokio::test]
async fn a_row_is_name_and_two_prices() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    let events = model_list(&mut front).await;
    let (_, rows) = menu_parts(&events, "models");
    let row = row_of(rows, "scripted/scripted-1");
    assert_eq!(row.cells, ["scripted-1", "$3.00", "$15.00"]);
    for row in rows {
        assert_eq!(row.cells.len(), 3, "{row:?}");
        assert!(row.cells.iter().all(|c| c != "200k" && !c.starts_with("$$")), "{row:?}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn price_formats() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    let events = model_list(&mut front).await;
    let (_, rows) = menu_parts(&events, "models");
    assert_eq!(row_of(rows, "acme/cheap").cells[1..], ["$0.075", "$0.30"]);
    assert_eq!(row_of(rows, "acme/gratis").cells[1..], ["free", "free"]);
    assert_eq!(row_of(rows, "acme/unpriced").cells[1..], ["", ""]);
    assert!(rows.iter().flat_map(|r| &r.cells).all(|c| c != "-"), "{rows:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn both_pickers_share_rows() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    let list = model_list(&mut front).await;
    let picker = settings_picker(&mut front).await;
    let (list_columns, list_rows) = menu_parts(&list, "models");
    let (picker_columns, picker_rows) = menu_parts(&picker, "config.pick");
    assert_eq!(list_columns, MODEL_COLUMNS);
    assert_eq!(picker_columns, MODEL_COLUMNS);
    for key in ["acme/cheap", "acme/gratis", "acme/unpriced", "scripted/scripted-1"] {
        let (a, b) = (row_of(list_rows, key), row_of(picker_rows, key));
        assert_eq!(a.cells, b.cells, "{key}");
        assert_eq!(a.group, b.group, "{key}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn the_reading_box_has_the_rest() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    let events = model_list(&mut front).await;
    let (_, rows) = menu_parts(&events, "models");
    let hint = row_of(rows, "scripted/scripted-1").hint.clone().unwrap_or_default();
    for part in ["200k", "scripted", "$0.30", "$3.75"] {
        assert!(hint.contains(part), "{part}: {hint}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn columns_never_move() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    let events = model_list(&mut front).await;
    let (columns, rows) = menu_parts(&events, "models");
    assert_eq!(columns, MODEL_COLUMNS);
    let (long, short) = (row_of(rows, &format!("acme/{LONG}")), row_of(rows, "acme/cheap"));
    assert_eq!(long.cells[0], LONG, "the name is cut by the screen, not here");
    assert_eq!(long.cells[1..], short.cells[1..]);
    finish(front, handle).await;
}

#[tokio::test]
async fn the_screen_ranks_the_models() {
    let env = Env::new();
    let (mut front, handle) = session(&env);
    start(&mut front).await;
    let events = model_list(&mut front).await;
    let Some(Event::Menu { search, rows, .. }) = menu_event(&events, "models") else { panic!("no list: {events:?}") };
    assert!(search.is_none(), "{search:?}");
    assert_eq!(rows.len(), 5, "{rows:?}");
    finish(front, handle).await;
}
