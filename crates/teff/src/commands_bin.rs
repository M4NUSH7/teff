//! The slash commands that need the binary's own code: `/doctor` and `/provider`. Registered
//! through `SessionOptions::builder` (see `launch.rs`).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use teff_core::commands::{
    Command, CommandSpec, Registry, applied, close_menu, complain, menu_key, menu_key_prompt,
    menu_row, open_menu, say, say_sections,
};
use teff_core::config::TeffHome;
use teff_core::engine::{CommandCx, EngineBuilder};
use teff_core::protocol::{Event, Menu, MenuAct, MenuPrompt, RowMark, TextKind};
use teff_provider::keys::{self, DEFAULT_KEY, Secret, valid_name};
use teff_provider::probe;
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;

use crate::cmd::doctor::{DoctorContext, default_checks};
use crate::provider_cmd::{
    Ctx, Deps, DialogRow, FormatArg, Keychain, OsKeychain, ProviderCommand, Ui, add_key,
    add_section, check_text, checked, dialog_rows, env_key_var, execute, is_default, key_tail,
    provider_rows, set_base_url, set_key_env, ProviderRow,
};

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type Chain = Arc<dyn Keychain + Send + Sync>;

/// Adds `/doctor` and `/provider` to the registry that `commands::install` created.
pub fn register(b: &mut EngineBuilder, home: TeffHome, launch: PathBuf) {
    let registry = b
        .get::<Registry>()
        .expect("commands::install runs before the binary's commands");
    registry.register(Arc::new(Doctor::new(home.clone(), launch.clone())));
    registry.register(Arc::new(Provider::new(
        home,
        launch,
        Arc::new(OsKeychain),
        Arc::new(|name| std::env::var(name).ok()),
    )));
}

// ---- /doctor ----

pub struct Doctor {
    spec: CommandSpec,
    home: TeffHome,
    launch: PathBuf,
}

impl Doctor {
    pub fn new(home: TeffHome, launch: PathBuf) -> Self {
        Doctor {
            spec: CommandSpec::new("doctor", "Check the installation and project", "/doctor"),
            home,
            launch,
        }
    }
}

/// `/doctor`'s sections, in order; a check not named in [`doctor_group`] goes under `other`.
const DOCTOR_GROUPS: [&str; 5] = ["installation", "configuration", "providers", "project", "other"];

fn doctor_group(check: &str) -> usize {
    match check {
        "binary" | "layout" | "rtk" => 0,
        "config" | "trust" | "roles" => 1,
        c if c.starts_with("provider") => 2,
        "git" => 3,
        _ => 4,
    }
}

/// The check results, one line each, under their section titles (empty sections left out).
pub fn doctor_groups(ctx: &DoctorContext) -> Vec<(String, Vec<String>)> {
    let mut groups: Vec<(String, Vec<String>)> =
        DOCTOR_GROUPS.iter().map(|g| ((*g).to_string(), Vec::new())).collect();
    for check in default_checks() {
        let group = doctor_group(check.name());
        for r in check.check(ctx) {
            groups[group].1.push(format!("{:<4}  {:<10}  {}", r.status, r.name, r.detail));
        }
    }
    groups.retain(|(_, lines)| !lines.is_empty());
    groups
}

impl Command for Doctor {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, _args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let ctx = DoctorContext {
                home: self.home.clone(),
                launch: self.launch.clone(),
                deep: false,
            };
            match tokio::task::spawn_blocking(move || doctor_groups(&ctx)).await {
                Ok(groups) => say_sections(cx, &groups).await,
                Err(e) => complain(cx, &format!("the checks failed to run: {e}")),
            }
        })
    }
}

// ---- /provider ----

pub struct Provider {
    spec: CommandSpec,
    home: TeffHome,
    launch: PathBuf,
    keychain: Chain,
    env: EnvFn,
}

const ADD_MENU: &str = "provider-add";
/// A named key typed for one provider.
const KEY_MENU: &str = "provider-key";
/// The catalogue picker of the add flow.
const PICK_MENU: &str = "provider-pick";
/// Every catalogue provider and every configured custom one, connected first.
const PROVIDER_MENU: &str = "provider";
/// One provider's named keys; a custom provider's key source and base URL too.
const EDIT_MENU: &str = "provider-edit";

const CACHE_WARNING: &str = "a key on another account starts the prompt cache again";
const FORMAT_WORDS: &str = "chat_completions, responses, messages, gemini, decisions";

impl Provider {
    pub fn new(home: TeffHome, launch: PathBuf, keychain: Chain, env: EnvFn) -> Self {
        let mut spec = CommandSpec::new(
            "provider",
            "Add, edit, check or remove model providers",
            "/providers [list | add <id> [base-url format] | edit <id> | check [id] | remove <id>]",
        )
        .with_args(&["list", "add", "edit", "check", "remove", "rm"]);
        spec.aliases = vec!["providers".into()];
        Provider {
            spec,
            home,
            launch,
            keychain,
            env,
        }
    }

    /// Runs `f` with the `teff provider` context on a blocking thread; its lines go to the
    /// transcript, the key (if it asks for one) is `key`.
    async fn with_deps<R: Send + 'static>(
        &self,
        events: Sender<Event>,
        key: Option<String>,
        f: impl FnOnce(&Ctx, &Deps<'_>) -> R + Send + 'static,
    ) -> Result<R, String> {
        let (home, launch) = (self.home.clone(), self.launch.clone());
        let (keychain, env) = (self.keychain.clone(), self.env.clone());
        tokio::task::spawn_blocking(move || {
            let ui = EventUi {
                events,
                key: Mutex::new(key),
            };
            let ctx = Ctx { home, launch };
            let env = |name: &str| env(name);
            let deps = Deps {
                ui: &ui,
                keychain: &*keychain,
                env: &env,
            };
            f(&ctx, &deps)
        })
        .await
        .map_err(|e| format!("the provider command failed: {e}"))
    }

    /// Runs a `teff provider` command in-process.
    async fn execute(
        &self,
        events: Sender<Event>,
        cmd: ProviderCommand,
        key: Option<String>,
    ) -> Result<bool, String> {
        let runtime = tokio::runtime::Handle::current();
        self.with_deps(events, key, move |ctx, deps| runtime.block_on(execute(ctx, deps, cmd)))
            .await?
    }
}

/// `Ui` over the protocol: lines become findings, the key was typed in a menu prompt.
struct EventUi {
    events: Sender<Event>,
    key: Mutex<Option<String>>,
}

