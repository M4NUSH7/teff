//! Frozen tests of `/providers`: rank, name and state rows, the pane, ctrl+k, the add flow and the hidden key field.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use teff_core::commands::Registry;
use teff_core::config::TeffHome;
use teff_core::engine::EngineBuilder;
use teff_core::protocol::{Event, FrontEnd, MenuRow, Op};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with, test_home};
use teff_provider::keys::{KeyStore, KeyVault, Secret, Stored};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::h43::H43;
use super::{plain_key, row as menu_row};
use crate::commands_bin::Provider;
use crate::provider_cmd::Keychain;
use crate::tui::menu::MenuState;
use crate::tui::select::{self, SelectState};

const KEY: &str = "sk-test-Zq8vJ3nK7mW2pR9tL5xB4dHf";
const OTHER: &str = "sk-next-Hc6yGd1sQa8uVe4oXi0rTm2w";
const OLD: &str = "sk-old-fixture-000000000001";
const ENV_KEY: &str = "sk-or-v1-fixture-000000000000WXYZ";
const ENV: Env = &[("OPENROUTER_API_KEY", ENV_KEY)];
const STATES: [&str; 4] = ["connected", "key not accepted", "no key", "local"];
const SIZE: (u16, u16) = (120, 40);

// ---- the rig, shared with the decisions tests ----

pub(super) type Env = &'static [(&'static str, &'static str)];
type Seen = Arc<Mutex<Vec<String>>>;
pub(super) type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub(super) fn env_fn(env: Env) -> EnvFn {
    Arc::new(move |name: &str| env.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_owned()))
}

/// A keychain and vault in memory: the only key store these tests read or write.
#[derive(Default)]
pub(super) struct Vault(Mutex<BTreeMap<String, String>>);

impl Vault {
    pub(super) fn put(&self, id: &str, key: &str) {
        self.0.lock().unwrap().insert(id.to_owned(), key.to_owned());
    }

    pub(super) fn held(&self, id: &str) -> Option<String> {
        self.0.lock().unwrap().get(id).cloned()
    }

    fn all(&self) -> BTreeMap<String, String> {
        self.0.lock().unwrap().clone()
    }
}

impl Keychain for Vault {
    fn get(&self, provider: &str) -> Option<String> {
        self.held(provider)
    }

    fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String> {
        self.put(provider, key.expose());
        Ok(Stored::Keychain)
    }

    fn delete(&self, provider: &str) -> Result<bool, String> {
        Ok(self.0.lock().unwrap().remove(provider).is_some())
    }
}

impl KeyStore for Vault {
    fn get(&self, provider: &str) -> Option<String> {
        self.held(provider)
    }
}

impl KeyVault for Vault {
    fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String> {
        self.put(provider, key.expose());
        Ok(Stored::Keychain)
    }

    fn delete(&self, provider: &str) -> Result<bool, String> {
        Ok(self.0.lock().unwrap().remove(provider).is_some())
    }

    fn stored_ids(&self) -> Vec<String> {
        self.0.lock().unwrap().keys().cloned().collect()
    }
}

/// A loopback server: `refuse_all`, or a key holding `bad`, is answered 401; anything else gets a decision reply.
async fn serve(refuse_all: bool) -> (String, Seen) {
    const REPLY: &str = r#"{"model":"judge","answers":{"q0":{"type":"choice","probabilities":{"0_blue":0.9,"1_green":0.1}},"q1":{"type":"noul","noul":0.9}},"usage":{"input_tokens":10,"output_tokens":1,"cost":0.00001}}"#;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen = Seen::default();
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let head_end = loop {
                    if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break at + 4;
                    }
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let length = head
                    .lines()
                    .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(str::to_string))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                while buf.len() < head_end + length {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    }
                }
                let code = if refuse_all || head.contains("bad") { 401 } else { 200 };
                log.lock().unwrap().push(head);
                let body = if code == 200 { REPLY } else { "{}" };
                let reply = format!(
                    "HTTP/1.1 {code} Canned\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (base, seen)
}

/// A temporary home whose cached catalogue sends every provider to the loopback server.
pub(super) struct Setup {
    tmp: tempfile::TempDir,
    pub(super) root: PathBuf,
    pub(super) home: TeffHome,
    pub(super) base: String,
    seen: Seen,
    pub(super) vault: Arc<Vault>,
}

