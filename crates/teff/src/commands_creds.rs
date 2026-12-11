//! `/wipe-credentials`: deletes every stored key and custom provider after one `y` keystroke, user only.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use teff_core::commands::{
    Command, CommandSpec, Registry, applied, close_menu, menu_key, menu_row, open_menu, say, say_lines,
};
use teff_core::config::TeffHome;
use teff_core::engine::{CommandCx, EngineBuilder};
use teff_core::protocol::{Menu, MenuAct};
use teff_provider::catalogue;
use teff_provider::probe;
use teff_provider::keys::{KeyVault, OsVault};

use crate::provider_cmd::{is_default, remove_section};

type BoxFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
type Vault = Arc<dyn KeyVault + Send + Sync>;

/// The menu's id.
const MENU: &str = "wipe-credentials";

/// Adds `/wipe-credentials` to the registry that `commands::install` created.
pub fn register(b: &mut EngineBuilder, home: TeffHome, launch: PathBuf) {
    let registry = b
        .get::<Registry>()
        .expect("commands::install runs before the binary's commands");
    let vault: Vault = Arc::new(OsVault::new(home.credentials_json()));
    registry.register(Arc::new(WipeCredentials::new(
        home,
        launch,
        vault,
        Arc::new(|name| std::env::var(name).ok()),
    )));
}

// [SOT:creds:wipe] one Y/N keystroke, user only, interactive launch only.
pub struct WipeCredentials {
    spec: CommandSpec,
    home: TeffHome,
    launch: PathBuf,
    vault: Vault,
    env: EnvFn,
}

impl WipeCredentials {
    pub fn new(home: TeffHome, launch: PathBuf, vault: Vault, env: EnvFn) -> Self {
        WipeCredentials {
            spec: CommandSpec::new(
                "wipe-credentials",
                "Delete every stored key and custom provider",
                "/wipe-credentials",
            ),
            home,
            launch,
            vault,
            env,
        }
    }

    fn scanner(&self) -> Scan {
        Scan {
            home: self.home.clone(),
            launch: self.launch.clone(),
            vault: self.vault.clone(),
            env: self.env.clone(),
        }
    }

    async fn open(&self, cx: &mut CommandCx<'_>) {
        let scan = self.scanner();
        let Ok(found) = tokio::task::spawn_blocking(move || scan.found()).await else {
            return teff_core::commands::complain(cx, "could not look for stored keys");
        };
        let rows = [
            ("keychain", "keys in the OS keychain", found.keychain),
            ("file", "keys in the credentials file", found.file),
            ("user", "custom providers in your config", found.user),
            ("project", "custom providers in this project's config", found.project),
        ];
        open_menu(
            cx,
            MENU,
            Menu {
                menu: MENU.into(),
                title: "Delete every stored key and custom provider".into(),
                columns: vec!["found".into(), "count".into()],
                rows: rows
                    .into_iter()
                    .map(|(key, what, n)| menu_row(key, vec![what.into(), n.to_string()]))
                    .collect(),
                keys: vec![menu_key("y", "delete"), menu_key("n", "cancel"), menu_key("esc", "cancel")],
                footer: Some("press y to delete; nothing is deleted until then".into()),
                selected: None,
                ..Menu::default()
            },
        );
    }

    async fn wipe(&self, cx: &mut CommandCx<'_>) {
        let scan = self.scanner();
        let (lines, config_changed) = match tokio::task::spawn_blocking(move || scan.wipe()).await {
            Ok(done) => done,
            Err(e) => (vec![format!("the wipe failed to run: {e}")], false),
        };
        // The reload's own lines come before the last one, which says what was left alone.
        let (last, rest) = lines.split_last().map_or((&[][..], &[][..]), |(l, r)| (std::slice::from_ref(l), r));
        say_lines(cx, rest).await;
        if config_changed {
            applied(cx);
        }
        say_lines(cx, last).await;
    }
}

