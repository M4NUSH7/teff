//! Frozen tests of `/providers-decisions`: name and state rows, the active source, the panel and the key field.

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crossterm::event::KeyCode;
use ratatui::style::Color;
use teff_core::commands::Registry;
use teff_core::judge_source::{Deps, DepsFn, SourceState};
use teff_core::protocol::MenuRow;
use teff_provider::keys::KeyVault;

use super::f54_07_providers_screen::{Env, Rig, Setup, alone, env_fn, extras, leaks, setup, squeezed, text_of};
use crate::commands_decision::{DecisionSource, key_fn};
use crate::transcript::{Line, LineKind, Span, Style};
use crate::tui::block::Block;
use crate::tui::palette;
use crate::tui::theme::Token;

const SIZE: (u16, u16) = (120, 36);
const ENV_KEY: &str = "sk-or-v1-fixture-000000000000WXYZ";
const ENV: Env = &[("OPENROUTER_API_KEY", ENV_KEY)];
const KEY: &str = "ts-typed-Zq8vJ3nK7mW2pR9tL5xB4dHf";
const STATES: [&str; 4] = ["active", "connected", "key not accepted", "no key"];
const NAMES: [&str; 7] = ["Vercel AI Gateway", "Cloudflare AI Gateway", "TokenRouter", "OpenRouter", "Google", "TypeSafe", "OpenCode"];
const TOO_SMALL: &str = "Make the window larger to enter a key";

type State = Arc<Mutex<Option<Arc<SourceState>>>>;

/// The decisions command over the loopback catalogue and the in-memory vault.
async fn decisions(setup: Setup, env: Env, size: (u16, u16)) -> (Rig, State) {
    let state = State::default();
    let slot = state.clone();
    let (home, launch) = (setup.home.clone(), setup.root.clone());
    let vault: Arc<dyn KeyVault + Send + Sync> = setup.vault.clone();
    let rig = setup
        .start(size, move |b| {
            *slot.lock().unwrap() = b.get::<SourceState>();
            let env = env_fn(env);
            let deps: DepsFn = {
                let (home, vault, env) = (home.clone(), vault.clone(), env.clone());
                Arc::new(move || {
                    let mut deps = Deps::real(&home);
                    deps.key = key_fn(vault.clone(), env.clone());
                    deps
                })
            };
            let registry = b.get::<Registry>().expect("the registry");
            registry.register(Arc::new(DecisionSource::new(home, launch, vault, env, deps)));
        })
        .await;
    (rig, state)
}

/// The provider decisions come from.
fn in_use(state: &State) -> Option<String> {
    state.lock().unwrap().as_ref()?.in_use().map(|c| c.provider)
}

fn rows(rig: &Rig) -> Vec<MenuRow> {
    rig.menu().rows.clone()
}

fn state_of(rig: &Rig, id: &str) -> Vec<String> {
    let found = rows(rig).into_iter().find(|r| r.key == id);
    extras(&found.unwrap_or_else(|| panic!("no row {id}")))
}

/// Types `key` into the hidden field of the row `id` and saves it.
async fn save_key(rig: &mut Rig, id: &str, key: &str) {
    rig.point_at(id).await;
    rig.chord('k').await;
    rig.typed(key).await;
    rig.press(KeyCode::Enter).await;
}