pub(super) async fn setup(refuse_all: bool) -> Setup {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("proj");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(test_home(&root)).unwrap();
    let home = TeffHome::at(test_home(&root));
    let (base, seen) = serve(refuse_all).await;
    let mut catalogue = teff_provider::catalogue::embedded().clone();
    for provider in &mut catalogue.providers {
        provider.base_url.clone_from(&base);
    }
    std::fs::create_dir_all(home.cache()).unwrap();
    let snapshot = teff_provider::catalogue::to_snapshot(&catalogue).unwrap();
    std::fs::write(home.cache().join(teff_provider::probe::CATALOGUE_FILE), snapshot).unwrap();
    Setup { tmp, root, home, base, seen, vault: Arc::default() }
}

impl Setup {
    fn config(&self, text: &str) {
        std::fs::write(test_home(&self.root).join("config.toml"), text).unwrap();
    }

    /// Records a last check of each provider: whether it passed and how many seconds ago.
    fn checked(&self, marks: &[(&str, bool, u64)]) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
        let records: serde_json::Map<String, serde_json::Value> = marks
            .iter()
            .map(|(id, ok, ago)| {
                let error = (!ok).then_some("auth");
                let record = serde_json::json!({"checked_at": now - ago, "streaming": ok, "tool_calls": ok,
                    "format": "chat_completions", "error": error});
                (format!("{id}/fixture"), record)
            })
            .collect();
        let text = serde_json::Value::Object(records).to_string();
        std::fs::write(self.home.cache().join(teff_provider::probe::CAPABILITIES_FILE), text).unwrap();
    }

    /// Starts an engine with the commands `register` adds, and a full screen over it.
    pub(super) async fn start(self, size: (u16, u16), register: impl FnOnce(&mut EngineBuilder) + Send + 'static) -> Rig {
        let (mut front, handle) = engine_with(&self.root, ScriptedProvider::new(vec![]), Approvals::Interactive, register);
        let mut h = H43::new(size.0, size.1);
        h.app.full = true;
        loop {
            let event = next(&mut front).await;
            let done = matches!(event, Event::CommandList { .. });
            h.event(&event);
            if done {
                break;
            }
        }
        Rig { _tmp: self.tmp, front, handle, h, size, vault: self.vault, seen: self.seen, frames: Vec::new(), log: String::new() }
    }

    async fn providers(self, env: Env) -> Rig {
        let (home, launch, vault) = (self.home.clone(), self.root.clone(), self.vault.clone());
        self.start(SIZE, move |b| {
            let registry = b.get::<Registry>().expect("the registry");
            registry.register(Arc::new(Provider::new(home, launch, vault, env_fn(env))));
        })
        .await
    }
}

async fn next(front: &mut FrontEnd) -> Event {
    tokio::time::timeout(Duration::from_secs(60), front.events.recv())
        .await
        .expect("timed out waiting for an event")
        .expect("the event channel closed")
}

/// The screen and the engine behind it: keys go in through the screen, its ops to the engine.
pub(super) struct Rig {
    _tmp: tempfile::TempDir,
    front: FrontEnd,
    handle: SessionHandle,
    pub(super) h: H43,
    pub(super) size: (u16, u16),
    pub(super) vault: Arc<Vault>,
    seen: Seen,
    /// Every frame drawn, one string a frame.
    pub(super) frames: Vec<String>,
    /// Every engine event as its debug text.
    pub(super) log: String,
}

impl Rig {
    pub(super) fn draw(&mut self) -> String {
        self.h.draw();
        let frame = self.h.rows().join("\n");
        self.frames.push(frame.clone());
        frame
    }

    async fn settle(&mut self) {
        self.front.ops.send(Op::SlashCommand { name: "zz-sentinel".into(), args: String::new() }).await.unwrap();
        loop {
            let event = next(&mut self.front).await;
            if matches!(&event, Event::Error { message } if message.contains("zz-sentinel")) {
                break;
            }
            self.log.push_str(&format!("{event:?}\n"));
            self.h.event(&event);
        }
        self.draw();
    }

    /// Closes what is open and runs a slash command.
    pub(super) async fn run(&mut self, name: &str) {
        self.h.app.menu = None;
        self.front.ops.send(Op::SlashCommand { name: name.into(), args: String::new() }).await.unwrap();
        self.settle().await;
    }

    async fn send(&mut self, key: KeyEvent) {
        let ops = self.h.key(key);
        if ops.is_empty() {
            self.draw();
            return;
        }
        for op in ops {
            self.front.ops.send(op).await.unwrap();
        }
        self.settle().await;
    }