impl Command for WipeCredentials {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // No argument form: there is no `--yes`.
            if !args.trim().is_empty() {
                return say(cx, "usage: /wipe-credentials");
            }
            self.open(cx).await;
        })
    }

    fn menu<'a>(&'a self, act: &'a MenuAct, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            if act.menu != MENU {
                return;
            }
            close_menu(cx, MENU);
            // Only the bare `y` key deletes: any typed input, any other key, keeps everything.
            if act.key == "y" && act.input.is_none() {
                self.wipe(cx).await;
            } else {
                say(cx, "kept everything");
            }
        })
    }
}

/// What the scan counted for the menu rows.
struct Found {
    keychain: usize,
    file: usize,
    user: usize,
    project: usize,
}

/// The state `/wipe-credentials` works on, owned so it can run on a blocking thread.
pub(crate) struct Scan {
    pub(crate) home: TeffHome,
    pub(crate) launch: PathBuf,
    pub(crate) vault: Vault,
    pub(crate) env: EnvFn,
}

/// A provider section found in a config file.
struct Section {
    id: String,
    key_env: Option<String>,
}

impl Scan {
    fn user_config(&self) -> PathBuf {
        self.home.config_toml()
    }

    /// `<project root>/.teff/config.toml`, or why the project could not be found.
    fn project_config(&self) -> Result<PathBuf, String> {
        teff_store::project::discover(&self.launch)
            .map(|p| p.root.join(".teff").join("config.toml"))
            .map_err(|e| format!("could not find this project's config: {e}"))
    }

    fn configs(&self) -> Vec<PathBuf> {
        let mut paths = vec![self.user_config()];
        paths.extend(self.project_config());
        paths
    }

    /// The catalogue in force: the refreshed copy in the cache when newer than this build, else the snapshot.
    fn catalogue(&self) -> catalogue::Catalogue {
        probe::effective_catalogue(&self.home.cache())
    }

    /// The index of key names, beside the credentials file.
    fn names_file(&self) -> PathBuf {
        self.home.credentials_json().with_file_name("key-names.json")
    }

