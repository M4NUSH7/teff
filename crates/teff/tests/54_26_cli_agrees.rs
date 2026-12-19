//! The command line says what a session would do: key sources, refused settings, decision providers.

mod common;

use std::path::PathBuf;
use std::process::{Command, Output};

use teff_provider::Secret;
use teff_provider::decision_family::{ListEntry, pick};
use teff_provider::decisions::Family;
use teff_provider::keys::{KeyVault, KeychainBackend, OsVault};

const ENV_KEY: &str = "qJ7vXp2LmN9rTs4wKd8eHf3y";
const FILE_KEY: &str = "Bz6cQa1oWu5iRg0tMx4nPk8s";
const OTHER_KEY: &str = "Dv2jLh6bEy9cUa3fZo7mSq5x";
/// A closed local port: a probe of any provider ends on this machine.
const DEAD: &str = "http://127.0.0.1:9/v1";

const OPENROUTER_LIST: &str = include_str!("../../teff-provider/tests/fixtures/decision_lists/openrouter.json");
const OPENCODE_LIST: &str = include_str!("../../teff-provider/tests/fixtures/decision_lists/opencode-go.json");
const DECISION_PROVIDERS: &str = include_str!("../../teff-provider/catalogue/decisions.json");

/// A keychain that is not there, so a stored key lands in the credentials file.
struct NoKeychain;

impl KeychainBackend for NoKeychain {
    fn get(&self, _account: &str) -> Option<String> {
        None
    }

    fn set(&self, _account: &str, _key: &str) -> Result<(), String> {
        Err("keychain: not available".into())
    }

    fn delete(&self, _account: &str) -> Result<bool, String> {
        Ok(false)
    }
}

fn decision_provider_ids() -> Vec<String> {
    let data: serde_json::Value = serde_json::from_str(DECISION_PROVIDERS).unwrap();
    data["providers"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap().to_string()).collect()
}

struct World {
    tmp: tempfile::TempDir,
    home: PathBuf,
    project: PathBuf,
}

impl World {
    /// A home whose decision providers all point at a closed port, plus one provider with a key in the file.
    fn new() -> World {
        let tmp = tempfile::tempdir().unwrap();
        let (home, project) = (tmp.path().join("home"), tmp.path().join("project"));
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        let mut config = String::new();
        for id in decision_provider_ids() {
            config.push_str(&format!("[providers.{id}]\nbase_url = \"{DEAD}\"\n"));
        }
        config.push_str(&format!("[providers.zz-file]\nbase_url = \"{DEAD}\"\nformat = \"chat_completions\"\n"));
        std::fs::write(home.join("config.toml"), config).unwrap();
        OsVault::with_keychain(home.join("credentials.json"), Box::new(NoKeychain))
            .set("zz-file", &Secret::new(FILE_KEY.to_string()))
            .unwrap();
        World { tmp, home, project }
    }

    fn config(&self) -> String {
        std::fs::read_to_string(self.home.join("config.toml")).unwrap()
    }

    /// Every key variable of the catalogue holds a made-up key, so no stored key of this machine is read for them.
    fn teff(&self, args: &[&str]) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_teff"));
        common::scrub_keys(&mut cmd);
        cmd.args(args).current_dir(&self.project).env("TEFF_HOME", &self.home);
        let user = self.tmp.path().join("user");
        cmd.env("HOME", &user).env("USERPROFILE", &user);
        for provider in &teff_provider::catalogue::embedded().providers {
            for name in &provider.key_env {
                cmd.env(name, if name == "OPENROUTER_API_KEY" { ENV_KEY } else { OTHER_KEY });
            }
        }
        cmd.output().unwrap()
    }
}

fn text(out: &Output) -> String {
    format!("{}{}", common::stdout(out), common::stderr(out))
}

/// The line about provider `id`: the one that has the id as a word of its own.
fn line_of<'a>(listed: &'a str, id: &str) -> &'a str {
    listed
        .lines()
        .find(|l| l.split_whitespace().any(|w| w.trim_matches(|c: char| !c.is_alphanumeric() && c != '-') == id))
        .unwrap_or_else(|| panic!("no line for {id}:\n{listed}"))
}

fn assert_no_key(said: &str) {
    for key in [ENV_KEY, FILE_KEY, OTHER_KEY] {
        for part in key.as_bytes().windows(8) {
            let part = std::str::from_utf8(part).unwrap();
            assert!(!said.contains(part), "a part of a key is printed: {said}");
        }
    }
}

#[test]
fn provider_list_shows_env_and_keychain() {
    let world = World::new();
    let listed = text(&world.teff(&["provider", "list"]));
    assert!(line_of(&listed, "openrouter").contains("env OPENROUTER_API_KEY"), "{listed}");
    let file = line_of(&listed, "zz-file");
    assert!(file.split_whitespace().any(|w| w.trim_matches(|c: char| !c.is_alphanumeric()) == "file"), "{listed}");
    assert!(!listed.contains("no providers configured"), "{listed}");
}

