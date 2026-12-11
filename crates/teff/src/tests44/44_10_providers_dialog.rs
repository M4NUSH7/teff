//! `/providers` as one dialog: a searchable list, a detail pane of named keys, one action per key press.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use teff_core::commands::{Command, Registry};
use teff_core::config::TeffHome;
use teff_core::protocol::{Event, FrontEnd, Op, TextKind};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with, test_home};
use teff_provider::keys::{DEFAULT_KEY, Secret, Stored, tag};

use crate::commands_bin::Provider;
use crate::provider_cmd::Keychain;

const NOT_CONNECTED: &str = "not connected";
const CACHE_WARNING: &str = "a key on another account starts the prompt cache again";
const QUOTA_NOTE: &str = "quota is per Google project, not per key";
const DEFAULT_NOTE: &str = "default provider: its address cannot be changed";
const MOCK: &str = "[providers.mine]\nbase_url = \"http://127.0.0.2:1/v1\"\nformat = \"chat_completions\"\n";

fn tag_of(key: &str) -> String {
    tag(&Secret::new(key))
}

// ---- a keychain with named keys ----

#[derive(Default)]
struct Keys {
    /// Key names in insertion order, with their values, and the active name.
    names: Vec<(String, String)>,
    active: String,
}

/// A keychain in memory that mirrors the named-key vault: the first key is active, deleting the active key promotes the first left.
#[derive(Default)]
struct NamedVault {
    providers: Mutex<BTreeMap<String, Keys>>,
    set_named_calls: Mutex<Vec<(String, String)>>,
}

impl NamedVault {
    /// Stores a key without recording a call: test set-up.
    fn put(&self, provider: &str, name: &str, key: &str) {
        let mut providers = self.providers.lock().unwrap();
        let keys = providers.entry(provider.to_string()).or_default();
        match keys.names.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = key.to_string(),
            None => keys.names.push((name.to_string(), key.to_string())),
        }
        if keys.active.is_empty() {
            keys.active = name.to_string();
        }
    }

    fn calls(&self) -> Vec<(String, String)> {
        self.set_named_calls.lock().unwrap().clone()
    }
}

impl Keychain for NamedVault {
    fn get(&self, provider: &str) -> Option<String> {
        let providers = self.providers.lock().unwrap();
        let keys = providers.get(provider)?;
        keys.names.iter().find(|(n, _)| *n == keys.active).map(|(_, v)| v.clone())
    }

    fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String> {
        self.put(provider, DEFAULT_KEY, key.expose());
        Ok(Stored::Keychain)
    }

    fn delete(&self, provider: &str) -> Result<bool, String> {
        Ok(self.providers.lock().unwrap().remove(provider).is_some())
    }

    fn names(&self, provider: &str) -> Vec<String> {
        let providers = self.providers.lock().unwrap();
        providers.get(provider).map(|k| k.names.iter().map(|(n, _)| n.clone()).collect()).unwrap_or_default()
    }

    fn active(&self, provider: &str) -> String {
        let providers = self.providers.lock().unwrap();
        providers.get(provider).map_or_else(|| DEFAULT_KEY.to_string(), |k| k.active.clone())
    }

    fn set_active(&self, provider: &str, name: &str) -> Result<(), String> {
        let mut providers = self.providers.lock().unwrap();
        let keys = providers
            .get_mut(provider)
            .filter(|k| k.names.iter().any(|(n, _)| n == name))
            .ok_or_else(|| format!("no key named {name}"))?;
        keys.active = name.to_string();
        Ok(())
    }

    fn get_named(&self, provider: &str, name: &str) -> Option<String> {
        let providers = self.providers.lock().unwrap();
        providers.get(provider)?.names.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone())
    }

    fn set_named(&self, provider: &str, name: &str, key: &Secret) -> Result<Stored, String> {
        self.set_named_calls.lock().unwrap().push((provider.to_string(), name.to_string()));
        self.put(provider, name, key.expose());
        Ok(Stored::Keychain)
    }

    fn delete_named(&self, provider: &str, name: &str) -> Result<bool, String> {
        let mut providers = self.providers.lock().unwrap();
        let Some(keys) = providers.get_mut(provider) else { return Ok(false) };
        let before = keys.names.len();
        keys.names.retain(|(n, _)| n != name);
        if keys.names.len() == before {
            return Ok(false);
        }
        match keys.names.first() {
            None => {
                providers.remove(provider);
            }
            Some((first, _)) if !keys.names.iter().any(|(n, _)| *n == keys.active) => keys.active = first.clone(),
            Some(_) => {}
        }
        Ok(true)
    }
}