    /// Every id that may hold a key: the catalogue in force, `vercel`, `typesafe`, the configs, the credentials file and the key names.
    fn candidates(&self) -> BTreeSet<String> {
        let mut ids: BTreeSet<String> = self.catalogue().providers.into_iter().map(|p| p.id).collect();
        ids.extend(["vercel".to_string(), "typesafe".to_string()]);
        ids.extend(self.configs().iter().flat_map(|p| sections(p)).map(|s| s.id));
        ids.extend(self.vault.stored_ids());
        // [SOT:creds:wipe-named] A provider listed in key-names.json may hold keys only in the keychain.
        let listed = std::fs::read_to_string(self.names_file())
            .ok()
            .and_then(|text| serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&text).ok());
        ids.extend(listed.into_iter().flat_map(|index| index.into_iter().map(|(id, _)| id)));
        ids
    }

    fn found(&self) -> Found {
        let in_file: BTreeSet<String> = self.vault.stored_ids().into_iter().collect();
        let keychain = self
            .candidates()
            .iter()
            .filter(|id| !in_file.contains(*id) && self.vault.get(id).is_some())
            .count();
        let custom = |path: Result<PathBuf, String>| {
            path.map(|p| sections(&p).iter().filter(|s| !is_default(&self.home, &s.id)).count()).unwrap_or(0)
        };
        Found {
            keychain,
            file: in_file.len(),
            user: custom(Ok(self.user_config())),
            project: custom(self.project_config()),
        }
    }

    /// Variables that hold a value and could still supply a key; teff cannot unset them.
    fn env_names(&self) -> Vec<String> {
        let mut names = BTreeSet::new();
        let catalogue = self.catalogue();
        for id in self.candidates() {
            if let Some(p) = catalogue.provider(&id) {
                names.extend(p.key_env.iter().cloned());
            }
        }
        for s in self.configs().iter().flat_map(|p| sections(p)) {
            names.extend(s.key_env);
            if !is_default(&self.home, &s.id) {
                names.insert(format!("{}_API_KEY", s.id.to_ascii_uppercase().replace('-', "_")));
            }
        }
        names
            .into_iter()
            .filter(|n| (self.env)(n).is_some_and(|v| !v.trim().is_empty()))
            .collect()
    }

    /// The deletion: one line per thing removed or failed, and whether a config file changed.
    pub(crate) fn wipe(&self) -> (Vec<String>, bool) {
        let mut out = Vec::new();
        let (mut keys_removed, mut customs_removed) = (0usize, 0usize);
        // Read before the sections go: a removed provider's variable can still hold a value.
        let env_names = self.env_names();

        let mut failures = BTreeSet::new();
        for id in self.candidates() {
            let named = self.vault.names(&id).len().max(1);
            match self.vault.delete(&id) {
                Ok(true) => {
                    keys_removed += 1;
                    out.push(format!("removed {named} key(s) of {id}"));
                }
                Ok(false) => {}
                // One line per distinct failure, not one per provider.
                Err(e) if failures.insert(e.clone()) => out.push(format!("could not remove the key of {id}: {e}")),
                Err(_) => {}
            }
        }

        let marker = self.home.root().join("key-migration.json");
        // The index and the migration marker stay while a key is left, so it can be found and removed later.
        let (credentials, index_files) = (self.home.credentials_json(), [self.names_file(), marker]);
        let files = std::iter::once(credentials).chain(index_files.iter().filter(|_| failures.is_empty()).cloned());
        for file in files {
            match std::fs::remove_file(&file) {
                Ok(()) => out.push(format!("removed {}", file.display())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => out.push(format!("could not remove {}: {}", file.display(), e.kind())),
            }
        }
        if !failures.is_empty() {
            for file in index_files.iter().filter(|f| f.exists()) {
                out.push(format!("kept {}: a key could not be removed", file.display()));
            }
        }

        let project = match self.project_config() {
            Ok(path) => Some(path),
            Err(e) => {
                out.push(e);
                None
            }
        };
        for path in std::iter::once(self.user_config()).chain(project) {
            customs_removed += self.remove_custom(&path, &mut out);
        }

        if !env_names.is_empty() {
            out.push(format!("still set in your environment: {}", env_names.join(", ")));
        }
        out.push(format!("Removed {keys_removed} keys and {customs_removed} custom providers"));
        out.push("other projects' config files are not touched".to_string());
        (out, customs_removed > 0)
    }

    /// Removes the custom provider sections of one config file; how many went.
    fn remove_custom(&self, path: &Path, out: &mut Vec<String>) -> usize {
        let custom: Vec<String> = sections(path).into_iter().map(|s| s.id).filter(|id| !is_default(&self.home, id)).collect();
        if custom.is_empty() {
            return 0;
        }
        let mut text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(e) => {
                out.push(format!("could not read {}: {}", path.display(), e.kind()));
                return 0;
            }
        };
        let mut removed = Vec::new();
        for id in custom {
            match remove_section(&text, &id) {
                Ok(Some(next)) => {
                    text = next;
                    removed.push(id);
                }
                Ok(None) => {}
                Err(e) => out.push(format!("could not remove custom provider {id} from {}: {e}", path.display())),
            }
        }
        if removed.is_empty() {
            return 0;
        }
        if let Err(e) = std::fs::write(path, text) {
            out.push(format!("could not write {}: {}", path.display(), e.kind()));
            return 0;
        }
        for id in &removed {
            out.push(format!("removed custom provider {id} from {}", path.display()));
        }
        removed.len()
    }
}