impl EventUi {
    /// Runs inside `Runtime::block_on` on a blocking thread, where `blocking_send` would
    /// panic: retry `try_send` until there is room or the front end is gone.
    fn send(&self, text: &str) {
        let mut event = Event::Text {
            kind: TextKind::Finding,
            text: text.to_string(),
            done: true,
        };
        loop {
            match self.events.try_send(event) {
                Ok(()) | Err(TrySendError::Closed(_)) => return,
                Err(TrySendError::Full(back)) => {
                    event = back;
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
    }
}

impl Ui for EventUi {
    fn interactive(&self) -> bool {
        true
    }

    fn line(&self, _prompt: &str) -> Option<String> {
        None
    }

    fn secret(&self, _prompt: &str) -> Option<String> {
        self.key.lock().unwrap_or_else(|p| p.into_inner()).take()
    }

    fn say(&self, text: &str) {
        self.send(text);
    }

    fn warn(&self, text: &str) {
        self.send(text);
    }
}

/// A `Ui` that says nothing: the add flow reports a check in one sentence of its own.
struct Mute;

impl Ui for Mute {
    fn interactive(&self) -> bool {
        true
    }

    fn line(&self, _prompt: &str) -> Option<String> {
        None
    }

    fn secret(&self, _prompt: &str) -> Option<String> {
        None
    }

    fn say(&self, _text: &str) {}

    fn warn(&self, _text: &str) {}
}

/// What the detail pane shows of one provider.
struct Pane {
    default: bool,
    /// The variable whose value wins over every stored key.
    env: Option<String>,
    /// Each stored key's name and tag, in the order they were added; empty when `env` wins.
    named: Vec<(String, String)>,
    active: String,
    /// The configured section's row; `None` for a catalogue provider that is not configured.
    row: Option<ProviderRow>,
    source: String,
    last: String,
    base_url: String,
    tail: Option<String>,
}

/// The tag of a stored key, `-` when it cannot be read.
fn tag_of(deps: &Deps<'_>, id: &str, name: &str) -> String {
    deps.keychain
        .get_named(id, name)
        .map_or_else(|| "-".to_string(), |key| keys::tag(&Secret::new(key)))
}

/// A key name for `wanted`: empty means `default` for a provider with no key yet.
fn key_name(wanted: &str, existing: &[String]) -> Result<String, String> {
    let wanted = wanted.trim();
    if wanted.is_empty() {
        return if existing.is_empty() {
            Ok(DEFAULT_KEY.to_string())
        } else {
            Err("a key name is needed because the provider already has a key; next: type a name such as work".to_string())
        };
    }
    if !valid_name(wanted) {
        return Err(format!("`{wanted}` is not a usable key name; next: use 1 to 32 letters, digits, - and _"));
    }
    if existing.iter().any(|n| n == wanted) {
        return Err(format!("a key named {wanted} already exists; next: choose another name, or delete that key first"));
    }
    Ok(wanted.to_string())
}

impl Provider {
    /// Runs a command; `true` when it changed nothing it could not (a check that failed
    /// still wrote its results).
    async fn report(&self, cx: &mut CommandCx<'_>, cmd: ProviderCommand, key: Option<String>) -> bool {
        let events = cx.events().clone();
        match self.execute(events, cmd, key).await {
            Ok(_) => true,
            Err(e) => {
                complain(cx, &e);
                false
            }
        }
    }

    /// The provider rows of the list: every catalogue provider and every configured custom one.
    async fn rows(&self, events: Sender<Event>) -> Result<Vec<DialogRow>, String> {
        self.with_deps(events, None, dialog_rows).await?
    }

    /// The list menu: every provider, the connected ones first.
    // [SOT:providers:dialog] The list and its detail pane: one dialog, one action per key press.
    async fn open(&self, cx: &mut CommandCx<'_>, selected: Option<String>) {
        let rows = match self.rows(cx.events().clone()).await {
            Ok(r) => r,
            Err(e) => return complain(cx, &e),
        };
        let catalogue = probe::effective_catalogue(&self.home.cache());
        let key = menu_key_prompt(
            "k",
            "key",
            MenuPrompt {
                label: "API key for {cell:0} (hidden)".into(),
                initial: String::new(),
                secret: true,
                ..MenuPrompt::default()
            },
        );
        let remove = menu_key_prompt(
            "x",
            "remove",
            MenuPrompt {
                label: "remove {cell:0} and its keychain entry? (y/n)".into(),
                initial: String::new(),
                secret: false,
                ..MenuPrompt::default()
            },
        );
        // [SOT:tui:provider-row] A provider row: its name and one state word.
        let rows: Vec<_> = rows
            .into_iter()
            .map(|r| {
                let name = catalogue.provider(&r.id).map_or_else(|| r.id.clone(), |p| p.name.clone());
                let state = if r.state == "local" {
                    "local"
                } else if !r.connected {
                    "no key"
                } else if r.last.starts_with("failed") {
                    "key not accepted"
                } else {
                    "connected"
                };
                let (group, mark) = if r.connected { ("Connected", RowMark::On) } else { ("Available", RowMark::None) };
                let mut row = menu_row(&r.id, vec![name, state.to_string()]);
                row.dim = !r.connected;
                row.group = Some(group.into());
                row.mark = mark;
                row
            })
            .collect();
        open_menu(
            cx,
            "provider",
            Menu {
                menu: PROVIDER_MENU.into(),
                title: "Providers".into(),
                columns: vec!["provider".into(), "state".into()],
                rows,
                keys: vec![menu_key("enter", "open"), key, menu_key("a", "add"), remove, menu_key("esc", "close")],
                footer: Some("changes apply to the next request; decision sources: /providers-decisions".into()),
                selected,
                ..Menu::default()
            },
        );
    }

    /// What the detail pane needs of `id`; `None` when it is neither in the catalogue nor configured.
    async fn pane(&self, events: Sender<Event>, id: &str) -> Result<Option<Pane>, String> {
        let id = id.to_string();
        self.with_deps(events, None, move |ctx, deps| -> Result<Option<Pane>, String> {
            let row = provider_rows(ctx, deps)?.into_iter().find(|r| r.id == id);
            let default = row.as_ref().map_or_else(|| is_default(&ctx.home, &id), |r| r.default);
            if !default && row.is_none() {
                return Ok(None);
            }
            let dialog = dialog_rows(ctx, deps)?.into_iter().find(|r| r.id == id);
            let catalogue = probe::effective_catalogue(&ctx.home.cache());
            let env = env_key_var(ctx, deps.env, &id);
            let (named, active) = if env.is_some() {
                (Vec::new(), String::new())
            } else {
                let named: Vec<(String, String)> = deps
                    .keychain
                    .names(&id)
                    .into_iter()
                    .map(|name| {
                        let tag = tag_of(deps, &id, &name);
                        (name, tag)
                    })
                    .collect();
                (named, deps.keychain.active(&id))
            };
            let source = match &row {
                Some(r) => r.source.clone(),
                None => match dialog.as_ref() {
                    Some(d) if d.key.starts_with("env ") => d.key.clone(),
                    Some(d) if d.key == "-" => {
                        if d.state == "local" { "none needed".to_string() } else { "missing".to_string() }
                    }
                    Some(_) => "keychain".to_string(),
                    None => "missing".to_string(),
                },
            };
            let last = row
                .as_ref()
                .map(|r| r.last.clone())
                .or_else(|| dialog.as_ref().map(|d| d.last.clone()))
                .unwrap_or_else(|| "never checked".to_string());
            let base_url = row
                .as_ref()
                .map(|r| r.base_url.clone())
                .filter(|u| !u.is_empty())
                .or_else(|| catalogue.provider(&id).map(|p| p.base_url.clone()))
                .unwrap_or_default();
            let tail = if let Some(var) = &env {
                (deps.env)(var).map(|key| key_tail(&key))
            } else {
                deps.keychain.get(&id).map(|key| key_tail(&key))
            };
            Ok(Some(Pane {
                default,
                env,
                named,
                active,
                row,
                source,
                last,
                base_url,
                tail,
            }))
        })
        .await?
    }

    /// The detail pane of one provider: its named keys; a custom provider's key source and base URL too.
    // [SOT:providers:dialog] The detail pane: one row per named key, one action per key press.
    async fn open_edit(&self, cx: &mut CommandCx<'_>, id: &str, selected: Option<String>) {
        let pane = match self.pane(cx.events().clone(), id).await {
            Ok(Some(p)) => p,
            Ok(None) => {
                return complain(cx, &format!("provider `{id}` is not configured; next: add it with teff provider add {id}"));
            }
            Err(e) => return complain(cx, &e),
        };
        let mut rows: Vec<_> = pane
            .named
            .iter()
            .map(|(name, tag)| {
                let state = if *name == pane.active { "active" } else { "" };
                menu_row(&format!("{id} {name}"), vec![name.clone(), tag.clone(), state.into()])
            })
            .collect();
        match &pane.env {
            Some(var) => {
                let tag = pane.row.as_ref().map_or_else(|| "-".to_string(), |r| r.masked.clone());
                rows.push(menu_row(&format!("{id} #env"), vec![format!("env {var}"), tag, "active".into()]));
            }
            None if rows.is_empty() => rows.push(menu_row(&format!("{id} #none"), vec!["no key".into(), "-".into(), String::new()])),
            None => {}
        }
        let mut notes: Vec<String> = Vec::new();
        if let Some(var) = &pane.env {
            notes.push(format!("the key comes from {var}; stored keys are not used"));
        }
        let key_env = pane.row.as_ref().and_then(|r| r.key_env.clone());
        let base_url = pane.base_url.clone();
        let var = key_env.clone().unwrap_or_else(|| "-".into());
        notes.push(format!("key: {}; last check: {}", pane.source, pane.last));
        if let Some(tail) = &pane.tail {
            notes.push(format!("last four: {tail}"));
        }
        if !base_url.is_empty() {
            notes.push(format!("base URL: {base_url}"));
        }
        // [SOT:catalogue:default] A default provider's address is fixed: its pane is its keys.
        if pane.default {
            notes.push("default provider: its address cannot be changed".into());
        } else {
            rows.push(menu_row(&format!("{id} #key_env"), vec!["key source".into(), var.clone(), String::new()]));
            rows.push(menu_row(&format!("{id} #base_url"), vec!["base URL".into(), base_url.clone(), String::new()]));
            if pane.env.is_none() {
                notes.push(format!("the key is read from {var} first, then the keychain"));
            }
        }
        if id == "google" || id.starts_with("google-") {
            notes.push("quota is per Google project, not per key".into());
        }
        if pane.named.len() >= 2 {
            notes.push(CACHE_WARNING.into());
        }
        let mut keys = vec![
            menu_key("enter", "use key"),
            menu_key_prompt(
                "k",
                "add key",
                MenuPrompt {
                    label: "key name".into(),
                    initial: String::new(),
                    secret: false,
                    ..MenuPrompt::default()
                },
            ),
            menu_key_prompt(
                "d",
                "delete key",
                MenuPrompt {
                    label: "delete key {cell:0}? (y/n)".into(),
                    initial: String::new(),
                    secret: false,
                    ..MenuPrompt::default()
                },
            ),
            menu_key("c", "check"),
        ];
        if !pane.default {
            keys.push(menu_key_prompt(
                "v",
                "key source",
                MenuPrompt {
                    label: "environment variable name".into(),
                    initial: key_env.unwrap_or_default(),
                    secret: false,
                    ..MenuPrompt::default()
                },
            ));
            keys.push(menu_key_prompt(
                "u",
                "base URL",
                MenuPrompt {
                    label: "base URL".into(),
                    initial: base_url,
                    secret: false,
                    ..MenuPrompt::default()
                },
            ));
        }
        keys.push(menu_key("esc", "back"));
        open_menu(
            cx,
            "provider",
            Menu {
                menu: EDIT_MENU.into(),
                title: id.to_string(),
                columns: vec!["key".into(), "tag".into(), "state".into()],
                rows,
                keys,
                footer: Some(notes.join("; ")),
                selected,
                ..Menu::default()
            },
        );
    }

    /// The add flow: a secret key prompt for `spec` (`id`, or `id base-url format`); when a
    /// key variable of the provider is set, Enter uses it and `k` types another key.
    async fn open_add(&self, cx: &mut CommandCx<'_>, spec: &str) {
        let words: Vec<&str> = spec.split_whitespace().collect();
        let (id, key) = match words.as_slice() {
            [id] => (*id, (*id).to_string()),
            [id, url, format] => {
                if FormatArg::parse(format).is_none() {
                    return complain(
                        cx,
                        &format!("unknown wire format `{format}`; next: use one of {FORMAT_WORDS}"),
                    );
                }
                if is_default(&self.home, id) {
                    return complain(cx, &format!("{id} is a default provider; its address cannot be changed; next: add your own endpoint under another id"));
                }
                (*id, format!("{id} {url} {format}"))
            }
            _ => return complain(cx, &format!("usage: {}", self.spec.usage)),
        };
        let provider = id.to_string();
        let found = self
            .with_deps(cx.events().clone(), None, move |ctx, deps| env_key_var(ctx, deps.env, &provider))
            .await
            .ok()
            .flatten();
        let secret = MenuPrompt {
            label: "API key (hidden)".into(),
            initial: String::new(),
            secret: true,
            ..MenuPrompt::default()
        };
        let (keys, footer) = match found {
            Some(var) => (
                vec![
                    menu_key("enter", "use it"),
                    menu_key_prompt("k", "paste another key", secret),
                    menu_key("esc", "cancel"),
                ],
                format!("Found {var} in your environment; Enter uses it"),
            ),
            None => (
                vec![
                    menu_key_prompt("enter", "enter the key", secret),
                    menu_key("esc", "cancel"),
                ],
                "leave it empty to use the environment variable or the keychain".to_string(),
            ),
        };
        // The pending add is kept in the menu row: the id and, for a custom endpoint, its URL
        // and wire format as typed.
        open_menu(
            cx,
            "provider",
            Menu {
                menu: ADD_MENU.into(),
                title: format!("Add provider {id}"),
                columns: vec!["provider".into(), "key".into()],
                rows: vec![menu_row(&key, vec![id.to_string(), "(hidden)".into()])],
                keys,
                footer: Some(footer),
                selected: Some(key),
                ..Menu::default()
            },
        );
    }

    /// The catalogue picker of the add flow: a custom endpoint first, then every catalogue provider.
    fn open_pick(&self, cx: &CommandCx<'_>) {
        let catalogue = probe::effective_catalogue(&self.home.cache());
        let custom = MenuPrompt {
            label: "Provider id".into(),
            ..MenuPrompt::default()
        };
        let mut rows = vec![menu_row("custom", vec!["Custom endpoint".into()])];
        rows[0].prompt = Some(custom);
        // [SOT:tui:key-field] The hidden key field: the prompt of the chosen row, focused on Enter.
        let key = MenuPrompt {
            label: "API key (hidden)".into(),
            initial: String::new(),
            secret: true,
            ..MenuPrompt::default()
        };
        for p in &catalogue.providers {
            let mut row = menu_row(&p.id, vec![p.name.clone()]);
            row.prompt = Some(key.clone());
            rows.push(row);
        }
        open_menu(
            cx,
            "provider",
            Menu {
                menu: PICK_MENU.into(),
                title: "Add provider".into(),
                columns: vec!["provider".into()],
                rows,
                keys: vec![menu_key("enter", "choose"), menu_key("esc", "cancel")],
                footer: Some("pick a provider, then type its key; a custom endpoint asks for its address".into()),
                selected: Some("custom".into()),
                ..Menu::default()
            },
        );
    }

    /// Adds the provider section, stores the key, then reports the check in one sentence.
    async fn add_or_key(
        &self,
        cx: &mut CommandCx<'_>,
        id: &str,
        base_url: Option<String>,
        format: Option<FormatArg>,
        pasted: Option<String>,
    ) {
        let id = id.to_string();
        let reopen = id.clone();
        // The section, the key sentence, then one check sentence; the probe's own lines stay out.
        let runtime = tokio::runtime::Handle::current();
        let done = self
            .with_deps(cx.events().clone(), None, move |ctx, deps| -> Result<(), String> {
                add_section(ctx, deps, &id, base_url.as_deref(), format)?;
                let (sentence, stored) = add_key(ctx, deps, &id, pasted.as_deref())?;
                deps.ui.say(&sentence);
                let quiet = Deps { ui: &Mute, keychain: deps.keychain, env: deps.env };
                let found = runtime.block_on(checked(ctx, &quiet, &id));
                deps.ui.say(&check_text(&found, stored));
                Ok(())
            })
            .await
            .and_then(|r| r);
        match done {
            Ok(()) => {
                applied(cx);
                self.open(cx, Some(reopen)).await;
            }
            Err(e) => complain(cx, &e),
        }
    }

    async fn on_add(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        if !matches!(act.key.as_str(), "enter" | "k") {
            return;
        }
        let Some(row) = act.row.as_deref() else { return };
        close_menu(cx, &act.menu);
        let mut parts = row.split_whitespace();
        let id = parts.next().unwrap_or_default().to_string();
        let custom = match (parts.next(), parts.next()) {
            (Some(url), Some(format)) => FormatArg::parse(format).map(|f| (url.to_string(), f)),
            _ => None,
        };
        let (base_url, format) = custom.unzip();
        let pasted = act.input.clone().filter(|k| !k.trim().is_empty());
        self.add_or_key(cx, &id, base_url, format, pasted).await;
    }

    async fn on_pick(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        if act.key == "esc" {
            return self.open(cx, None).await;
        }
        let Some(row) = act.row.clone() else { return };
        if let Some(rest) = act.key.strip_prefix("custom|") {
            let mut parts = rest.split('|');
            let (Some(id), Some(url), Some(format)) = (parts.next(), parts.next(), parts.next()) else {
                return complain(cx, "a custom endpoint needs an id, a base URL and a format");
            };
            let Some(format) = FormatArg::parse(format) else {
                return complain(cx, &format!("unknown wire format `{format}`; next: use one of {FORMAT_WORDS}"));
            };
            close_menu(cx, &act.menu);
            self.add_or_key(cx, id, Some(url.to_string()), Some(format), act.input.clone()).await;
            return;
        }
        if !matches!(act.key.as_str(), "enter" | "k") {
            return;
        }
        close_menu(cx, &act.menu);
        self.add_or_key(cx, &row, None, None, act.input.clone()).await;
    }

    async fn on_list(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        match act.key.as_str() {
            "a" => self.open_pick(cx),
            "k" => {
                let Some(id) = act.row.clone() else { return };
                self.add_or_key(cx, &id, None, None, act.input.clone()).await;
            }
            "enter" => {
                let Some(id) = act.row.clone() else { return };
                self.open_edit(cx, &id, None).await;
            }
            "x" => {
                let Some(id) = act.row.clone() else { return };
                let yes = act
                    .input
                    .as_deref()
                    .is_some_and(|a| matches!(a.trim().to_ascii_lowercase().as_str(), "y" | "yes"));
                if !yes {
                    say(cx, &format!("kept {id}"));
                    return self.open(cx, Some(id)).await;
                }
                if self.report(cx, ProviderCommand::Rm { id, yes: true }, None).await {
                    applied(cx);
                }
                self.open(cx, None).await;
            }
            _ => {}
        }
    }

    /// `k` in the pane: the name is checked first, then the key is typed hidden.
    async fn ask_key(&self, cx: &mut CommandCx<'_>, id: &str, typed: &str) {
        let (target, wanted) = (id.to_string(), typed.to_string());
        let name = self
            .with_deps(cx.events().clone(), None, move |_ctx, deps| key_name(&wanted, &deps.keychain.names(&target)))
            .await
            .and_then(|r| r);
        let name = match name {
            Ok(name) => name,
            Err(e) => return complain(cx, &e),
        };
        let row = format!("{id} {name}");
        open_menu(
            cx,
            "provider",
            Menu {
                menu: KEY_MENU.into(),
                title: format!("Add key {name} to {id}"),
                columns: vec!["provider".into(), "key".into()],
                rows: vec![menu_row(&row, vec![id.to_string(), "(hidden)".into()])],
                keys: vec![
                    menu_key_prompt(
                        "enter",
                        "enter the key",
                        MenuPrompt {
                            label: "API key (hidden)".into(),
                            initial: String::new(),
                            secret: true,
                            ..MenuPrompt::default()
                        },
                    ),
                    menu_key("esc", "cancel"),
                ],
                footer: Some("the key is stored in the OS keychain; the active key is checked".into()),
                selected: Some(row),
                ..Menu::default()
            },
        );
    }

    /// The typed key of the `k` flow: stored under its name, then the provider is checked.
    async fn on_key(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some((id, name)) = act.row.as_deref().and_then(|r| r.split_once(' ')) else {
            return;
        };
        let (id, name) = (id.to_string(), name.to_string());
        if act.key == "esc" {
            return self.open_edit(cx, &id, None).await;
        }
        if act.key != "enter" {
            return;
        }
        close_menu(cx, &act.menu);
        let Some(key) = act.input.as_deref().map(str::trim).filter(|k| !k.is_empty()).map(str::to_string) else {
            return complain(cx, "no key entered; next: press k and paste the key");
        };
        let runtime = tokio::runtime::Handle::current();
        let (target, stored_name) = (id.clone(), name);
        let done = self
            .with_deps(cx.events().clone(), None, move |ctx, deps| -> Result<(), String> {
                add_section(ctx, deps, &target, None, None)?;
                let tag = keys::tag(&Secret::new(key.clone()));
                let stored = deps
                    .keychain
                    .set_named(&target, &stored_name, &Secret::new(key))
                    .map_err(|e| format!("{e}; store the key in an environment variable instead"))?;
                deps.ui.say(&format!("Key {stored_name} saved for {target} ({tag}), {}", stored.describe()));
                let quiet = Deps { ui: &Mute, keychain: deps.keychain, env: deps.env };
                let found = runtime.block_on(checked(ctx, &quiet, &target));
                deps.ui.say(&check_text(&found, true));
                let active = deps.keychain.active(&target);
                if active != stored_name {
                    deps.ui.say(&format!(
                        "Key {stored_name} is not checked: the check above used the active key {active}; next: press enter on it to switch, then c to check"
                    ));
                }
                Ok(())
            })
            .await
            .and_then(|r| r);
        match done {
            Ok(()) => {
                applied(cx);
                self.open_edit(cx, &id, None).await;
            }
            Err(e) => complain(cx, &e),
        }
    }

    /// `enter` in the pane: the row's key becomes the active one.
    // [SOT:providers:switch-key] The switch handler: set_active, one reload, one transcript line; the active key says nothing.
    async fn switch_key(&self, cx: &mut CommandCx<'_>, id: &str, name: &str) {
        if name.starts_with('#') {
            return;
        }
        let (target, key) = (id.to_string(), name.to_string());
        let done = self
            .with_deps(cx.events().clone(), None, move |_ctx, deps| -> Result<Option<String>, String> {
                if deps.keychain.active(&target) == key {
                    return Ok(None);
                }
                deps.keychain.set_active(&target, &key)?;
                Ok(Some(tag_of(deps, &target, &key)))
            })
            .await
            .and_then(|r| r);
        match done {
            Ok(None) => {}
            Ok(Some(tag)) => {
                say(cx, &format!("keys: {id} now uses key {name} ({tag}); {CACHE_WARNING}"));
                applied(cx);
                self.open_edit(cx, id, Some(format!("{id} {name}"))).await;
            }
            Err(e) => complain(cx, &e),
        }
    }

    /// `d` in the pane: after a yes, the row's key is deleted.
    async fn delete_key(&self, cx: &mut CommandCx<'_>, id: &str, name: &str, answer: Option<&str>) {
        if name.starts_with('#') {
            return;
        }
        let yes = answer.is_some_and(|a| matches!(a.trim().to_ascii_lowercase().as_str(), "y" | "yes"));
        if !yes {
            say(cx, &format!("kept key {name} of {id}"));
            return self.open_edit(cx, id, None).await;
        }
        let (target, key) = (id.to_string(), name.to_string());
        let done = self
            .with_deps(cx.events().clone(), None, move |_ctx, deps| deps.keychain.delete_named(&target, &key))
            .await
            .and_then(|r| r);
        match done {
            Ok(true) => {
                say(cx, &format!("removed key {name} of {id}"));
                applied(cx);
                self.open_edit(cx, id, None).await;
            }
            Ok(false) => complain(cx, &format!("{id} has no key named {name}")),
            Err(e) => complain(cx, &e),
        }
    }

    async fn on_edit(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some((id, tail)) = act.row.as_deref().and_then(|r| r.split_once(' ')) else {
            return;
        };
        let (id, tail) = (id.to_string(), tail.to_string());
        match act.key.as_str() {
            "esc" => self.open(cx, Some(id)).await,
            "enter" => self.switch_key(cx, &id, &tail).await,
            key if key == "key" || key.starts_with("key:") => {
                let wanted = key.strip_prefix("key:").unwrap_or("").trim();
                let name = if wanted.is_empty() { DEFAULT_KEY.to_string() } else { wanted.to_string() };
                if !valid_name(&name) {
                    return complain(cx, &format!("`{name}` is not a usable key name; next: use 1 to 32 letters, digits, - and _"));
                }
                let fake = MenuAct {
                    menu: KEY_MENU.into(),
                    row: Some(format!("{id} {name}")),
                    key: "enter".into(),
                    input: act.input.clone(),
                };
                self.on_key(&fake, cx).await;
            }
            "k" => {
                let Some(typed) = act.input.as_deref() else { return };
                self.ask_key(cx, &id, typed).await;
            }
            "d" => self.delete_key(cx, &id, &tail, act.input.as_deref()).await,
            "c" => {
                let target = id.clone();
                let ready = self
                    .with_deps(cx.events().clone(), None, move |ctx, deps| add_section(ctx, deps, &target, None, None))
                    .await
                    .and_then(|r| r);
                if let Err(e) = ready {
                    return complain(cx, &e);
                }
                let cmd = ProviderCommand::Check {
                    id: Some(id.clone()),
                    model: None,
                    refresh_catalogue: false,
                };
                if self.report(cx, cmd, None).await {
                    applied(cx);
                }
                self.open_edit(cx, &id, None).await;
            }
            "u" | "v" => self.set_field(act, cx, &id).await,
            _ => {}
        }
    }

    /// `v` and `u` in the pane of a custom provider: its key source and base URL.
    async fn set_field(&self, act: &MenuAct, cx: &mut CommandCx<'_>, id: &str) {
        if is_default(&self.home, id) {
            return complain(cx, &format!("{id} is a default provider; only its key can be changed; next: change the key with teff provider add {id}"));
        }
        let Some(input) = act.input.clone() else { return };
        let field = act.key.clone();
        let target = id.to_string();
        let done = self
            .with_deps(cx.events().clone(), None, move |ctx, _deps| match field.as_str() {
                "v" => set_key_env(ctx, &target, &input),
                "u" => set_base_url(ctx, &target, &input),
                _ => Err(String::new()),
            })
            .await
            .and_then(|r| r);
        match done {
            Ok(line) => {
                say(cx, &line);
                applied(cx);
                self.open_edit(cx, id, None).await;
            }
            Err(e) if e.is_empty() => {}
            Err(e) => complain(cx, &e),
        }
    }
}

impl Command for Provider {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let words: Vec<&str> = args.split_whitespace().collect();
            let usage = &self.spec.usage;
            match words.as_slice() {
                [] => self.open(cx, None).await,
                ["list"] => {
                    self.report(cx, ProviderCommand::List, None).await;
                }
                ["check"] => {
                    let cmd = ProviderCommand::Check {
                        id: None,
                        model: None,
                        refresh_catalogue: false,
                    };
                    if self.report(cx, cmd, None).await {
                        applied(cx);
                    }
                }
                ["check", id] => {
                    let cmd = ProviderCommand::Check {
                        id: Some((*id).to_string()),
                        model: None,
                        refresh_catalogue: false,
                    };
                    if self.report(cx, cmd, None).await {
                        applied(cx);
                    }
                }
                ["rm" | "remove", id] => {
                    let cmd = ProviderCommand::Rm {
                        id: (*id).to_string(),
                        yes: true,
                    };
                    if self.report(cx, cmd, None).await {
                        applied(cx);
                    }
                }
                ["edit", id] => self.open_edit(cx, id, None).await,
                ["add", rest @ ..] if rest.len() == 1 || rest.len() == 3 => {
                    self.open_add(cx, &rest.join(" ")).await;
                }
                _ => complain(cx, &format!("usage: {usage}")),
            }
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            match act.menu.as_str() {
                ADD_MENU => self.on_add(act, cx).await,
                KEY_MENU => self.on_key(act, cx).await,
                PICK_MENU => self.on_pick(act, cx).await,
                PROVIDER_MENU => self.on_list(act, cx).await,
                EDIT_MENU => self.on_edit(act, cx).await,
                _ => {}
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use teff_core::protocol::{FrontEnd, Op, TextKind};
    use teff_core::session::Approvals;
    use teff_core::testing::{ScriptedProvider, engine_with, test_home};
    use teff_provider::keys::{Secret, Stored};

    use super::*;

    /// The default key of a provider is stored under its id, a named one under `id:name`; the first key is the default.
    #[derive(Default)]
    struct FakeKeychain(Mutex<BTreeMap<String, String>>);

    impl Keychain for FakeKeychain {
        fn get(&self, provider: &str) -> Option<String> {
            self.0.lock().unwrap().get(provider).cloned()
        }

        fn set(&self, provider: &str, key: &Secret) -> Result<Stored, String> {
            self.0
                .lock()
                .unwrap()
                .insert(provider.into(), key.expose().into());
            Ok(Stored::Keychain)
        }

        fn delete(&self, provider: &str) -> Result<bool, String> {
            Ok(self.0.lock().unwrap().remove(provider).is_some())
        }

        fn names(&self, provider: &str) -> Vec<String> {
            let keys = self.0.lock().unwrap();
            let prefix = format!("{provider}:");
            let default = keys.contains_key(provider).then(|| DEFAULT_KEY.to_string());
            default
                .into_iter()
                .chain(keys.keys().filter_map(|k| k.strip_prefix(&prefix)).map(str::to_string))
                .collect()
        }

        fn get_named(&self, provider: &str, name: &str) -> Option<String> {
            let account = if name == DEFAULT_KEY { provider.to_string() } else { format!("{provider}:{name}") };
            self.0.lock().unwrap().get(&account).cloned()
        }

        fn set_named(&self, provider: &str, name: &str, key: &Secret) -> Result<Stored, String> {
            if name == DEFAULT_KEY || self.get(provider).is_none() {
                return self.set(provider, key);
            }
            self.0.lock().unwrap().insert(format!("{provider}:{name}"), key.expose().into());
            Ok(Stored::Keychain)
        }
    }

    struct Session {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        front: FrontEnd,
        handle: teff_core::session::SessionHandle,
        keychain: Arc<FakeKeychain>,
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

    /// Everything emitted before the engine reports an unknown command: commands run one at a
    /// time.
    async fn fence(front: &mut FrontEnd) -> Vec<Event> {
        front
            .ops
            .send(Op::SlashCommand {
                name: "zz-sentinel".into(),
                args: String::new(),
            })
            .await
            .unwrap();
        let mut events = until(
            front,
            |e| matches!(e, Event::Error { message } if message.contains("zz-sentinel")),
        )
        .await;
        events.pop();
        events
    }

    impl Session {
        async fn new(env_keys: &'static [(&'static str, &'static str)]) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("proj");
            std::fs::create_dir_all(&root).unwrap();
            let home = TeffHome::at(test_home(&root));
            let keychain = Arc::new(FakeKeychain::default());
            let (chain, launch) = (keychain.clone(), root.clone());
            let (mut front, handle) = engine_with(
                &root,
                ScriptedProvider::new(vec![]),
                Approvals::Interactive,
                move |b| {
                    let registry = b.get::<Registry>().expect("the registry");
                    registry.register(Arc::new(Doctor::new(home.clone(), launch.clone())));
                    registry.register(Arc::new(Provider::new(
                        home,
                        launch,
                        chain,
                        Arc::new(move |name| {
                            env_keys
                                .iter()
                                .find(|(k, _)| *k == name)
                                .map(|(_, v)| (*v).to_string())
                        }),
                    )));
                },
            );
            until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;
            Session {
                _tmp: tmp,
                root,
                front,
                handle,
                keychain,
            }
        }

        async fn command(&mut self, name: &str, args: &str) -> Vec<Event> {
            self.front
                .ops
                .send(Op::SlashCommand {
                    name: name.into(),
                    args: args.into(),
                })
                .await
                .unwrap();
            fence(&mut self.front).await
        }

        async fn menu(
            &mut self,
            menu: &str,
            row: &str,
            key: &str,
            input: Option<&str>,
        ) -> Vec<Event> {
            self.front
                .ops
                .send(Op::MenuAction {
                    menu: menu.into(),
                    row: Some(row.into()),
                    key: key.into(),
                    input: input.map(str::to_owned),
                })
                .await
                .unwrap();
            fence(&mut self.front).await
        }

        fn home_file(&self) -> PathBuf {
            test_home(&self.root).join("config.toml")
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
                Event::Text {
                    kind: TextKind::Finding,
                    text,
                    done: true,
                } => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    fn sections(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Text {
                    kind: TextKind::Section,
                    text,
                    done: true,
                } => Some(text.clone()),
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

    #[tokio::test(flavor = "multi_thread")]
    async fn doctor_runs_the_check_list_in_process() {
        let mut s = Session::new(&[]).await;
        let out = lines(&s.command("doctor", "").await);
        assert!(out.len() >= 8, "{out:?}");
        for line in &out {
            assert!(
                line.starts_with("ok ") || line.starts_with("warn") || line.starts_with("fail"),
                "{line}"
            );
        }
        let ctx = DoctorContext {
            home: TeffHome::at(test_home(&s.root)),
            launch: s.root.clone(),
            deep: false,
        };
        let groups = doctor_groups(&ctx);
        assert_eq!(out.len(), groups.iter().map(|(_, lines)| lines.len()).sum::<usize>());
        let titles = sections(&s.command("doctor", "").await);
        assert!(groups.len() > 1, "{groups:?}");
        assert_eq!(titles, groups.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>());
        assert_eq!(titles[0], "installation");
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn provider_list_uses_the_cli_logic_and_never_prints_a_key() {
        let mut s = Session::new(&[("OPENROUTER_API_KEY", "sk-from-env")]).await;
        let out = lines(&s.command("provider", "list").await);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(out[0].starts_with("provider") && out[0].contains("last check"));
        assert!(
            out[1].starts_with("openrouter")
                && out[1].contains("key found")
                && out[1].contains("env OPENROUTER_API_KEY")
                && out[1].contains("never checked"),
            "{out:?}"
        );
        assert!(!out.iter().any(|l| l.contains("sk-from-env")));
        std::fs::write(
            s.home_file(),
            "[providers.openrouter]\nkey_env = \"OPENROUTER_API_KEY\"\n",
        )
        .unwrap();
        let out = lines(&s.command("provider", "list").await);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(out[0].starts_with("provider") && out[0].contains("last check"));
        assert!(
            out[1].starts_with("openrouter")
                && out[1].contains("env OPENROUTER_API_KEY")
                && out[1].contains("never checked"),
            "{out:?}"
        );
        assert!(!out.iter().any(|l| l.contains("sk-from-env")));
        s.finish().await;
    }

    const LONG_KEY: &str = "sk-or-v1-0123456789abcdef0123456789abWXYZ";

    fn menu_of<'e>(events: &'e [Event], id: &str) -> &'e Event {
        events
            .iter()
            .find(|e| matches!(e, Event::Menu { menu, .. } if menu == id))
            .unwrap_or_else(|| panic!("no {id} menu: {events:?}"))
    }

    fn rows_of(event: &Event) -> Vec<(String, Vec<String>)> {
        match event {
            Event::Menu { rows, .. } => rows.iter().map(|r| (r.key.clone(), r.cells.clone())).collect(),
            _ => Vec::new(),
        }
    }

    fn reload_count(events: &[Event]) -> usize {
        lines(events).iter().filter(|l| *l == "applies now").count()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_provider_menu_lists_providers_by_name_and_state() {
        let mut s = Session::new(&[("OPENROUTER_API_KEY", LONG_KEY)]).await;
        std::fs::write(
            s.home_file(),
            "[providers.openrouter]\nkey_env = \"OPENROUTER_API_KEY\"\n",
        )
        .unwrap();
        let opened = s.command("provider", "").await;
        let menu = menu_of(&opened, "provider");
        let Event::Menu { keys, rows, search, .. } = menu else { unreachable!() };
        let names: Vec<&str> = keys.iter().map(|k| k.key.trim_start_matches("ctrl+")).collect();
        assert_eq!(names, ["enter", "k", "a", "x", "esc"]);
        assert!(search.is_none(), "the screen filters and ranks this list");
        // The connected provider comes first; every other catalogue provider follows, dimmed.
        let state = |r: &teff_core::protocol::MenuRow| -> Vec<String> {
            r.cells.iter().skip(1).chain(r.hint.iter()).filter(|t| !t.is_empty()).cloned().collect()
        };
        let first_dim = rows.iter().position(|r| r.dim).expect("a provider is not connected");
        assert!(rows[..first_dim].iter().any(|r| r.key == "openrouter"));
        assert!(rows[first_dim..].iter().all(|r| r.dim && state(r) == ["no key"]));
        let mine = rows.iter().find(|r| r.key == "openrouter").unwrap();
        assert_eq!(mine.cells[0], "OpenRouter");
        assert_eq!(state(mine), ["connected"]);
        assert!(!format!("{opened:?}").contains(LONG_KEY), "the key never reaches the front end");

        // `list` shows the source and the tag, never the key
        let listed = lines(&s.command("provider", "list").await);
        let tag = teff_provider::keys::tag(&Secret::new(LONG_KEY));
        assert!(listed[1].contains("env OPENROUTER_API_KEY") && listed[1].contains(&tag), "{listed:?}");
        assert!(!listed.iter().any(|l| l.contains(LONG_KEY)));
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_provider_menu_adds_edits_and_clears_in_place() {
        let mut s = Session::new(&[]).await;
        // the add flow's secret prompt for a custom endpoint given as words
        let add = s.command("provider", "add mine http://127.0.0.2:1/v1 chat_completions").await;
        let Event::Menu { rows, keys, .. } = menu_of(&add, "provider-add") else { unreachable!() };
        assert!(keys[0].prompt.as_ref().unwrap().secret);
        let row = rows[0].key.clone();
        let added = s.menu("provider-add", &row, "enter", Some(LONG_KEY)).await;
        assert_eq!(reload_count(&added), 1, "{added:?}");
        assert_eq!(s.keychain.get("mine").as_deref(), Some(LONG_KEY));
        assert!(!format!("{added:?}").contains(LONG_KEY));

        // enter: the pane of the key, key source and base URL
        let edit = s.menu("provider", "mine", "enter", None).await;
        let menu = menu_of(&edit, "provider-edit");
        let Event::Menu { keys, footer, title, .. } = menu else { unreachable!() };
        assert_eq!(title, "mine");
        let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
        assert_eq!(names, ["enter", "k", "d", "c", "v", "u", "esc"]);
        assert!(!footer.as_deref().unwrap_or("").contains("default provider"), "{footer:?}");
        let rows = rows_of(menu);
        let tag = teff_provider::keys::tag(&Secret::new(LONG_KEY));
        assert_eq!(rows[0].1, ["default".to_string(), tag, "active".to_string()]);
        assert_eq!(rows[1].1[..2], ["key source", "MINE_API_KEY"]);
        assert_eq!(rows[2].1[..2], ["base URL", "http://127.0.0.2:1/v1"]);

        // d: asks first; y deletes the key, k stores another one typed hidden
        let kept = s.menu("provider-edit", "mine default", "d", Some("n")).await;
        assert_eq!(lines(&kept)[0], "kept key default of mine");
        assert!(s.keychain.get("mine").is_some());
        let deleted = s.menu("provider-edit", "mine default", "d", Some("y")).await;
        assert_eq!(reload_count(&deleted), 1, "{deleted:?}");
        assert_eq!(s.keychain.get("mine"), None);
        let other = "sk-another-key-9876543210zyxwABCD";
        let named = s.menu("provider-edit", "mine #none", "k", Some("")).await;
        let Event::Menu { keys, .. } = menu_of(&named, "provider-key") else { unreachable!() };
        assert!(keys[0].prompt.as_ref().unwrap().secret, "the key is typed masked");
        let keyed = s.menu("provider-key", "mine default", "enter", Some(other)).await;
        assert_eq!(reload_count(&keyed), 1, "{keyed:?}");
        assert_eq!(s.keychain.get("mine").as_deref(), Some(other));
        assert!(!format!("{named:?}{keyed:?}").contains(other));
        let tag = teff_provider::keys::tag(&Secret::new(other));
        assert_eq!(rows_of(menu_of(&keyed, "provider-edit"))[0].1[1], tag);

        let url = s.menu("provider-edit", "mine #base_url", "u", Some("http://127.0.0.3:1/v1/")).await;
        assert_eq!(reload_count(&url), 1, "{url:?}");
        let config = std::fs::read_to_string(s.home_file()).unwrap();
        assert!(config.contains("base_url = \"http://127.0.0.3:1/v1\""), "{config}");
        let bad = s.menu("provider-edit", "mine #base_url", "u", Some("ftp://x")).await;
        assert!(errors(&bad)[0].contains("must start with http"), "{bad:?}");

        // the key source must name a variable; a key pasted there is refused
        let pasted = s.menu("provider-edit", "mine #key_env", "v", Some(LONG_KEY)).await;
        assert_eq!(errors(&pasted).len(), 1, "{pasted:?}");
        assert_eq!(reload_count(&pasted), 0);
        assert!(!format!("{pasted:?}").contains(LONG_KEY), "{pasted:?}");
        assert!(!std::fs::read_to_string(s.home_file()).unwrap().contains(LONG_KEY));
        let var = s.menu("provider-edit", "mine #key_env", "v", Some("MY_GATEWAY_KEY")).await;
        assert_eq!(reload_count(&var), 1, "{var:?}");
        assert!(std::fs::read_to_string(s.home_file()).unwrap().contains("key_env = \"MY_GATEWAY_KEY\""));
        let back = s.menu("provider-edit", "mine default", "esc", None).await;
        menu_of(&back, "provider");

        // c: the check runs in place and the pane shows its result (esc closed the pane: open it again)
        s.menu("provider", "mine", "enter", None).await;
        let checked = s.menu("provider-edit", "mine default", "c", None).await;
        assert!(lines(&checked).iter().any(|l| l.starts_with("fail")), "{checked:?}");
        let footer = match menu_of(&checked, "provider-edit") {
            Event::Menu { footer, .. } => footer.clone().unwrap_or_default(),
            _ => unreachable!(),
        };
        assert!(footer.contains("last check: failed"), "{footer}");

        // x: asks first; n keeps it, y removes the section and the keychain entry
        let kept = s.menu("provider", "mine", "x", Some("n")).await;
        assert_eq!(lines(&kept), ["kept mine"]);
        assert!(s.keychain.get("mine").is_some());
        let gone = s.menu("provider", "mine", "x", Some("y")).await;
        assert_eq!(reload_count(&gone), 1, "{gone:?}");
        assert_eq!(s.keychain.get("mine"), None);
        assert!(!std::fs::read_to_string(s.home_file()).unwrap().contains("[providers.mine]"));
        assert!(rows_of(menu_of(&gone, "provider")).iter().all(|(id, _)| id != "mine"));

        // the text form opens the same pane
        assert!(errors(&s.command("provider", "edit mine").await)[0].contains("not configured"));
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_default_provider_edits_only_its_key() {
        let mut s = Session::new(&[("OPENROUTER_API_KEY", LONG_KEY)]).await;
        std::fs::write(
            s.home_file(),
            "[providers.openrouter]
key_env = \"OPENROUTER_API_KEY\"
",
        )
        .unwrap();
        s.command("provider", "").await;
        let edit = s.menu("provider", "openrouter", "enter", None).await;
        let menu = menu_of(&edit, "provider-edit");
        let Event::Menu { keys, footer, .. } = menu else { unreachable!() };
        let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
        assert_eq!(names, ["enter", "k", "d", "c", "esc"]);
        assert!(footer.as_deref().unwrap_or("").contains("default provider: its address cannot be changed"), "{footer:?}");
        let rows = rows_of(menu);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].1[0], "env OPENROUTER_API_KEY");

        let only_key = "openrouter is a default provider; only its key can be changed; next: change the key with teff provider add openrouter";
        let before = std::fs::read_to_string(s.home_file()).unwrap();
        for (row, key) in [("openrouter #base_url", "u"), ("openrouter #key_env", "v")] {
            let refused = s.menu("provider-edit", row, key, Some("http://127.0.0.9:1/v1")).await;
            assert_eq!(errors(&refused), [only_key], "{key}: {refused:?}");
            assert_eq!(reload_count(&refused), 0);
        }
        assert_eq!(std::fs::read_to_string(s.home_file()).unwrap(), before, "nothing was written");

        // k asks for the key hidden; the check after it is left to the add flows above.
        let named = s.menu("provider-edit", "openrouter #env", "k", Some("")).await;
        let Event::Menu { keys, .. } = menu_of(&named, "provider-key") else { unreachable!() };
        assert!(keys[0].prompt.as_ref().unwrap().secret);
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn adding_a_catalogue_id_with_an_address_is_refused() {
        let mut s = Session::new(&[]).await;
        let out = s.command("provider", "add openrouter http://127.0.0.2:1/v1 chat_completions").await;
        assert_eq!(
            errors(&out),
            ["openrouter is a default provider; its address cannot be changed; next: add your own endpoint under another id"],
            "{out:?}"
        );
        assert!(
            !out.iter().any(|e| matches!(e, Event::Menu { .. })),
            "no key prompt for a refused add: {out:?}"
        );
        assert!(!s.home_file().exists(), "nothing was written");
        // A new id with both still opens the add flow.
        let custom = s.command("provider", "add mine http://127.0.0.2:1/v1 chat_completions").await;
        menu_of(&custom, "provider-add");
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn provider_add_asks_for_the_key_in_a_secret_prompt_and_stores_it() {
        let mut s = Session::new(&[]).await;
        let opened = s
            .command("provider", "add mine http://127.0.0.2:1/v1 chat_completions")
            .await;
        let Some(Event::Menu {
            menu, rows, keys, ..
        }) = opened.iter().find(|e| matches!(e, Event::Menu { .. }))
        else {
            panic!("no menu: {opened:?}");
        };
        assert_eq!(menu, "provider-add");
        let prompt = keys[0].prompt.as_ref().expect("a prompt");
        assert!(prompt.secret, "the key is typed masked");
        let row = rows[0].key.clone();

        let events = s
            .menu("provider-add", &row, "enter", Some("sk-typed-secret"))
            .await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::MenuClosed { menu } if menu == "provider-add"))
        );
        let out = lines(&events);
        assert!(
            out.contains(
                &"API key saved for mine (ends cret), stored the key in the OS keychain".to_string()
            ),
            "{out:?}"
        );
        // the endpoint is a closed port on a loopback address the catalogue does not call local
        // (so a key is needed): the check says so in one sentence and the command goes on
        let failed: Vec<_> = out.iter().filter(|l| l.starts_with("Check failed for mine: ")).collect();
        assert_eq!(failed.len(), 1, "{out:?}");
        assert!(failed[0].ends_with(" (the key is saved)"), "{failed:?}");
        assert!(!out.iter().any(|l| l.starts_with("fail")), "one sentence, not the probe lines: {out:?}");
        assert_eq!(s.keychain.get("mine").as_deref(), Some("sk-typed-secret"));
        let config = std::fs::read_to_string(s.home_file()).unwrap();
        assert!(
            config.contains("base_url = \"http://127.0.0.2:1/v1\""),
            "{config}"
        );
        assert!(
            !config.contains("sk-typed-secret"),
            "a key never reaches a file"
        );
        let everything = format!("{events:?}");
        assert!(
            !everything.contains("sk-typed-secret"),
            "a key never reaches the transcript"
        );

        // rm removes the section and the keychain entry
        let removed = lines(&s.command("provider", "rm mine").await);
        assert!(
            removed.contains(&"removed the keychain entry of mine".to_string()),
            "{removed:?}"
        );
        assert_eq!(s.keychain.get("mine"), None);
        assert!(
            !std::fs::read_to_string(s.home_file())
                .unwrap()
                .contains("[providers.mine]")
        );
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_environment_key_is_found_used_without_storing_and_checked() {
        let mut s = Session::new(&[("MINE_API_KEY", LONG_KEY)]).await;
        let opened = s.command("provider", "add mine http://127.0.0.2:1/v1 chat_completions").await;
        let Event::Menu { rows, keys, footer, .. } = menu_of(&opened, "provider-add") else { unreachable!() };
        assert_eq!(footer.as_deref(), Some("Found MINE_API_KEY in your environment; Enter uses it"));
        assert_eq!(keys.iter().map(|k| k.key.as_str()).collect::<Vec<_>>(), ["enter", "k", "esc"]);
        assert!(keys[0].prompt.is_none(), "Enter uses the variable without asking");
        assert!(keys[1].prompt.as_ref().unwrap().secret, "another key is typed masked");
        let row = rows[0].key.clone();

        let events = s.menu("provider-add", &row, "enter", None).await;
        let out = lines(&events);
        assert!(
            out.contains(&"Using MINE_API_KEY from your environment; nothing was stored".to_string()),
            "{out:?}"
        );
        assert_eq!(s.keychain.get("mine"), None, "nothing stored");
        let failed: Vec<_> = out.iter().filter(|l| l.starts_with("Check failed for mine: ")).collect();
        assert_eq!(failed.len(), 1, "{out:?}");
        assert!(failed[0].ends_with(" (the provider is added)"), "no key was saved: {failed:?}");
        assert_eq!(reload_count(&events), 1, "{events:?}");
        assert!(!format!("{events:?}").contains(LONG_KEY), "the key never reaches the front end");
        assert!(!std::fs::read_to_string(s.home_file()).unwrap().contains(LONG_KEY));

        // the other key stays possible: it is stored and said with its last four characters
        let other = "sk-another-key-9876543210zyxwABCD";
        s.command("provider", "add mine http://127.0.0.2:1/v1 chat_completions").await;
        let typed = s.menu("provider-add", &row, "k", Some(other)).await;
        assert!(
            lines(&typed).contains(&"API key saved for mine (ends ABCD), stored the key in the OS keychain".to_string()),
            "{typed:?}"
        );
        assert_eq!(s.keychain.get("mine").as_deref(), Some(other));
        assert!(!format!("{typed:?}").contains(other));
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn providers_remove_works_like_rm() {
        let mut s = Session::new(&[]).await;
        let opened = s.command("provider", "add mine http://127.0.0.2:1/v1 chat_completions").await;
        let row = rows_of(menu_of(&opened, "provider-add"))[0].0.clone();
        s.menu("provider-add", &row, "enter", Some(LONG_KEY)).await;
        assert!(s.keychain.get("mine").is_some());
        let removed = lines(&s.command("provider", "remove mine").await);
        assert!(removed.contains(&"removed the keychain entry of mine".to_string()), "{removed:?}");
        assert_eq!(s.keychain.get("mine"), None);
        assert!(!std::fs::read_to_string(s.home_file()).unwrap().contains("[providers.mine]"));
        assert_eq!(
            errors(&s.command("provider", "frobnicate").await),
            ["/providers does not take \"frobnicate\". It takes: add, check, remove, decisions."]
        );
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn provider_arguments_are_checked() {
        let mut s = Session::new(&[]).await;
        assert_eq!(
            errors(&s.command("provider", "frobnicate").await),
            ["/providers does not take \"frobnicate\". It takes: add, check, remove, decisions."]
        );
        assert!(
            errors(
                &s.command("provider", "add mine http://x chat_completionz")
                    .await
            )[0]
            .contains("unknown wire format")
        );
        assert!(
            errors(&s.command("provider", "check nosuch").await)[0]
                .contains("unknown provider `nosuch`")
        );
        assert!(
            errors(&s.command("provider", "rm nosuch").await)[0].contains("is not configured")
        );
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn second_key_is_not_checked() {
        let mut s = Session::new(&[]).await;
        let opened = s.command("provider", "add mine http://127.0.0.2:1/v1 chat_completions").await;
        let row = rows_of(menu_of(&opened, "provider-add"))[0].0.clone();
        let first = lines(&s.menu("provider-add", &row, "enter", Some(LONG_KEY)).await);
        assert_eq!(first.iter().filter(|l| l.starts_with("Check")).count(), 1, "the first key is checked: {first:?}");
        let other = "sk-another-key-9876543210zyxwABCD";
        s.command("provider", "edit mine").await;
        let named = s.menu("provider-edit", "mine default", "k", Some("work")).await;
        menu_of(&named, "provider-key");
        let out = lines(&s.menu("provider-key", "mine work", "enter", Some(other)).await);
        assert!(out.iter().any(|l| l.starts_with("Key work saved for mine")), "{out:?}");
        let sentence = "Key work is not checked: the check above used the active key default; next: press enter on it to switch, then c to check";
        assert!(out.iter().any(|l| l == sentence), "{out:?}");
        assert_eq!(out.iter().filter(|l| l.starts_with("Check")).count(), 1, "the check ran once, on the active key: {out:?}");
        assert_eq!(s.keychain.active("mine"), DEFAULT_KEY);
        assert_eq!(s.keychain.get_named("mine", "work").as_deref(), Some(other));
        s.finish().await;
    }
}