// ---- a session with the /provider command over it ----

struct Session {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    front: FrontEnd,
    handle: teff_core::session::SessionHandle,
    vault: Arc<NamedVault>,
}

async fn next(front: &mut FrontEnd) -> Event {
    tokio::time::timeout(Duration::from_secs(60), front.events.recv())
        .await
        .expect("timed out waiting for an event")
        .expect("the event channel closed")
}

async fn until(front: &mut FrontEnd, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut out = Vec::new();
    loop {
        let e = next(front).await;
        let done = stop(&e);
        out.push(e);
        if done {
            return out;
        }
    }
}

/// Everything emitted before the engine reports an unknown command: commands run one at a time.
async fn fence(front: &mut FrontEnd) -> Vec<Event> {
    front.ops.send(Op::SlashCommand { name: "zz-sentinel".into(), args: String::new() }).await.unwrap();
    let mut events = until(front, |e| matches!(e, Event::Error { message } if message.contains("zz-sentinel"))).await;
    events.pop();
    events
}

fn provider_over(home: TeffHome, launch: PathBuf, vault: Arc<NamedVault>, env: &'static [(&'static str, &'static str)]) -> Provider {
    Provider::new(
        home,
        launch,
        vault,
        Arc::new(move |name| env.iter().find(|(k, _)| *k == name).map(|(_, v)| (*v).to_string())),
    )
}

impl Session {
    async fn new(env_keys: &'static [(&'static str, &'static str)]) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("proj");
        std::fs::create_dir_all(&root).unwrap();
        let home = TeffHome::at(test_home(&root));
        let vault = Arc::new(NamedVault::default());
        let (chain, launch) = (vault.clone(), root.clone());
        let (mut front, handle) =
            engine_with(&root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
                let registry = b.get::<Registry>().expect("the registry");
                registry.register(Arc::new(provider_over(home, launch, chain, env_keys)));
            });
        until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;
        Session { _tmp: tmp, root, front, handle, vault }
    }

    async fn command(&mut self, name: &str, args: &str) -> Vec<Event> {
        self.front.ops.send(Op::SlashCommand { name: name.into(), args: args.into() }).await.unwrap();
        fence(&mut self.front).await
    }

    async fn menu(&mut self, menu: &str, row: &str, key: &str, input: Option<&str>) -> Vec<Event> {
        self.front
            .ops
            .send(Op::MenuAction { menu: menu.into(), row: Some(row.into()), key: key.into(), input: input.map(str::to_owned) })
            .await
            .unwrap();
        fence(&mut self.front).await
    }

    fn home_file(&self) -> PathBuf {
        test_home(&self.root).join("config.toml")
    }

    fn config(&self) -> String {
        std::fs::read_to_string(self.home_file()).unwrap_or_default()
    }

    /// Opens the detail pane of `id` from the list.
    async fn pane(&mut self, id: &str) -> Vec<Event> {
        self.command("provider", "").await;
        self.menu("provider", id, "enter", None).await
    }

    /// Types `key` into the hidden prompt a step of the dialog opened; `events` hold that step's output.
    async fn type_key(&mut self, events: &[Event], key: &str) -> Vec<Event> {
        let (menu, row, press) = events
            .iter()
            .find_map(|e| match e {
                Event::Menu { menu, rows, keys, selected, .. } => keys
                    .iter()
                    .find(|k| k.prompt.as_ref().is_some_and(|p| p.secret))
                    .map(|k| (menu.clone(), selected.clone().or_else(|| rows.first().map(|r| r.key.clone())), k.key.clone())),
                _ => None,
            })
            .expect("a hidden key prompt");
        self.menu(&menu, &row.unwrap_or_default(), &press, Some(key)).await
    }

    async fn finish(mut self) {
        self.front.ops.send(Op::Shutdown).await.unwrap();
        until(&mut self.front, |e| matches!(e, Event::SessionEnded)).await;
        self.handle.wait().await.unwrap();
    }
}

