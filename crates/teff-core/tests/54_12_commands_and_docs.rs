//! Frozen tests of commands and their arguments: refusals, old names, and the list the commands page gives (54-12).

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::collections::BTreeSet;
use std::sync::Arc;

use commands_common::*;
use futures_util::future::BoxFuture;
use teff_core::commands::{Command, CommandSpec, Registry, say};
use teff_core::engine::CommandCx;
use teff_core::protocol::{CommandInfo, Event, FrontEnd, Op};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with};

const PAGE: &str = include_str!("../../../docs/commands.md");

/// A command that says its own name and arguments.
struct Stub {
    spec: CommandSpec,
}

impl Command for Stub {
    fn spec(&self) -> &CommandSpec {
        &self.spec
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move { say(cx, &format!("stub {} [{args}]", self.spec.name)) })
    }
}

fn session(env: &Env, stubs: &'static [&'static str]) -> (FrontEnd, SessionHandle) {
    engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, move |b| {
        let registry = b.get::<Registry>().expect("the registry is installed");
        for name in stubs {
            let spec = CommandSpec::new(name, "a stub", &format!("/{name}"));
            registry.register(Arc::new(Stub { spec }));
        }
    })
}

async fn listed(front: &mut FrontEnd) -> Vec<CommandInfo> {
    let (_, events) = start(front).await;
    match events.into_iter().last() {
        Some(Event::CommandList { commands }) => commands,
        other => panic!("no command list: {other:?}"),
    }
}

/// The rows of `What can follow it`: the command, its backticked words and the whole cell.
fn page_rows() -> Vec<(String, BTreeSet<String>, String)> {
    PAGE.lines()
        .skip_while(|line| !line.starts_with("| Command | What can follow it |"))
        .skip(2)
        .take_while(|line| line.starts_with('|'))
        .map(|line| {
            let mut cells = line.trim_matches('|').splitn(2, '|');
            let name = cells.next().unwrap_or_default().trim().trim_matches('`').trim_start_matches('/').to_string();
            let cell = cells.next().unwrap_or_default().trim().to_string();
            let words = cell.split('`').skip(1).step_by(2).map(str::to_string).collect();
            (name, words, cell)
        })
        .collect()
}

fn page_words(name: &str) -> BTreeSet<String> {
    let row = page_rows().into_iter().find(|(n, ..)| n == name);
    row.unwrap_or_else(|| panic!("the page has no row for /{name}")).1
}

fn offered(rows: &[CommandInfo], name: &str) -> BTreeSet<String> {
    let row = rows.iter().find(|r| !r.hidden && r.name == name);
    row.unwrap_or_else(|| panic!("no row /{name}")).args.iter().cloned().collect()
}

/// Sends a command that may end the session and reads until `sentence` or the end.
async fn answered(front: &mut FrontEnd, name: &str, args: &str, sentence: &str) -> Vec<Event> {
    front.ops.send(Op::SlashCommand { name: name.into(), args: args.into() }).await.unwrap();
    until(front, |e| matches!(e, Event::SessionEnded) || format!("{e:?}").contains(sentence)).await
}

#[tokio::test]
async fn no_argument_commands_refuse() {
    for name in ["compact", "handoff", "new", "quit"] {
        let env = Env::new();
        let (mut front, handle) = session(&env, &[]);
        start(&mut front).await;
        let sentence = format!("/{name} takes no argument. Next: send /{name} alone.");
        let events = answered(&mut front, name, "zz", &sentence).await;
        assert!(format!("{events:?}").contains(&sentence), "/{name}: {events:?}");
        assert!(!events.iter().any(|e| matches!(e, Event::SessionStarted { .. } | Event::SessionEnded)), "/{name}: {events:?}");
        let after = command(&mut front, "help", "keys").await;
        assert!(!after.is_empty(), "/{name}: the session still answers");
        finish(front, handle).await;
    }
    let env = Env::new();
    let (mut front, handle) = session(&env, &[]);
    start(&mut front).await;
    let events = command(&mut front, "context", "zz").await;
    assert!(format!("{events:?}").contains("does not take"), "{events:?}");
    finish(front, handle).await;
}

