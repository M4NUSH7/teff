//! Frozen scene of the model list as drawn: two price heads, prices that never move and the layout rules (54-11).

use std::sync::Arc;
use std::time::Duration;

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use teff_core::models::{ModelChoice, Models, PickError, Picked};
use teff_core::protocol::{Event, Op, Role};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, StaticModels, engine_with};
use teff_provider::fallback::ModelKey;
use teff_provider::{Price, ProviderError, Usage};

use super::rules::{Shot, Violation, rule_1, rule_2, rule_3, rule_4, rule_7};
use crate::tui::menu::MenuState;
use crate::tui::select::{self, SelectState};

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

    fn choices(&self) -> Vec<ModelChoice> {
        let names = [LONG, "m1", "m2", "m3", "m4", "m5", "m6"];
        names
            .iter()
            .map(|name| ModelChoice {
                image_input: false,
                key: ModelKey { provider: "acme".into(), model: (*name).into() },
                variant: None,
                context: 200_000,
                tools: true,
                reasoning: false,
                price: Some(Price { input: 3.0, output: 15.0, cache_read: None, cache_write: None }),
                has_key: true,
            })
            .collect()
    }
}

/// The menu `/model` opens in a real session.
async fn model_menu() -> MenuState {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let models = Arc::new(Priced { inner: StaticModels::new(Arc::new(ScriptedProvider::new(vec![]))) });
    let (mut front, handle) = engine_with(&root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        b.models(models);
    });
    front.ops.send(Op::SlashCommand { name: "model".into(), args: String::new() }).await.unwrap();
    let menu = loop {
        let event = tokio::time::timeout(Duration::from_secs(20), front.events.recv()).await.expect("a menu in time").expect("an event");
        if matches!(&event, Event::Menu { menu, .. } if menu == "models") {
            break MenuState::from_event(&event).expect("an Event::Menu gives a menu");
        }
    };
    drop(front);
    drop(handle);
    menu
}

fn draw(menu: &MenuState, w: u16, h: u16) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| select::draw(f, Rect::new(0, 0, w, h), menu, &SelectState::default())).unwrap();
    terminal.backend().buffer().clone()
}

fn rows_of(buf: &Buffer) -> Vec<String> {
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>().trim_end().to_owned())
        .collect()
}

#[tokio::test]
async fn model_list_scene() {
    let menu = model_menu().await;
    for (w, h) in [(60, 15), (80, 24), (120, 36)] {
        let buf = draw(&menu, w, h);
        let rows = rows_of(&buf);
        let head = rows.iter().find(|r| r.contains("in / 1M") && r.contains("out / 1M"));
        let head = head.unwrap_or_else(|| panic!("the price heads at {w}x{h}: {rows:#?}"));
        assert_eq!(rows.iter().filter(|r| r.contains("out / 1M")).count(), 1, "once above the list at {w}x{h}: {rows:#?}");
        let priced: Vec<&String> = rows.iter().filter(|r| r.ends_with("$15.00")).collect();
        assert!(priced.len() >= 5, "five rows or more at {w}x{h}: {rows:#?}");
        for row in &priced {
            assert_eq!(row.chars().count(), head.chars().count(), "the output price ends under its head at {w}x{h}: {rows:#?}");
        }
        assert!(!rows.iter().any(|r| r.contains("200k  ") && r.contains("$$")), "{rows:#?}");
        let shot = Shot::of("models", "default", &buf);
        let found: Vec<Violation> = [rule_1, rule_2, rule_3, rule_4, rule_7].iter().flat_map(|rule| rule(&shot)).collect();
        assert!(found.is_empty(), "{w}x{h}: {}", found.iter().take(10).map(ToString::to_string).collect::<Vec<_>>().join("\n"));
    }
}