fn lines(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Text { kind: TextKind::Finding, text, done: true } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn errors(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            Event::Error { message } => Some(message.clone()),
            _ => None,
        })
        .collect()
}

fn reload_count(events: &[Event]) -> usize {
    lines(events).iter().filter(|l| *l == "applies now").count()
}

/// One menu event, flattened.
struct View {
    title: String,
    columns: Vec<String>,
    /// Row key, cells and whether the row is dim.
    rows: Vec<(String, Vec<String>, bool)>,
    footer: String,
    search: Option<(String, String)>,
}

fn view(events: &[Event], id: &str) -> View {
    for event in events {
        if let Event::Menu { menu, title, columns, rows, footer, search, .. } = event
            && menu == id
        {
            return View {
                title: title.clone(),
                columns: columns.clone(),
                rows: rows.iter().map(|r| (r.key.clone(), r.cells.clone(), r.dim)).collect(),
                footer: footer.clone().unwrap_or_default(),
                search: search.as_ref().map(|s| (s.query.clone(), s.hint.clone())),
            };
        }
    }
    panic!("no {id} menu: {events:?}");
}

impl View {
    /// The key of the row whose first cell is `name`.
    fn row_of(&self, name: &str) -> String {
        self.rows
            .iter()
            .find(|(_, cells, _)| cells.first().is_some_and(|c| c == name))
            .map(|(key, _, _)| key.clone())
            .unwrap_or_else(|| panic!("no row {name}: {:?}", self.rows))
    }

    fn cells_of(&self, name: &str) -> Vec<String> {
        self.rows.iter().find(|(_, cells, _)| cells.first().is_some_and(|c| c == name)).map(|(_, c, _)| c.clone()).unwrap()
    }
}