#[tokio::test]
async fn old_names_are_unknown_aliases_resolve() {
    let env = Env::new();
    let (mut front, handle) = session(&env, &["exit", "usage", "clear"]);
    let rows = listed(&mut front).await;
    for name in ["exit", "usage", "clear"] {
        let row = rows.iter().find(|r| r.name == name);
        assert!(row.is_none_or(|r| r.canonical.is_none()), "/{name} is no old name of another command: {row:?}");
    }
    finish(front, handle).await;

    let env = Env::new();
    let (mut front, handle) = session(&env, &["provider"]);
    start(&mut front).await;
    for name in ["exit", "usage", "clear"] {
        let errors = errors(&command(&mut front, name, "").await);
        assert!(errors.iter().any(|e| e.starts_with(&format!("unknown command /{name}"))), "/{name}: {errors:?}");
    }
    let alias = format!("{:?}", command(&mut front, "login", "zz").await);
    let primary = format!("{:?}", command(&mut front, "providers", "zz").await);
    assert_eq!(alias, primary);
    assert!(primary.contains("does not take"), "{primary}");
    finish(front, handle).await;
}

#[tokio::test]
async fn permissions_and_login_match_the_page() {
    let env = Env::new();
    let (mut front, handle) = session(&env, &["provider"]);
    let rows = listed(&mut front).await;
    assert_eq!(offered(&rows, "permissions"), page_words("permissions"));
    assert_eq!(offered(&rows, "providers"), page_words("providers"));
    assert!(!PAGE.contains("### Old names that still work"), "the rows of old names are gone");
    finish(front, handle).await;
}

#[tokio::test]
async fn an_unknown_argument_lists_the_known() {
    let env = Env::new();
    let (mut front, handle) = session(&env, &[]);
    start(&mut front).await;
    let said = format!("{:?}", command(&mut front, "permissions", "banana").await);
    assert!(said.contains("/permissions does not take") && said.contains("banana"), "{said}");
    assert!(said.contains("It takes: "), "{said}");
    for word in page_words("permissions") {
        assert!(said.contains(&word), "{word}: {said}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn completion_offers_the_same_list() {
    let env = Env::new();
    let (mut front, handle) = session(&env, &["provider"]);
    let rows = listed(&mut front).await;
    for name in ["permissions", "providers"] {
        let said = format!("{:?}", command(&mut front, name, "banana").await);
        let list = said.split("It takes: ").nth(1).unwrap_or_else(|| panic!("/{name}: {said}"));
        let list = list.split('.').next().unwrap_or_default();
        let taken: BTreeSet<String> = list.split(", ").map(str::to_string).collect();
        assert_eq!(taken, offered(&rows, name), "/{name}");
    }
    finish(front, handle).await;
}

#[tokio::test]
async fn every_command_of_the_page_is_in_the_table() {
    let env = Env::new();
    let (mut front, handle) = session(&env, &["provider"]);
    let rows = listed(&mut front).await;
    let page = page_rows();
    assert_eq!(page.len(), 17, "{page:?}");
    for (name, ..) in &page {
        assert!(rows.iter().any(|r| !r.hidden && &r.name == name), "/{name} is on the page and not in the list");
    }
    for name in ["permissions", "providers"] {
        assert_eq!(offered(&rows, name), page_words(name), "/{name}");
    }
    let bare: Vec<&str> = page.iter().filter(|(.., cell)| cell == "nothing").map(|(name, ..)| name.as_str()).collect();
    assert_eq!(bare, ["new", "compact", "handoff", "quit"]);
    for name in bare.iter().filter(|name| **name != "quit") {
        assert!(offered(&rows, name).is_empty(), "/{name}");
        let said = format!("{:?}", command(&mut front, name, "zz").await);
        assert!(said.contains("takes no argument"), "/{name}: {said}");
    }
    finish(front, handle).await;
}