#[test]
fn no_key_is_ever_printed() {
    let world = World::new();
    let list = world.teff(&["provider", "list"]);
    let doctor = world.teff(&["doctor"]);
    let said = text(&list) + &text(&doctor);
    assert!(said.contains("openrouter"), "the providers are named:\n{said}");
    assert_no_key(&said);
}

#[test]
fn doctor_agrees_with_the_list() {
    let world = World::new();
    let listed = text(&world.teff(&["provider", "list"]));
    let doctor = text(&world.teff(&["doctor"]));
    for id in ["openrouter", "zz-file"] {
        let line = line_of(&listed, id).trim().to_string();
        assert!(doctor.contains(&line), "doctor does not show {line:?}:\n{doctor}");
    }
}

const BAD: &str = "context.compact_at does not accept \"banana\". It takes: ";

#[test]
fn a_bad_value_names_the_key() {
    let world = World::new();
    let before = world.config();
    let out = world.teff(&["config", "context.compact_at", "banana"]);
    let said = text(&out);
    assert!(!out.status.success(), "{said}");
    assert!(said.contains(BAD), "{said}");
    let (_, rest) = said.split_once("Nothing was changed in ").unwrap_or_else(|| panic!("{said}"));
    assert!(rest.contains("config.toml"), "the file is named: {said}");
    assert!(!said.contains("line 1"), "{said}");
    assert_eq!(world.config(), before);
}

#[test]
fn an_unknown_key_offers_the_nearest() {
    let out = World::new().teff(&["config", "context.compact_att", "0.5"]);
    let said = text(&out);
    assert!(!out.status.success(), "{said}");
    let (_, nearest) = said
        .split_once("No setting named context.compact_att. Nearest: ")
        .unwrap_or_else(|| panic!("{said}"));
    assert!(nearest.lines().next().unwrap_or("").contains("context.compact_at"), "{said}");
}

#[test]
fn set_is_checked_for_every_subcommand() {
    let world = World::new();
    let subcommands: [&[&str]; 6] =
        [&["doctor"], &["run", "hello"], &["config", "commands"], &["provider", "list"], &["projects", "list"], &["mcp", "list"]];
    for sub in subcommands {
        for (set, sentence) in
            [("context.compact_at=banana", BAD), ("context.compact_att=1", "No setting named context.compact_att. ")]
        {
            let mut args = vec!["--set", set];
            args.extend_from_slice(sub);
            let out = world.teff(&args);
            assert_eq!(out.status.code(), Some(2), "{args:?}: {}", text(&out));
            assert!(text(&out).contains(sentence), "{args:?}: {}", text(&out));
        }
    }
}

#[test]
fn doctor_shows_overrides() {
    let said = text(&World::new().teff(&["--set", "judge.decide_per_turn=5", "doctor"]));
    let (_, after) = said.split_once("overrides for this run").unwrap_or_else(|| panic!("{said}"));
    assert!(after.contains("judge.decide_per_turn") && after.contains('5'), "{said}");
}

#[test]
fn provider_decisions_lists_the_seven() {
    let world = World::new();
    let cache = teff_store::TeffHome::at(&world.home).cache();
    std::fs::create_dir_all(&cache).unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let mut picks = Vec::new();
    for (id, list) in [("openrouter", OPENROUTER_LIST), ("opencode-go", OPENCODE_LIST)] {
        let value: serde_json::Value = serde_json::from_str(list).unwrap();
        let models: Vec<String> =
            value["data"].as_array().unwrap().iter().map(|m| m["id"].as_str().unwrap().to_string()).collect();
        let entries: Vec<ListEntry> =
            models.iter().map(|m| ListEntry { id: m.clone(), ..Default::default() }).collect();
        let found: Vec<String> = Family::ALL.into_iter().filter_map(|f| pick(f, &entries)).map(|p| p.id).collect();
        assert!(!found.is_empty(), "the recorded list of {id} holds a decision model");
        picks.push((id, found));
        let file = teff_provider::model_list::ListFile { fetched_at: now, models };
        teff_provider::model_list::write(&cache, id, &file).unwrap();
    }
    let out = world.teff(&["provider", "decisions"]);
    let listed = text(&out);
    assert!(out.status.success(), "{listed}");
    for id in decision_provider_ids() {
        line_of(&listed, &id);
    }
    for (id, found) in picks {
        let line = line_of(&listed, id);
        assert!(found.iter().any(|model| line.contains(model.as_str())), "{id}: {line:?} names none of {found:?}");
    }
    assert_no_key(&listed);
}