// ---- the list ----

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_list_has_search_and_connected_first() {
    let mut s = Session::new(&[]).await;
    s.vault.put("openai", DEFAULT_KEY, "sk-openai-fixture-1");
    s.vault.put("anthropic", DEFAULT_KEY, "sk-anthropic-fixture-2");
    let opened = s.command("provider", "").await;
    let list = view(&opened, "provider");
    assert_eq!(list.columns, ["provider", "state", "key", "last check"]);
    assert_eq!(list.search, Some((String::new(), "search providers".to_string())));
    assert!(list.footer.contains("keys are shown by their 8-character tag; changes apply to the next request"), "{}", list.footer);
    assert!(list.footer.contains("decision sources: /providers-decisions"), "{}", list.footer);
    // Connected providers (a stored key, an environment key or a local one) first, in catalogue order; the rest dim.
    let catalogue = teff_provider::catalogue::embedded();
    let connected = |id: &str, local: bool| local || id == "openai" || id == "anthropic";
    let mut want: Vec<String> = catalogue.providers.iter().filter(|p| connected(&p.id, p.local)).map(|p| p.id.clone()).collect();
    let up_front = want.len();
    want.extend(catalogue.providers.iter().filter(|p| !connected(&p.id, p.local)).map(|p| p.id.clone()));
    let got: Vec<String> = list.rows.iter().map(|(_, cells, _)| cells[0].clone()).collect();
    assert_eq!(got, want);
    for (i, (_, cells, dim)) in list.rows.iter().enumerate() {
        assert_eq!(*dim, i >= up_front, "{}", cells[0]);
        if i >= up_front {
            assert_eq!(cells[1], NOT_CONNECTED, "{}", cells[0]);
            assert_eq!(cells[2], "-", "{}", cells[0]);
        } else {
            assert_ne!(cells[1], NOT_CONNECTED, "{}", cells[0]);
        }
    }
    s.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_list_shows_name_and_tag_never_the_key() {
    const KEY: &str = "sk-secret-1";
    let mut s = Session::new(&[]).await;
    s.vault.put("openai", DEFAULT_KEY, KEY);
    let opened = s.command("provider", "").await;
    let list = view(&opened, "provider");
    assert_eq!(list.cells_of("openai")[2], format!("default {}", tag_of(KEY)));
    assert!(!format!("{opened:?}").contains(KEY), "the key never reaches the front end");
    // The CLI form prints the same text in its key column.
    std::fs::write(s.home_file(), "[providers.openai]\nkey_env = \"OPENAI_API_KEY\"\n").unwrap();
    let listed = lines(&s.command("provider", "list").await);
    assert!(listed.iter().any(|l| l.starts_with("openai") && l.contains(&format!("default {}", tag_of(KEY)))), "{listed:?}");
    assert!(!listed.iter().any(|l| l.contains(KEY)), "{listed:?}");
    s.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_environment_key_wins_and_lists_no_names() {
    const ENV_KEY: &str = "sk-env-fixture-0001";
    const STORED: &str = "sk-stored-fixture-0002";
    let mut s = Session::new(&[("OPENAI_API_KEY", ENV_KEY)]).await;
    s.vault.put("openai", "work", STORED);
    let opened = s.command("provider", "").await;
    assert_eq!(view(&opened, "provider").cells_of("openai")[2], "env OPENAI_API_KEY");
    let pane = s.pane("openai").await;
    let detail = view(&pane, "provider-edit");
    assert!(detail.rows.iter().all(|(_, cells, _)| cells[0] != "work"), "{:?}", detail.rows);
    for events in [&opened, &pane] {
        let text = format!("{events:?}");
        assert!(!text.contains(ENV_KEY) && !text.contains(STORED), "a key reached the front end");
    }
    s.finish().await;
}

// ---- the detail pane ----

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_detail_lists_named_keys_with_active_marker() {
    let mut s = Session::new(&[]).await;
    s.vault.put("openai", DEFAULT_KEY, "sk-first-fixture-0001");
    s.vault.put("openai", "work", "sk-second-fixture-0002");
    s.vault.set_active("openai", "work").unwrap();
    let pane = s.pane("openai").await;
    let detail = view(&pane, "provider-edit");
    assert_eq!(detail.title, "openai");
    let cells: Vec<Vec<String>> = detail.rows.iter().map(|(_, cells, _)| cells.clone()).collect();
    assert_eq!(
        cells,
        vec![
            vec!["default".to_string(), tag_of("sk-first-fixture-0001"), String::new()],
            vec!["work".to_string(), tag_of("sk-second-fixture-0002"), "active".to_string()],
        ]
    );
    s.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_enter_switches_key_and_says_one_line() {
    let mut s = Session::new(&[]).await;
    s.vault.put("openai", DEFAULT_KEY, "sk-first-fixture-0001");
    s.vault.put("openai", "work", "sk-second-fixture-0002");
    let pane = view(&s.pane("openai").await, "provider-edit");
    let switched = s.menu("provider-edit", &pane.row_of("work"), "enter", None).await;
    assert_eq!(s.vault.active("openai"), "work");
    assert_eq!(reload_count(&switched), 1, "{switched:?}");
    let want = format!(
        "keys: openai now uses key work ({}); a key on another account starts the prompt cache again",
        tag_of("sk-second-fixture-0002")
    );
    let said: Vec<String> = lines(&switched).into_iter().filter(|l| l.starts_with("keys:")).collect();
    assert_eq!(said, vec![want]);
    assert!(!format!("{switched:?}").contains("sk-second-fixture-0002"));
    s.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_enter_on_the_active_key_is_silent() {
    let mut s = Session::new(&[]).await;
    s.vault.put("openai", DEFAULT_KEY, "sk-first-fixture-0001");
    s.vault.put("openai", "work", "sk-second-fixture-0002");
    let pane = view(&s.pane("openai").await, "provider-edit");
    let again = s.menu("provider-edit", &pane.row_of("default"), "enter", None).await;
    assert_eq!(s.vault.active("openai"), "default");
    assert!(lines(&again).iter().all(|l| !l.starts_with("keys:")), "{again:?}");
    assert_eq!(reload_count(&again), 0, "{again:?}");
    assert!(errors(&again).is_empty(), "{again:?}");
    s.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_add_key_with_name_stores_it_and_checks() {
    const FIRST: &str = "sk-first-fixture-0001";
    const SECOND: &str = "sk-second-fixture-0002";
    let mut s = Session::new(&[]).await;
    // The list `a` flow: the first key is named default and becomes active.
    s.command("provider", "").await;
    let asked = s.menu("provider", "", "a", Some("mine http://127.0.0.2:1/v1 chat_completions")).await;
    let added = s.type_key(&asked, FIRST).await;
    assert_eq!(s.vault.calls(), vec![("mine".to_string(), DEFAULT_KEY.to_string())]);
    assert_eq!(s.vault.active("mine"), DEFAULT_KEY);
    assert!(lines(&added).iter().any(|l| l.starts_with("Check")), "the provider is checked: {added:?}");
    assert!(!format!("{asked:?}{added:?}").contains(FIRST), "the key is never echoed");
    // The pane `k` flow: a name, then the key typed hidden; the new key is not active.
    let pane = view(&s.pane("mine").await, "provider-edit");
    let named = s.menu("provider-edit", &pane.row_of(DEFAULT_KEY), "k", Some("work")).await;
    let stored = s.type_key(&named, SECOND).await;
    assert_eq!(
        s.vault.calls(),
        vec![("mine".to_string(), DEFAULT_KEY.to_string()), ("mine".to_string(), "work".to_string())]
    );
    assert_eq!(s.vault.names("mine"), ["default", "work"]);
    assert_eq!(s.vault.active("mine"), DEFAULT_KEY);
    assert!(lines(&stored).iter().any(|l| l.starts_with("Check")), "the provider is checked: {stored:?}");
    assert!(!format!("{named:?}{stored:?}").contains(SECOND), "the key is never echoed");
    s.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_invalid_or_duplicate_name_is_refused() {
    let mut s = Session::new(&[]).await;
    std::fs::write(s.home_file(), MOCK).unwrap();
    s.vault.put("mine", DEFAULT_KEY, "sk-first-fixture-0001");
    for name in ["a b", "", DEFAULT_KEY] {
        let pane = view(&s.pane("mine").await, "provider-edit");
        let mut events = s.menu("provider-edit", &pane.row_of(DEFAULT_KEY), "k", Some(name)).await;
        // A dialog that asks for the key before it checks the name must still refuse.
        if events.iter().any(|e| matches!(e, Event::Menu { keys, .. } if keys.iter().any(|k| k.prompt.as_ref().is_some_and(|p| p.secret)))) {
            let more = s.type_key(&events, "sk-refused-fixture-9999").await;
            events.extend(more);
        }
        assert_eq!(errors(&events).len(), 1, "{name:?}: {events:?}");
        assert!(s.vault.calls().is_empty(), "{name:?}: nothing was stored");
        assert_eq!(s.vault.names("mine"), ["default"], "{name:?}");
        assert!(!format!("{events:?}").contains("sk-refused-fixture-9999"));
    }
    s.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_delete_asks_and_promotes() {
    let mut s = Session::new(&[]).await;
    std::fs::write(s.home_file(), MOCK).unwrap();
    s.vault.put("mine", DEFAULT_KEY, "sk-first-fixture-0001");
    s.vault.put("mine", "work", "sk-second-fixture-0002");
    // n removes nothing.
    let pane = view(&s.pane("mine").await, "provider-edit");
    s.menu("provider-edit", &pane.row_of(DEFAULT_KEY), "d", Some("n")).await;
    assert_eq!(s.vault.names("mine"), ["default", "work"]);
    // y removes the active key and the first one left becomes active.
    let pane = view(&s.pane("mine").await, "provider-edit");
    s.menu("provider-edit", &pane.row_of(DEFAULT_KEY), "d", Some("y")).await;
    assert_eq!(s.vault.names("mine"), ["work"]);
    assert_eq!(s.vault.active("mine"), "work");
    // Deleting the last key removes the provider's entry.
    let pane = view(&s.pane("mine").await, "provider-edit");
    s.menu("provider-edit", &pane.row_of("work"), "d", Some("y")).await;
    assert!(s.vault.names("mine").is_empty());
    assert_eq!(s.vault.get("mine"), None);
    s.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_cache_warning_only_with_two_keys_and_quota_note_only_for_google() {
    let mut s = Session::new(&[]).await;
    for (id, google) in [("openai", false), ("google", true)] {
        s.vault.put(id, DEFAULT_KEY, "sk-first-fixture-0001");
        let one = view(&s.pane(id).await, "provider-edit").footer;
        assert!(one.contains(DEFAULT_NOTE), "{id}: {one}");
        assert!(!one.contains(CACHE_WARNING), "{id} with one key: {one}");
        assert_eq!(one.contains(QUOTA_NOTE), google, "{id}: {one}");
        s.vault.put(id, "work", "sk-second-fixture-0002");
        let two = view(&s.pane(id).await, "provider-edit").footer;
        assert!(two.contains(CACHE_WARNING), "{id} with two keys: {two}");
        assert_eq!(two.contains(QUOTA_NOTE), google, "{id}: {two}");
    }
    s.finish().await;
}

// ---- custom providers, the command and the module comment ----

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_custom_provider_formats() {
    let mut s = Session::new(&[]).await;
    s.command("provider", "").await;
    let asked = s.menu("provider", "", "a", Some("my http://127.0.0.1:1/v1 decisions")).await;
    assert!(errors(&asked).is_empty(), "{asked:?}");
    s.type_key(&asked, "sk-fixture-decisions-0001").await;
    assert!(s.config().contains("format = \"decisions\""), "{}", s.config());
    for (id, format) in [("c1", "chat_completions"), ("c2", "responses"), ("c3", "messages"), ("c4", "gemini")] {
        let events = s.menu("provider", "", "a", Some(&format!("{id} http://127.0.0.1:1/v1 {format}"))).await;
        assert!(errors(&events).is_empty(), "{format}: {events:?}");
        assert!(events.iter().any(|e| matches!(e, Event::Menu { .. })), "{format}: {events:?}");
    }
    let refused = errors(&s.menu("provider", "", "a", Some("c5 http://127.0.0.1:1/v1 grpc")).await);
    assert_eq!(refused.len(), 1, "{refused:?}");
    for word in ["chat_completions", "responses", "messages", "gemini", "decisions"] {
        assert!(refused[0].contains(word), "{word} is named: {refused:?}");
    }
    s.finish().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn t44_10_provider_command_alias_and_cli_forms() {
    let mut s = Session::new(&[]).await;
    let dir = tempfile::tempdir().unwrap();
    let spec_of = provider_over(TeffHome::at(dir.path().join("home")), dir.path().to_path_buf(), s.vault.clone(), &[]);
    assert_eq!(spec_of.spec().aliases, ["providers"]);
    assert_eq!(spec_of.spec().usage, "/providers [list | add <id> [base-url format] | edit <id> | check [id] | remove <id>]");
    std::fs::write(s.home_file(), MOCK).unwrap();
    s.vault.put("mine", DEFAULT_KEY, "sk-first-fixture-0001");
    let by_name = lines(&s.command("provider", "list").await);
    let by_alias = lines(&s.command("providers", "list").await);
    assert_eq!(by_name, by_alias);
    assert!(by_alias.iter().any(|l| l.starts_with("mine")), "{by_alias:?}");
    assert!(!by_alias.iter().any(|l| l.contains("sk-first-fixture-0001")));
    let checked = lines(&s.command("provider", "check mine").await);
    assert!(checked.iter().any(|l| l.starts_with("fail")), "{checked:?}");
    let removed = s.command("provider", "rm mine").await;
    assert_eq!(reload_count(&removed), 1, "{removed:?}");
    assert!(!s.config().contains("[providers.mine]"));
    assert!(s.vault.names("mine").is_empty());
    s.finish().await;
}

#[test]
fn t44_10_stale_comment_is_corrected() {
    let source = include_str!("../cmd/provider.rs");
    let head: Vec<&str> = source.lines().take(5).collect();
    assert_eq!(
        head[3].trim_end(),
        "//! Keys live in the environment or the OS keychain; when the keychain refuses, the key goes to a file with mode 0600 and the command says so."
    );
    assert!(head.iter().all(|l| !l.contains("nothing here writes one to a file")), "{head:?}");
}