/// No row holds anything but a name and one of the four states.
fn assert_name_and_state(rows: &[MenuRow]) {
    for row in rows {
        for text in row.cells.iter().chain(row.hint.iter()) {
            let extra = ["sk-", "\u{2026}", " ago", "_API_KEY", "keychain"].iter().any(|bad| text.contains(bad));
            assert!(!extra, "no key tail, source or time on a row: {row:?}");
        }
        let state = extras(row);
        assert!(state.len() == 1 && STATES.contains(&state[0].as_str()), "a name and one state: {row:?}");
        assert!(NAMES.contains(&row.cells[0].as_str()), "{row:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_are_name_and_state() {
    let setup = setup(false).await;
    setup.vault.put("vercel", "vc-good-fixture-000000000001");
    let (mut rig, _state) = decisions(setup, ENV, SIZE).await;
    rig.run("providers-decisions").await;
    assert_name_and_state(&rows(&rig));
    assert_eq!(state_of(&rig, "openrouter"), ["connected"]);
    assert_eq!(state_of(&rig, "vercel"), ["connected"]);
    assert_eq!(state_of(&rig, "typesafe"), ["no key"]);

    rig.point_at("openrouter").await;
    rig.press(KeyCode::Enter).await;
    save_key(&mut rig, "typesafe", "ts-bad-fixture-0000000000002").await;
    assert_name_and_state(&rows(&rig));
    assert_eq!(state_of(&rig, "openrouter"), ["active"]);
    assert_eq!(state_of(&rig, "typesafe"), ["key not accepted"]);

    rig.point_at("openrouter").await;
    let pane = squeezed(&text_of(&alone(rig.menu(), &rig.h.app.select, SIZE)));
    assert!(pane.contains("OPENROUTER_API_KEY") && pane.contains("WXYZ"), "the pane has the source and the tail: {pane}");
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn saving_a_key_keeps_the_active_source() {
    let (mut rig, state) = decisions(setup(false).await, &[], SIZE).await;
    rig.run("providers-decisions").await;
    save_key(&mut rig, "vercel", "vc-good-fixture-000000000001").await;
    assert_eq!(in_use(&state).as_deref(), Some("vercel"));
    // the second source is active; keys saved after and before it in the table leave it so
    save_key(&mut rig, "typesafe", "ts-good-fixture-000000000002").await;
    assert_eq!(in_use(&state).as_deref(), Some("vercel"));
    save_key(&mut rig, "openrouter", "or-good-fixture-000000000003").await;
    assert_eq!(in_use(&state).as_deref(), Some("vercel"), "a saved key moves nothing");
    assert_eq!(state_of(&rig, "vercel"), ["active"]);
    assert_eq!(state_of(&rig, "openrouter"), ["connected"]);
    assert_eq!(state_of(&rig, "typesafe"), ["connected"]);

    rig.point_at("typesafe").await;
    rig.press(KeyCode::Enter).await;
    assert_eq!(in_use(&state).as_deref(), Some("typesafe"), "enter on another row moves it");
    assert_eq!(state_of(&rig, "typesafe"), ["active"]);
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_key_makes_its_row_active() {
    let (mut rig, state) = decisions(setup(false).await, ENV, SIZE).await;
    rig.run("providers-decisions").await;
    save_key(&mut rig, "vercel", "vc-bad-fixture-0000000000001").await;
    assert_eq!(in_use(&state), None, "a failed check makes no source active, not even another one");
    save_key(&mut rig, "typesafe", "ts-good-fixture-000000000002").await;
    assert_eq!(in_use(&state).as_deref(), Some("typesafe"), "the row just saved");
    assert_eq!(state_of(&rig, "typesafe"), ["active"]);
    rig.finish().await;
}

/// The cells the menu paints on an empty screen: left, right, top, bottom.
fn panel_of(rig: &Rig) -> (u16, u16, u16, u16) {
    let buf = alone(rig.menu(), &rig.h.app.select, rig.size);
    let grounds: Vec<Color> = [Token::Panel, Token::Select, Token::Raised].iter().filter_map(|t| palette::surface(*t)).collect();
    let (mut x0, mut x1, mut y0, mut y1) = (u16::MAX, 0, u16::MAX, 0);
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            if grounds.contains(&buf[(x, y)].bg) {
                (x0, x1, y0, y1) = (x0.min(x), x1.max(x), y0.min(y), y1.max(y));
            }
        }
    }
    assert!(x0 <= x1 && y0 <= y1, "a panel is drawn");
    (x0, x1, y0, y1)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_menu_stays_in_its_panel() {
    for size in [(80, 24), (60, 15), (120, 36)] {
        let (mut rig, _state) = decisions(setup(false).await, ENV, size).await;
        let talk: Vec<Line> = (0..200)
            .map(|i| Line::new(LineKind::Status, vec![Span::new(format!("zebra quokka walrus {i} ").repeat(6), Style::Dim)]))
            .collect();
        rig.h.state.store.push(Block::Lines(talk));
        rig.run("providers-decisions").await;
        let menu = rig.h.app.menu.take();
        let bare = rig.draw();
        rig.h.app.menu = menu;
        let framed = rig.draw();
        let (x0, x1, y0, y1) = panel_of(&rig);
        let prompt: Vec<bool> = bare.lines().map(|l| l.trim_start().starts_with('\u{2503}')).collect();
        assert!(prompt.contains(&true), "the prompt box is on the bare screen:\n{bare}");
        for (y, line) in framed.lines().enumerate() {
            if y < usize::from(y0) || y > usize::from(y1) {
                continue;
            }
            let inside: String = line.chars().skip(usize::from(x0)).take(usize::from(x1 - x0) + 1).collect();
            assert!(!inside.contains("zebra") && !inside.contains("Ask anything"), "{size:?}: inside the panel:\n{framed}");
            if prompt.get(y) == Some(&true) {
                let beside: String = line
                    .chars()
                    .enumerate()
                    .filter(|(x, _)| *x < usize::from(x0) || *x > usize::from(x1))
                    .map(|(_, c)| c)
                    .collect();
                assert!(beside.trim().is_empty(), "{size:?}: row {y} shows {:?} of the prompt beside the panel:\n{framed}", beside.trim());
            }
        }
        rig.finish().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_k_never_blanks_the_screen() {
    let (mut rig, _state) = decisions(setup(false).await, ENV, (80, 24)).await;
    for at in 0..3 {
        rig.run("providers-decisions").await;
        let id = rows(&rig)[at].key.clone();
        rig.point_at(&id).await;
        rig.chord('k').await;
        for size in [(23, 7), (24, 8), (60, 15), (80, 24), (120, 36)] {
            let shown = squeezed(&text_of(&alone(rig.menu(), &rig.h.app.select, size)));
            let sentence = shown.contains(&squeezed(TOO_SMALL));
            if size.0 < 24 || size.1 < 8 {
                assert!(sentence, "{size:?}, {id}: the too small sentence, not {shown:?}");
            } else {
                let title: String = rig.menu().title.chars().take(5).collect();
                assert!(sentence || shown.contains(&title), "{size:?}, {id}: the panel or the sentence, not {shown:?}");
            }
        }
        rig.typed("abc").await;
        let frame = rig.draw();
        let masked = ["\u{2022}\u{2022}\u{2022}", "***"].iter().any(|m| frame.contains(m));
        assert!(masked && !frame.contains("abc"), "ctrl+k on {id} opens the hidden field:\n{frame}");
        rig.press(KeyCode::Esc).await;
    }
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_key_field_is_hidden() {
    let (mut rig, _state) = decisions(setup(false).await, &[], SIZE).await;
    rig.run("providers-decisions").await;
    rig.point_at("typesafe").await;
    rig.chord('k').await;
    rig.typed(KEY).await;
    let frame = rig.draw();
    let n = KEY.chars().count();
    assert!(["\u{2022}", "*"].iter().any(|m| frame.contains(&m.repeat(n))), "one mask a character:\n{frame}");
    assert!(rig.h.app.select.query.is_empty());
    rig.press(KeyCode::Enter).await;
    assert_eq!(rig.vault.held("typesafe").as_deref(), Some(KEY));
    for frame in &rig.frames {
        assert!(!leaks(frame, KEY), "8 characters of the key are on a frame:\n{frame}");
    }
    assert!(!leaks(&rig.log, KEY));
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_are_the_decision_providers() {
    let setup = setup(false).await;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let lists = setup.home.cache().join("models");
    std::fs::create_dir_all(&lists).unwrap();
    for (id, models) in [("openrouter", vec!["openai/gpt-5", "typesafe/jev-1.16"]), ("vercel", vec!["openai/gpt-5"])] {
        let file = serde_json::json!({"fetched_at": now, "models": models});
        std::fs::write(lists.join(format!("{id}.json")), file.to_string()).unwrap();
    }
    // stored under the provider's own id: the keys of `/providers`
    setup.vault.put("openrouter", "or-good-fixture-000000000001");
    setup.vault.put("vercel", "vc-good-fixture-000000000002");
    let (mut rig, _state) = decisions(setup, &[], SIZE).await;
    rig.run("providers-decisions").await;
    let names: Vec<String> = rows(&rig).iter().map(|r| r.cells[0].clone()).collect();
    assert_eq!(names, NAMES, "one row for each decision provider");
    for (name, told) in [
        ("OpenRouter", "jev-1.16, found in this provider's list"),
        ("Vercel AI Gateway", "no supported decision model in this provider's list"),
    ] {
        let id = rows(&rig).into_iter().find(|r| r.cells[0] == name).expect("the row").key;
        rig.point_at(&id).await;
        let pane = squeezed(&text_of(&alone(rig.menu(), &rig.h.app.select, SIZE)));
        assert!(pane.contains(&squeezed(told)), "{name}: {pane}");
        assert!(pane.contains("/providers"), "{name}: whose key it is: {pane}");
    }
    rig.finish().await;
}