    pub(super) async fn press(&mut self, code: KeyCode) {
        self.send(KeyEvent::new(code, KeyModifiers::NONE)).await;
    }

    pub(super) async fn chord(&mut self, c: char) {
        self.send(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)).await;
    }

    pub(super) async fn typed(&mut self, text: &str) {
        for c in text.chars() {
            self.press(KeyCode::Char(c)).await;
        }
    }

    fn paste(&mut self, text: &str) {
        self.h.app.on_paste(text);
        self.draw();
    }

    pub(super) fn menu(&self) -> &MenuState {
        self.h.app.menu.as_ref().expect("a menu is open")
    }

    fn shown(&self) -> Vec<MenuRow> {
        let menu = self.menu();
        select::shown(menu, &self.h.app.select).into_iter().map(|i| menu.rows[i].clone()).collect()
    }

    /// Moves the cursor to the row with the key `id`.
    pub(super) async fn point_at(&mut self, id: &str) {
        self.press(KeyCode::Home).await;
        for _ in 0..=self.menu().rows.len() {
            if self.menu().selected_row().is_some_and(|r| r.key == id) {
                return;
            }
            self.press(KeyCode::Down).await;
        }
        let frame = self.draw();
        panic!("no row {id} to point at:\n{frame}");
    }

    /// How many requests so far carried `key`.
    fn carried(&self, key: &str) -> usize {
        let want = format!("bearer {}", key.to_ascii_lowercase());
        self.seen.lock().unwrap().iter().filter(|head| head.to_ascii_lowercase().contains(&want)).count()
    }

    pub(super) async fn finish(mut self) {
        self.front.ops.send(Op::Shutdown).await.unwrap();
        while !matches!(next(&mut self.front).await, Event::SessionEnded) {}
        self.handle.wait().await.unwrap();
    }
}

/// What a row shows beside its name.
pub(super) fn extras(row: &MenuRow) -> Vec<String> {
    row.cells.iter().skip(1).chain(row.hint.iter()).filter(|t| !t.trim().is_empty()).cloned().collect()
}

pub(super) fn squeezed(text: &str) -> String {
    text.split_whitespace().collect()
}

/// Whether `screen` shows any 8 characters of `key` in a row.
pub(super) fn leaks(screen: &str, key: &str) -> bool {
    let screen = squeezed(screen);
    let chars: Vec<char> = key.chars().collect();
    chars.windows(8).any(|w| screen.contains(&w.iter().collect::<String>()))
}

/// The menu alone on an empty screen.
pub(super) fn alone(menu: &MenuState, state: &SelectState, (w, h): (u16, u16)) -> Buffer {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| select::draw(f, Rect::new(0, 0, w, h), menu, state)).unwrap();
    terminal.backend().buffer().clone()
}

pub(super) fn text_of(buf: &Buffer) -> String {
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The hidden field shows exactly one dot for each character of `key`.
fn assert_dots(frame: &str, key: &str) {
    let n = key.chars().count();
    assert!(!leaks(frame, key), "the typed text is on the screen:\n{frame}");
    assert!(frame.contains(&"\u{2022}".repeat(n)), "{n} dots in the key field:\n{frame}");
    assert!(!frame.contains(&"\u{2022}".repeat(n + 1)), "one dot a character:\n{frame}");
}

/// A provider row by its id.
fn row_by<'a>(rows: &'a [MenuRow], id: &str) -> &'a MenuRow {
    rows.iter().find(|r| r.key == id).unwrap_or_else(|| panic!("no row {id}"))
}

/// Everything a menu holds that the screen can show.
fn said(menu: &MenuState) -> String {
    let mut all = vec![menu.title.clone()];
    all.extend(menu.footer.clone());
    for row in &menu.rows {
        all.extend(row.cells.iter().cloned());
        all.extend(row.hint.clone());
        all.extend(row.help.clone());
        all.extend(row.group.clone());
    }
    all.join("\n")
}

fn custom(base: &str) -> String {
    format!("[providers.mine]\nbase_url = \"{base}\"\nformat = \"chat_completions\"\n")
}

// ---- the tests ----

