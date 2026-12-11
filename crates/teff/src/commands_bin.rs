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
use teff_core::protocol::{Event, Menu, MenuAct, MenuEmpty, MenuPrompt, TextKind};
use tokio::sync::mpsc::Sender;
use tokio::sync::mpsc::error::TrySendError;

use crate::cmd::doctor::{DoctorContext, default_checks};
use crate::provider_cmd::{
    Ctx, Deps, FormatArg, Keychain, OsKeychain, ProviderCommand, ProviderRow, Ui, add_key,
    add_section, check_text, checked, env_key_var, execute, is_default, provider_rows,
    set_base_url, set_key, set_key_env,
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
/// Configured providers, one per row.
const PROVIDER_MENU: &str = "provider";
/// One provider's key; a custom provider's key source and base URL too.
const EDIT_MENU: &str = "provider-edit";

impl Provider {
    pub fn new(home: TeffHome, launch: PathBuf, keychain: Chain, env: EnvFn) -> Self {
        Provider {
            spec: CommandSpec::new(
                "provider",
                "Add, edit, check or remove model providers",
                "/providers [list | add <id> [base-url format] | edit <id> | check [id] | remove <id>]",
            )
            .with_args(&["list", "add", "edit", "check", "remove", "rm"]),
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

    async fn rows(&self, events: Sender<Event>) -> Result<Vec<ProviderRow>, String> {
        self.with_deps(events, None, provider_rows).await?
    }

    /// The menu of configured providers.
    async fn open(&self, cx: &mut CommandCx<'_>, selected: Option<String>) {
        let rows = match self.rows(cx.events().clone()).await {
            Ok(r) => r,
            Err(e) => return complain(cx, &e),
        };
        let none = rows.is_empty();
        let footer = (!none).then_some("keys are shown masked; changes apply to the next request".to_string());
        // [SOT:providers:add] No provider: one status line, the add key, the CLI line, no key hints over nothing.
        let empty = none.then(|| MenuEmpty {
            status: "No providers yet.".into(),
            key: Some("a".into()),
            action: Some("Add a provider".into()),
            cli: Some("teff provider add <id>".into()),
        });
        let add = menu_key_prompt(
            "a",
            "add",
            MenuPrompt {
                label: "provider id (custom: id base-url format)".into(),
                initial: String::new(),
                secret: false,
                ..MenuPrompt::default()
            },
        );
        let keys = if none {
            vec![add, menu_key("esc", "close")]
        } else {
            vec![
                add,
                menu_key("e", "edit"),
                menu_key("c", "check"),
                menu_key_prompt(
                    "x",
                    "clear",
                    MenuPrompt {
                        label: "remove {cell:0} and its keychain entry? (y/n)".into(),
                        initial: String::new(),
                        secret: false,
                        ..MenuPrompt::default()
                    },
                ),
                menu_key("esc", "close"),
            ]
        };
        open_menu(
            cx,
            "provider",
            Menu {
                menu: PROVIDER_MENU.into(),
                title: "Providers".into(),
                columns: ["provider", "key source", "key", "last check"]
                    .into_iter()
                    .map(String::from)
                    .collect(),
                rows: rows
                    .iter()
                    .map(|r| {
                        menu_row(
                            &r.id,
                            vec![
                                r.id.clone(),
                                r.source.clone(),
                                r.masked.clone(),
                                r.last.clone(),
                            ],
                        )
                    })
                    .collect(),
                keys,
                footer,
                selected,
                empty,
                ..Menu::default()
            },
        );
    }

    /// The edit picker of one provider.
    async fn open_edit(&self, cx: &mut CommandCx<'_>, id: &str) {
        let rows = match self.rows(cx.events().clone()).await {
            Ok(r) => r,
            Err(e) => return complain(cx, &e),
        };
        let Some(row) = rows.into_iter().find(|r| r.id == id) else {
            return complain(cx, &format!("provider `{id}` is not configured; next: add it with teff provider add {id}"));
        };
        let var = row.key_env.clone().unwrap_or_else(|| "-".into());
        let key_row = menu_row(&format!("{id} key"), vec!["key".into(), row.masked.clone(), "k".into()]);
        let key_prompt = menu_key_prompt(
            "k",
            "key (keychain)",
            MenuPrompt {
                label: format!("API key of {id} (hidden)"),
                initial: String::new(),
                secret: true,
                ..MenuPrompt::default()
            },
        );
        // [SOT:catalogue:default] A default provider's address is fixed: its menu is the key.
        let (rows, keys, footer) = if row.default {
            (
                vec![key_row],
                vec![key_prompt, menu_key("esc", "back")],
                "default provider: its address cannot be changed".to_string(),
            )
        } else {
            (
                vec![
                    key_row,
                    menu_row(&format!("{id} key_env"), vec!["key source".into(), var.clone(), "v".into()]),
                    menu_row(&format!("{id} base_url"), vec!["base URL".into(), row.base_url.clone(), "u".into()]),
                ],
                vec![
                    key_prompt,
                    menu_key_prompt(
                        "v",
                        "key source",
                        MenuPrompt {
                            label: "environment variable name".into(),
                            initial: row.key_env.unwrap_or_default(),
                            secret: false,
                            ..MenuPrompt::default()
                        },
                    ),
                    menu_key_prompt(
                        "u",
                        "base URL",
                        MenuPrompt {
                            label: "base URL".into(),
                            initial: row.base_url,
                            secret: false,
                            ..MenuPrompt::default()
                        },
                    ),
                    menu_key("esc", "back"),
                ],
                format!("the key is read from {var} first, then the keychain"),
            )
        };
        open_menu(
            cx,
            "provider",
            Menu {
                menu: EDIT_MENU.into(),
                title: format!("Edit provider {id}"),
                columns: vec!["what".into(), "now".into(), "key".into()],
                rows,
                keys,
                footer: Some(footer),
                selected: None,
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
                        &format!("unknown wire format `{format}`; next: use one of chat_completions, responses, messages, gemini"),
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
            Ok(()) => applied(cx),
            Err(e) => complain(cx, &e),
        }
    }

    async fn on_list(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        match act.key.as_str() {
            "a" => {
                let Some(spec) = act.input.as_deref() else { return };
                self.open_add(cx, spec).await;
            }
            "e" => {
                let Some(id) = act.row.clone() else { return };
                self.open_edit(cx, &id).await;
            }
            "c" => {
                let Some(id) = act.row.clone() else { return };
                let cmd = ProviderCommand::Check {
                    id: Some(id.clone()),
                    model: None,
                    refresh_catalogue: false,
                };
                if self.report(cx, cmd, None).await {
                    applied(cx);
                }
                self.open(cx, Some(id)).await;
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

    async fn on_edit(&self, act: &MenuAct, cx: &mut CommandCx<'_>) {
        let Some((id, _)) = act.row.as_deref().and_then(|r| r.split_once(' ')) else {
            return;
        };
        let id = id.to_string();
        if act.key == "esc" {
            return self.open(cx, Some(id)).await;
        }
        if matches!(act.key.as_str(), "u" | "v") && is_default(&self.home, &id) {
            return complain(cx, &format!("{id} is a default provider; only its key can be changed; next: change the key with teff provider add {id}"));
        }
        let Some(input) = act.input.clone() else { return };
        let field = act.key.clone();
        let target = id.clone();
        let done = self
            .with_deps(cx.events().clone(), None, move |ctx, deps| match field.as_str() {
                "k" => set_key(ctx, deps, &target, &input),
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
                self.open_edit(cx, &id).await;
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
                ["edit", id] => self.open_edit(cx, id).await,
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
        assert_eq!(
            lines(&s.command("provider", "list").await),
            ["no providers configured; run `teff provider add <id>`"]
        );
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
    async fn the_provider_menu_lists_providers_with_masked_keys() {
        let mut s = Session::new(&[("OPENROUTER_API_KEY", LONG_KEY)]).await;
        std::fs::write(
            s.home_file(),
            "[providers.openrouter]\nkey_env = \"OPENROUTER_API_KEY\"\n",
        )
        .unwrap();
        let opened = s.command("provider", "").await;
        let menu = menu_of(&opened, "provider");
        let Event::Menu { columns, keys, .. } = menu else { unreachable!() };
        assert_eq!(columns, &["provider", "key source", "key", "last check"]);
        let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
        assert_eq!(names, ["a", "e", "c", "x", "esc"]);
        let rows = rows_of(menu);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].1[0], "openrouter");
        assert_eq!(rows[0].1[1], "env OPENROUTER_API_KEY");
        assert_eq!(rows[0].1[2], "sk-…WXYZ");
        assert_eq!(rows[0].1.len(), 4, "no base URL cell: {rows:?}");
        assert_eq!(rows[0].1[3], "never checked");
        assert!(!format!("{opened:?}").contains(LONG_KEY), "the key never reaches the front end");

        // `list` shows the source and the mask, never the key
        let listed = lines(&s.command("provider", "list").await);
        assert!(listed[1].contains("env OPENROUTER_API_KEY") && listed[1].contains("sk-…WXYZ"), "{listed:?}");
        assert!(!listed.iter().any(|l| l.contains(LONG_KEY)));
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_provider_menu_adds_edits_and_clears_in_place() {
        let mut s = Session::new(&[]).await;
        // a: the id prompt, then the add flow's secret prompt
        s.command("provider", "").await;
        let add = s
            .menu("provider", "", "a", Some("mine http://127.0.0.2:1/v1 chat_completions"))
            .await;
        let Event::Menu { rows, keys, .. } = menu_of(&add, "provider-add") else { unreachable!() };
        assert!(keys[0].prompt.as_ref().unwrap().secret);
        let row = rows[0].key.clone();
        let added = s.menu("provider-add", &row, "enter", Some(LONG_KEY)).await;
        assert_eq!(reload_count(&added), 1, "{added:?}");
        assert_eq!(s.keychain.get("mine").as_deref(), Some(LONG_KEY));
        assert!(!format!("{added:?}").contains(LONG_KEY));

        // e: the picker of key, key source and base URL
        let edit = s.menu("provider", "mine", "e", None).await;
        let menu = menu_of(&edit, "provider-edit");
        let Event::Menu { keys, footer, .. } = menu else { unreachable!() };
        let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
        assert_eq!(names, ["k", "v", "u", "esc"]);
        assert!(!footer.as_deref().unwrap_or("").contains("default provider"), "{footer:?}");
        assert!(keys[0].prompt.as_ref().unwrap().secret, "the key is typed masked");
        let rows = rows_of(menu);
        assert_eq!(rows[0].1[1], "sk-…WXYZ");
        assert_eq!(rows[1].1[1], "MINE_API_KEY");
        assert_eq!(rows[2].1[1], "http://127.0.0.2:1/v1");

        let other = "sk-another-key-9876543210zyxwABCD";
        let keyed = s.menu("provider-edit", "mine key", "k", Some(other)).await;
        assert_eq!(reload_count(&keyed), 1, "{keyed:?}");
        assert_eq!(s.keychain.get("mine").as_deref(), Some(other));
        assert!(!format!("{keyed:?}").contains(other));
        assert_eq!(rows_of(menu_of(&keyed, "provider-edit"))[0].1[1], "sk-…ABCD");

        let url = s.menu("provider-edit", "mine base_url", "u", Some("http://127.0.0.3:1/v1/")).await;
        assert_eq!(reload_count(&url), 1, "{url:?}");
        let config = std::fs::read_to_string(s.home_file()).unwrap();
        assert!(config.contains("base_url = \"http://127.0.0.3:1/v1\""), "{config}");
        let bad = s.menu("provider-edit", "mine base_url", "u", Some("ftp://x")).await;
        assert!(errors(&bad)[0].contains("must start with http"), "{bad:?}");

        // the key source must name a variable; a key pasted there is refused
        let pasted = s.menu("provider-edit", "mine key_env", "v", Some(LONG_KEY)).await;
        assert_eq!(errors(&pasted).len(), 1, "{pasted:?}");
        assert_eq!(reload_count(&pasted), 0);
        assert!(!format!("{pasted:?}").contains(LONG_KEY), "{pasted:?}");
        assert!(!std::fs::read_to_string(s.home_file()).unwrap().contains(LONG_KEY));
        let var = s.menu("provider-edit", "mine key_env", "v", Some("MY_GATEWAY_KEY")).await;
        assert_eq!(reload_count(&var), 1, "{var:?}");
        assert!(std::fs::read_to_string(s.home_file()).unwrap().contains("key_env = \"MY_GATEWAY_KEY\""));
        let back = s.menu("provider-edit", "mine key", "esc", None).await;
        menu_of(&back, "provider");

        // c: the check runs in place and the row shows its result
        let checked = s.menu("provider", "mine", "c", None).await;
        assert!(lines(&checked).iter().any(|l| l.starts_with("fail")), "{checked:?}");
        let row = &rows_of(menu_of(&checked, "provider"))[0];
        assert!(row.1[3].starts_with("failed"), "{row:?}");

        // x: asks first; n keeps it, y removes the section and the keychain entry
        let kept = s.menu("provider", "mine", "x", Some("n")).await;
        assert_eq!(lines(&kept), ["kept mine"]);
        assert!(s.keychain.get("mine").is_some());
        let gone = s.menu("provider", "mine", "x", Some("y")).await;
        assert_eq!(reload_count(&gone), 1, "{gone:?}");
        assert_eq!(s.keychain.get("mine"), None);
        assert!(!std::fs::read_to_string(s.home_file()).unwrap().contains("[providers.mine]"));
        assert!(rows_of(menu_of(&gone, "provider")).is_empty());

        // the text form opens the same picker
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
        let edit = s.menu("provider", "openrouter", "e", None).await;
        let menu = menu_of(&edit, "provider-edit");
        let Event::Menu { keys, footer, .. } = menu else { unreachable!() };
        let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
        assert_eq!(names, ["k", "esc"]);
        assert_eq!(footer.as_deref(), Some("default provider: its address cannot be changed"));
        let rows = rows_of(menu);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].1[0], "key");

        let only_key = "openrouter is a default provider; only its key can be changed; next: change the key with teff provider add openrouter";
        let before = std::fs::read_to_string(s.home_file()).unwrap();
        for (row, key) in [("openrouter base_url", "u"), ("openrouter key_env", "v")] {
            let refused = s.menu("provider-edit", row, key, Some("http://127.0.0.9:1/v1")).await;
            assert_eq!(errors(&refused), [only_key], "{key}: {refused:?}");
            assert_eq!(reload_count(&refused), 0);
        }
        assert_eq!(std::fs::read_to_string(s.home_file()).unwrap(), before, "nothing was written");

        let keyed = s.menu("provider-edit", "openrouter key", "k", Some("sk-another-key-9876543210zyxwABCD")).await;
        assert_eq!(reload_count(&keyed), 1, "{keyed:?}");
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
    async fn the_provider_menu_with_no_provider_sends_the_empty_state() {
        let mut s = Session::new(&[]).await;
        let opened = s.command("provider", "").await;
        let Event::Menu { empty, keys, rows, footer, .. } = menu_of(&opened, "provider") else { unreachable!() };
        assert!(rows.is_empty());
        assert_eq!(
            empty,
            &Some(MenuEmpty {
                status: "No providers yet.".into(),
                key: Some("a".into()),
                action: Some("Add a provider".into()),
                cli: Some("teff provider add <id>".into()),
            })
        );
        assert_eq!(keys.iter().map(|k| k.key.as_str()).collect::<Vec<_>>(), ["a", "esc"]);
        assert!(keys[0].prompt.is_some(), "the action key opens the id prompt");
        assert_eq!(footer, &None, "no footer over nothing");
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
        assert!(errors(&s.command("provider", "frobnicate").await)[0]
            .contains("/providers [list | add <id> [base-url format] | edit <id> | check [id] | remove <id>]"));
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn provider_arguments_are_checked() {
        let mut s = Session::new(&[]).await;
        assert!(
            errors(&s.command("provider", "frobnicate").await)[0].starts_with("usage: /provider")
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
}