/// The `[providers.<id>]` sections of a config file with their `key_env`; none when it is missing or unparsable.
fn sections(path: &Path) -> Vec<Section> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(table) = text.parse::<toml::Table>() else {
        return Vec::new();
    };
    let Some(providers) = table.get("providers").and_then(|p| p.as_table()) else {
        return Vec::new();
    };
    providers
        .iter()
        .map(|(id, v)| Section {
            id: id.clone(),
            key_env: v.get("key_env").and_then(|k| k.as_str()).map(str::to_string),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::Duration;

    use teff_core::protocol::{Event, FrontEnd, Op, TextKind};
    use teff_core::session::Approvals;
    use teff_core::testing::{ScriptedProvider, engine_with, test_home, text_reply};
    use teff_provider::keys::{KeychainBackend, Secret};

    use super::*;

    const KEY: &str = "sk-or-v1-0123456789abcdef0123456789abWXYZ";
    const FILE_KEY: &str = "gsk-file-0123456789abcdef0123456789QRST";
    const ENV_VALUE: &str = "env-secret-0123456789abcdef-never-shown";

    #[derive(Clone, Default)]
    struct FakeKeychain(Arc<Mutex<HashMap<String, String>>>);

    impl KeychainBackend for FakeKeychain {
        fn get(&self, provider: &str) -> Option<String> {
            self.0.lock().unwrap().get(provider).cloned()
        }

        fn set(&self, provider: &str, key: &str) -> Result<(), String> {
            self.0.lock().unwrap().insert(provider.into(), key.into());
            Ok(())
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
        keychain: FakeKeychain,
        script: ScriptedProvider,
        commands: Vec<String>,
    }

    async fn until(front: &mut FrontEnd, stop: impl Fn(&Event) -> bool) -> Vec<Event> {
        let mut out = Vec::new();
        loop {
            let e = tokio::time::timeout(Duration::from_secs(60), front.events.recv())
                .await
                .expect("timed out waiting for an event")
                .expect("the event channel closed");
            let done = stop(&e);
            out.push(e);
            if done {
                return out;
            }
        }
    }

    /// Everything emitted before the engine reports an unknown command: commands run one at a time.
    async fn fence(front: &mut FrontEnd) -> Vec<Event> {
        let op = Op::SlashCommand { name: "zz-sentinel".into(), args: String::new() };
        front.ops.send(op).await.unwrap();
        let mut events =
            until(front, |e| matches!(e, Event::Error { message } if message.contains("zz-sentinel"))).await;
        events.pop();
        events
    }

    fn command_names(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::CommandList { commands } => Some(commands.iter().map(|c| c.name.clone())),
                _ => None,
            })
            .flatten()
            .collect()
    }

    impl Session {
        /// A session (command registered when `register`) with fake-keychain keys for `openrouter`, `anthropic` and a file key for `groq`.
        async fn new(register: bool) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("proj");
            std::fs::create_dir_all(&root).unwrap();
            let home = TeffHome::at(test_home(&root));
            std::fs::create_dir_all(home.root()).unwrap();
            let keychain = FakeKeychain::default();
            let vault: Vault = Arc::new(OsVault::with_keychain(home.credentials_json(), Box::new(keychain.clone())));
            vault.set("openrouter", &Secret::new(KEY)).unwrap();
            vault.set("anthropic", &Secret::new(KEY)).unwrap();
            std::fs::write(home.credentials_json(), format!("{{\"groq\": \"{FILE_KEY}\"}}\n")).unwrap();
            let script = ScriptedProvider::new(vec![text_reply("fine")]);
            let launch = root.clone();
            let (mut front, handle) = engine_with(&root, script.clone(), Approvals::Interactive, move |b| {
                if !register {
                    return;
                }
                let env: EnvFn = Arc::new(|name| match name {
                    "OPENROUTER_API_KEY" | "MINE_TOKEN" => Some(ENV_VALUE.into()),
                    _ => None,
                });
                let registry = b.get::<Registry>().expect("the registry");
                registry.register(Arc::new(WipeCredentials::new(home, launch, vault, env)));
            });
            let list = until(&mut front, |e| matches!(e, Event::CommandList { .. })).await;
            Session { _tmp: tmp, root, front, handle, keychain, script, commands: command_names(&list) }
        }

        fn home(&self) -> TeffHome {
            TeffHome::at(test_home(&self.root))
        }

        fn user_config(&self) -> PathBuf {
            self.home().config_toml()
        }

        fn project_config(&self) -> PathBuf {
            self.root.join(".teff").join("config.toml")
        }

        fn seed_configs(&self) {
            std::fs::write(
                self.user_config(),
                "# my providers\n[providers.openrouter]\nkey_env = \"OPENROUTER_API_KEY\"\n\n# mine\n[providers.mine]\nbase_url = \"https://example.invalid/v1\"\nformat = \"chat\"\nkey_env = \"MINE_TOKEN\"\n",
            )
            .unwrap();
            std::fs::create_dir_all(self.root.join(".teff")).unwrap();
            std::fs::write(
                self.project_config(),
                "[providers.theirs]\nbase_url = \"https://example.invalid/v2\"\nformat = \"chat\"\n\n[providers.anthropic]\nkey_env = \"ANTHROPIC_API_KEY\"\n",
            )
            .unwrap();
        }

        async fn command(&mut self, args: &str) -> Vec<Event> {
            let op = Op::SlashCommand { name: "wipe-credentials".into(), args: args.into() };
            self.front.ops.send(op).await.unwrap();
            fence(&mut self.front).await
        }

        async fn key(&mut self, key: &str, input: Option<&str>) -> Vec<Event> {
            let op = Op::MenuAction {
                menu: MENU.into(),
                row: Some("keychain".into()),
                key: key.into(),
                input: input.map(str::to_owned),
            };
            self.front.ops.send(op).await.unwrap();
            fence(&mut self.front).await
        }

        fn untouched(&self) -> bool {
            self.keychain.get("openrouter:default").is_some()
                && self.keychain.get("anthropic:default").is_some()
                && self.home().credentials_json().exists()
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

    fn menus(events: &[Event]) -> Vec<&Event> {
        events.iter().filter(|e| matches!(e, Event::Menu { .. })).collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_menu_counts_what_it_found_and_takes_only_y_n_esc() {
        let mut s = Session::new(true).await;
        s.seed_configs();
        let events = s.command("").await;
        let [Event::Menu { menu, title, rows, keys, .. }] = menus(&events)[..] else {
            panic!("one menu: {events:?}");
        };
        assert_eq!((menu.as_str(), title.as_str()), ("wipe-credentials", "Delete every stored key and custom provider"));
        let counts: Vec<(&str, &str)> = rows.iter().map(|r| (r.key.as_str(), r.cells[1].as_str())).collect();
        assert_eq!(counts, [("keychain", "2"), ("file", "1"), ("user", "1"), ("project", "1")]);
        let names: Vec<(&str, &str)> = keys.iter().map(|k| (k.key.as_str(), k.label.as_str())).collect();
        assert_eq!(names, [("y", "delete"), ("n", "cancel"), ("esc", "cancel")]);
        assert!(keys.iter().all(|k| k.prompt.is_none()), "no text prompt");
        assert!(s.untouched());
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn arguments_and_yes_delete_nothing() {
        let mut s = Session::new(true).await;
        s.seed_configs();
        for args in ["now", "--yes", "y"] {
            let events = s.command(args).await;
            assert_eq!(lines(&events), ["usage: /wipe-credentials"], "{args}");
            assert!(menus(&events).is_empty(), "{args}");
        }
        assert!(s.untouched());
        assert!(std::fs::read_to_string(s.user_config()).unwrap().contains("[providers.mine]"));
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn n_esc_other_keys_and_a_y_with_typed_input_keep_everything() {
        let mut s = Session::new(true).await;
        s.seed_configs();
        for (key, input) in [("n", None), ("esc", None), ("Y", None), ("enter", None), ("y", Some("yes")), ("y", Some(""))] {
            s.command("").await;
            let events = s.key(key, input).await;
            assert_eq!(lines(&events), ["kept everything"], "{key} {input:?}");
            assert!(events.iter().any(|e| matches!(e, Event::MenuClosed { menu } if menu == MENU)), "{key}");
            assert!(s.untouched(), "{key} {input:?}");
            assert!(std::fs::read_to_string(s.user_config()).unwrap().contains("[providers.mine]"));
        }
        // With no menu open a stray key reaches no command.
        let events = s.key("y", None).await;
        assert!(s.untouched(), "{events:?}");
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn y_deletes_keys_and_custom_sections_and_prints_no_key() {
        let mut s = Session::new(true).await;
        s.seed_configs();
        let mut events = s.command("").await;
        events.extend(s.key("y", None).await);

        assert_eq!(s.keychain.get("openrouter:default"), None);
        assert_eq!(s.keychain.get("anthropic:default"), None);
        assert!(!s.home().credentials_json().exists());
        let user = std::fs::read_to_string(s.user_config()).unwrap();
        assert!(user.contains("[providers.openrouter]") && user.contains("# my providers"), "{user}");
        assert!(!user.contains("providers.mine") && !user.contains("example.invalid"), "{user}");
        let project = std::fs::read_to_string(s.project_config()).unwrap();
        assert!(project.contains("[providers.anthropic]") && !project.contains("theirs"), "{project}");

        let out = lines(&events);
        for id in ["anthropic", "groq", "openrouter"] {
            assert!(out.iter().any(|l| l.starts_with("removed ") && l.ends_with(&format!(" key(s) of {id}"))), "{id}: {out:?}");
        }
        assert!(out.iter().any(|l| l.starts_with("removed custom provider mine from ")), "{out:?}");
        assert!(out.iter().any(|l| l.starts_with("removed custom provider theirs from ")), "{out:?}");
        let env_line = "still set in your environment: MINE_TOKEN, OPENROUTER_API_KEY".to_string();
        assert!(out.contains(&env_line), "{out:?}");
        assert!(out.contains(&"Removed 3 keys and 2 custom providers".to_string()), "{out:?}");
        assert_eq!(out.last().unwrap(), "other projects' config files are not touched");

        let flow = format!("{events:?}");
        for secret in [KEY, FILE_KEY, ENV_VALUE] {
            assert!(!flow.contains(secret), "a key reached the front end");
        }
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_step_prints_its_sentence_and_the_rest_continue() {
        let mut s = Session::new(true).await;
        s.seed_configs();
        // A user config that is not TOML cannot be edited; the keys and the project still go.
        std::fs::write(s.user_config(), "[providers.mine\n").unwrap();
        s.command("").await;
        let out = lines(&s.key("y", None).await);
        assert_eq!(s.keychain.get("openrouter:default"), None);
        assert!(!std::fs::read_to_string(s.project_config()).unwrap().contains("theirs"));
        assert_eq!(out.last().unwrap(), "other projects' config files are not touched");
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_model_request_mentions_the_command() {
        let mut s = Session::new(true).await;
        s.seed_configs();
        s.front.ops.send(Op::SlashCommand { name: "help".into(), args: String::new() }).await.unwrap();
        fence(&mut s.front).await;
        s.command("").await;
        s.key("y", None).await;
        s.front.ops.send(Op::UserPrompt { text: "hello".into(), images: Vec::new() }).await.unwrap();
        until(&mut s.front, |e| matches!(e, Event::TurnEnded { .. })).await;

        let requests = s.script.requests();
        assert!(!requests.is_empty());
        let sent = format!("{requests:?}").to_ascii_lowercase();
        assert!(!sent.contains("wipe"), "a request mentions the command");
        s.finish().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_the_front_end_command_list_has_it() {
        // A session built the way `headless` builds one: no builder, so no binary commands.
        let headless = Session::new(false).await;
        assert!(!headless.commands.is_empty());
        assert!(!headless.commands.contains(&"wipe-credentials".to_string()));
        headless.finish().await;
        let interactive = Session::new(true).await;
        assert!(interactive.commands.contains(&"wipe-credentials".to_string()));
        interactive.finish().await;
    }

    /// A keychain with no usable service: nothing is stored and every delete fails.
    struct NoService;

    impl KeychainBackend for NoService {
        fn get(&self, _provider: &str) -> Option<String> {
            None
        }

        fn set(&self, _provider: &str, _key: &str) -> Result<(), String> {
            Err("keychain: no secret service".into())
        }

        fn delete(&self, _provider: &str) -> Result<bool, String> {
            Err("keychain: no secret service".into())
        }
    }

    /// A scan over a fresh home and project, with `keychain` behind the vault.
    fn scan_over(tmp: &Path, keychain: Box<dyn KeychainBackend>) -> Scan {
        let home = TeffHome::at(tmp.join("teff-home"));
        let launch = tmp.join("proj");
        std::fs::create_dir_all(home.root()).unwrap();
        std::fs::create_dir_all(&launch).unwrap();
        let vault: Vault = Arc::new(OsVault::with_keychain(home.credentials_json(), keychain));
        Scan { home, launch, vault, env: Arc::new(|_| None) }
    }

    #[test]
    fn an_unreachable_keychain_still_counts_the_file_key_and_prints_no_per_provider_error() {
        let tmp = tempfile::tempdir().unwrap();
        let scan = scan_over(tmp.path(), Box::new(NoService));
        std::fs::write(scan.home.credentials_json(), format!("{{\"groq\": \"{FILE_KEY}\"}}\n")).unwrap();
        let (out, _) = scan.wipe();
        assert!(!scan.home.credentials_json().exists());
        assert!(out.contains(&"removed 1 key(s) of groq".to_string()), "{out:?}");
        assert!(out.contains(&"Removed 1 keys and 0 custom providers".to_string()), "{out:?}");
        assert!(!out.iter().any(|l| l.starts_with("could not remove the key of")), "{out:?}");
    }

    #[test]
    fn a_provider_only_in_the_refreshed_catalogue_is_default_and_its_key_is_wiped() {
        let tmp = tempfile::tempdir().unwrap();
        let keychain = FakeKeychain::default();
        let scan = scan_over(tmp.path(), Box::new(keychain.clone()));
        // A refreshed catalogue with two providers this build's snapshot does not list.
        let mut fresh = catalogue::embedded().clone();
        for id in ["freshprov", "freshonly"] {
            let mut extra = fresh.providers[0].clone();
            extra.id = id.to_string();
            fresh.providers.push(extra);
        }
        let cache = scan.home.cache();
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join(teff_provider::probe::CATALOGUE_FILE), catalogue::to_snapshot(&fresh).unwrap()).unwrap();
        keychain.set("freshprov", KEY).unwrap();
        keychain.set("freshonly", KEY).unwrap();
        keychain.set("vercel", KEY).unwrap();
        keychain.set("typesafe", KEY).unwrap();
        std::fs::write(
            scan.user_config(),
            "[providers.freshprov]\nkey_env = \"FRESH_KEY\"\n\n[providers.mine]\nbase_url = \"https://example.invalid/v1\"\nformat = \"chat\"\n",
        )
        .unwrap();
        let (out, _) = scan.wipe();
        for id in ["freshprov", "freshonly", "vercel", "typesafe"] {
            assert_eq!(keychain.get(id), None, "{id}: {out:?}");
        }
        let user = std::fs::read_to_string(scan.user_config()).unwrap();
        assert!(user.contains("[providers.freshprov]"), "a catalogue provider is not custom: {user}");
        assert!(!user.contains("providers.mine"), "{user}");
    }

    #[test]
    fn only_the_interactive_launch_registers_it() {
        let launch = include_str!("launch.rs");
        let (interactive, headless) = launch.split_once("pub async fn headless").expect("headless launch");
        assert_eq!(interactive.matches("commands_creds::register").count(), 1);
        assert_eq!(headless.matches("commands_creds").count(), 0);
    }
}

#[cfg(test)]
#[path = "tests44/44_19_wipe_failed_delete.rs"]
mod t44_19_wipe_failed_delete;