#[tokio::test(flavor = "multi_thread")]
async fn typing_ranks_and_narrows() {
    let mut rig = setup(true).await.providers(ENV).await;
    rig.run("provider").await;
    let all = rig.menu().rows.len();
    rig.typed("open").await;
    let shown = rig.shown();
    assert_eq!(shown.first().map(|r| r.key.as_str()), Some("openrouter"), "`open` puts openrouter first");
    assert!(shown.len() < all, "the typed word narrows the list");
    for _ in 0..4 {
        rig.press(KeyCode::Backspace).await;
    }
    rig.typed("anthropic").await;
    let shown = rig.shown();
    assert!(!shown.is_empty() && shown.len() < all, "{} of {all} rows", shown.len());
    for row in &shown {
        let text: Vec<&str> = row.cells.iter().chain(row.group.iter()).chain(row.hint.iter()).map(String::as_str).collect();
        assert!(text.join(" ").to_lowercase().contains("anthropic"), "only matching rows stay: {text:?}");
    }
    for _ in 0.."anthropic".len() {
        rig.press(KeyCode::Backspace).await;
    }
    assert_eq!(rig.shown().len(), all, "an empty query shows every row");
    let frame = rig.draw();
    assert!(frame.contains("Connected") && frame.contains("Available"), "and its groups:\n{frame}");
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_are_name_and_state() {
    let setup = setup(true).await;
    setup.vault.put("openai", "sk-openai-fixture-000001");
    setup.vault.put("anthropic", "sk-anthropic-fixture-0002");
    setup.vault.put("mistral", "sk-mistral-fixture-0003");
    setup.checked(&[("openrouter", true, 60), ("openai", true, 60), ("anthropic", false, 60)]);
    let mut rig = setup.providers(ENV).await;
    rig.run("provider").await;
    let rows = rig.menu().rows.clone();
    for row in &rows {
        for text in row.cells.iter().chain(row.hint.iter()) {
            assert!(!text.contains("ends"), "no key tail on a row: {row:?}");
            let time = text.as_bytes().windows(3).any(|w| w[0].is_ascii_digit() && w[1] == b':' && w[2].is_ascii_digit());
            assert!(!time, "no time on a row: {row:?}");
            let variable = text
                .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .any(|w| w.contains('_') && w.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'));
            assert!(!variable, "no variable name on a row: {row:?}");
        }
        let state = extras(row);
        assert!(state.len() == 1 && STATES.contains(&state[0].as_str()), "a name and one state: {row:?}");
    }
    for (id, name, state) in [
        ("openrouter", "OpenRouter", "connected"),
        ("openai", "OpenAI", "connected"),
        ("anthropic", "Anthropic", "key not accepted"),
        ("groq", "Groq", "no key"),
        ("lmstudio", "LMStudio", "local"),
    ] {
        let row = row_by(&rows, id);
        assert_eq!(row.cells[0], name);
        assert_eq!(extras(row), [state], "{name}");
    }
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pane_has_the_details() {
    let setup = setup(true).await;
    let base = setup.base.clone();
    setup.checked(&[("openrouter", true, 3 * 3600 + 60)]);
    let mut rig = setup.providers(ENV).await;
    rig.run("provider").await;
    rig.point_at("openrouter").await;
    rig.press(KeyCode::Enter).await;
    let pane = said(rig.menu());
    assert!(pane.contains("OPENROUTER_API_KEY"), "where the key comes from: {pane}");
    assert!(pane.contains("WXYZ"), "the last four characters: {pane}");
    assert!(pane.contains("3h ago"), "the last check with its time: {pane}");
    assert!(pane.contains(&base), "the base address: {pane}");
    assert!(!pane.contains(ENV_KEY), "never the key");
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ctrl_k_is_listed() {
    let setup = setup(true).await;
    setup.vault.put("openrouter", OLD);
    let mut rig = setup.providers(&[]).await;
    rig.run("provider").await;
    let keys = &rig.menu().keys;
    let names: Vec<&str> = keys.iter().map(|k| k.key.trim_start_matches("ctrl+")).collect();
    assert_eq!(names, ["enter", "k", "a", "x", "esc"]);
    let labels: Vec<&str> = keys.iter().take(4).map(|k| k.label.as_str()).collect();
    assert_eq!(labels, ["open", "key", "add", "remove"]);
    let frame = squeezed(&rig.draw());
    for part in ["openenter", "keyctrl+k", "addctrl+a", "removectrl+x"] {
        assert!(frame.contains(part), "the key row has {part}: {frame}");
    }
    // one row with a stored key, one with no provider entry
    for id in ["openrouter", "anthropic"] {
        rig.run("provider").await;
        rig.point_at(id).await;
        rig.chord('k').await;
        rig.typed("abc").await;
        let frame = rig.draw();
        assert!(frame.contains("\u{2022}\u{2022}\u{2022}"), "ctrl+k on {id} opens the hidden field:\n{frame}");
        rig.press(KeyCode::Esc).await;
    }
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn add_is_two_steps() {
    let setup = setup(true).await;
    let written = test_home(&setup.root).join("config.toml");
    let mut rig = setup.providers(&[]).await;
    rig.run("provider").await;
    rig.chord('a').await;
    let first = rig.shown().first().map(|r| r.cells[0].clone());
    assert_eq!(first.as_deref(), Some("Custom endpoint"), "step one is a list of catalogue ids");
    let listed = rig.menu().rows.iter().any(|r| r.cells.iter().any(|c| c.eq_ignore_ascii_case("anthropic")));
    assert!(listed, "the catalogue is listed: {:?}", rig.menu().rows.len());
    rig.typed("anthropic").await;
    rig.press(KeyCode::Enter).await;
    rig.typed(KEY).await;
    assert_dots(&rig.draw(), KEY);
    rig.press(KeyCode::Enter).await;
    assert_eq!(rig.vault.held("anthropic").as_deref(), Some(KEY), "step two stores the key");

    // a custom endpoint: id, base address and format, then the key
    rig.run("provider").await;
    rig.chord('a').await;
    rig.press(KeyCode::Home).await;
    rig.press(KeyCode::Enter).await;
    let address = "http://127.0.0.1:1/v1";
    for value in ["mine", address, "chat_completions"] {
        rig.typed(value).await;
        let frame = rig.draw();
        assert!(frame.contains(value) || value == "chat_completions", "the field shows {value}:\n{frame}");
        rig.press(KeyCode::Enter).await;
    }
    rig.typed(OTHER).await;
    assert_dots(&rig.draw(), OTHER);
    rig.press(KeyCode::Enter).await;
    assert_eq!(rig.vault.held("mine").as_deref(), Some(OTHER));
    let config = std::fs::read_to_string(written).unwrap();
    for part in ["[providers.mine]", address, "chat_completions"] {
        assert!(config.contains(part), "{part} is written: {config}");
    }
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_key_field_has_the_focus() {
    let setup = setup(true).await;
    setup.config(&custom(&setup.base));
    setup.vault.put("openrouter", OLD);
    let mut rig = setup.providers(&[]).await;
    // ctrl+k on the list
    rig.run("provider").await;
    rig.point_at("openrouter").await;
    rig.chord('k').await;
    rig.typed(KEY).await;
    assert_dots(&rig.draw(), KEY);
    assert!(rig.h.app.select.query.is_empty(), "the search field of the list receives nothing");
    rig.press(KeyCode::Enter).await;
    assert_eq!(rig.vault.held("openrouter").as_deref(), Some(KEY));
    // the pane's own add key step, after the name, with a pasted key
    rig.run("provider").await;
    rig.point_at("mine").await;
    rig.press(KeyCode::Enter).await;
    rig.chord('k').await;
    rig.press(KeyCode::Enter).await;
    rig.paste(OTHER);
    assert_dots(&rig.draw(), OTHER);
    rig.press(KeyCode::Enter).await;
    assert_eq!(rig.vault.held("mine").as_deref(), Some(OTHER));
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_is_stored_and_used() {
    let setup = setup(true).await;
    setup.config(&custom(&setup.base));
    let mut rig = setup.providers(&[]).await;
    rig.run("provider").await;
    rig.point_at("mine").await;
    rig.chord('k').await;
    rig.typed(KEY).await;
    rig.press(KeyCode::Enter).await;
    assert_eq!(rig.vault.held("mine").as_deref(), Some(KEY), "the keychain holds it");
    let after_save = rig.carried(KEY);
    assert!(after_save > 0, "the check after the save carries the key");
    rig.h.app.menu = None;
    rig.front.ops.send(Op::SlashCommand { name: "provider".into(), args: "check mine".into() }).await.unwrap();
    rig.settle().await;
    assert!(rig.carried(KEY) > after_save, "the next request of this session carries it");
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn no_frame_shows_the_key() {
    let setup = setup(true).await;
    setup.vault.put("openrouter", OLD);
    let mut rig = setup.providers(&[]).await;
    rig.run("provider").await;
    rig.point_at("openrouter").await;
    rig.chord('k').await;
    rig.typed(KEY).await;
    assert!(rig.frames.iter().all(|f| !leaks(f, KEY)), "the key is on the screen:\n{}", rig.draw());
    rig.press(KeyCode::Enter).await;
    rig.run("provider").await;
    rig.point_at("openrouter").await;
    rig.press(KeyCode::Enter).await;
    rig.press(KeyCode::Esc).await;
    rig.run("provider").await;
    rig.chord('a').await;
    rig.typed("anthropic").await;
    rig.press(KeyCode::Enter).await;
    rig.typed(KEY).await;
    rig.press(KeyCode::Enter).await;
    assert_eq!(rig.vault.held("openrouter").as_deref(), Some(KEY), "the flow stored the key");
    assert_eq!(rig.vault.held("anthropic").as_deref(), Some(KEY), "and the add flow did");
    for frame in &rig.frames {
        assert!(!leaks(frame, KEY), "8 characters of the key are on a frame:\n{frame}");
    }
    assert!(!leaks(&rig.log, KEY), "and none in an event");
    rig.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn esc_stores_nothing() {
    let setup = setup(true).await;
    setup.vault.put("openrouter", OLD);
    let mut rig = setup.providers(&[]).await;
    let before = rig.vault.all();
    for id in ["openrouter", "anthropic"] {
        rig.run("provider").await;
        rig.point_at(id).await;
        rig.chord('k').await;
        rig.typed(KEY).await;
        assert_dots(&rig.draw(), KEY);
        rig.press(KeyCode::Esc).await;
        assert!(!leaks(&rig.draw(), KEY));
    }
    rig.run("provider").await;
    rig.chord('a').await;
    rig.typed("anthropic").await;
    rig.press(KeyCode::Enter).await;
    rig.typed(KEY).await;
    assert_dots(&rig.draw(), KEY);
    rig.press(KeyCode::Esc).await;
    assert_eq!(rig.vault.all(), before, "the keychain is unchanged");
    rig.finish().await;
}

#[test]
fn weak_matches_leave_when_better_exist() {
    let mut rows = vec![menu_row("hit", &["Amounts are stored in rupees", "fact"])];
    for i in 0..35 {
        rows.push(menu_row(&format!("r{i}"), &[&format!("run update pipeline entries {i}"), "fact"]));
    }
    let event = Event::Menu {
        menu: "memory".into(),
        title: "Memory".into(),
        columns: vec!["record".into(), "kind".into()],
        rows,
        keys: vec![plain_key("enter", "open"), plain_key("esc", "close")],
        footer: None,
        selected: None,
        search: None,
        empty: None,
        tabs: Vec::new(),
        tab: 0,
    };
    let mut menu = MenuState::from_event(&event).expect("a menu");
    let mut state = SelectState::default();
    let press = |state: &mut SelectState, menu: &mut MenuState, code: KeyCode| {
        select::on_key(state, menu, KeyEvent::new(code, KeyModifiers::NONE));
    };
    for c in "rupees".chars() {
        press(&mut state, &mut menu, KeyCode::Char(c));
    }
    assert_eq!(select::shown(&menu, &state), [0], "a list of 36 rows and `rupees`: one row");
    for _ in 0.."rupees".len() {
        press(&mut state, &mut menu, KeyCode::Backspace);
    }
    // with nothing better, letters in order still find rows
    for c in "rpln".chars() {
        press(&mut state, &mut menu, KeyCode::Char(c));
    }
    assert!(!select::shown(&menu, &state).is_empty(), "letters in order alone still match");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_match_says_what() {
    let mut rig = setup(true).await.providers(&[]).await;
    rig.run("provider").await;
    let all = rig.menu().rows.len();
    rig.typed("zzqq").await;
    let frame = rig.draw();
    assert!(frame.contains("No match for \"zzqq\""), "{frame}");
    assert!(squeezed(&frame).contains("addctrl+a"), "the key row stays:\n{frame}");
    assert!(rig.shown().is_empty());
    for _ in 0..4 {
        rig.press(KeyCode::Backspace).await;
    }
    assert_eq!(rig.shown().len(), all, "backspace brings the rows back");
    let frame = rig.draw();
    assert!(!frame.contains("No match") && frame.contains("Connected"), "{frame}");
    rig.finish().await;
}
