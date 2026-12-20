//! Frozen tests of command answers: an answer of several lines is one block.

#[path = "suite/commands_common/mod.rs"]
mod commands_common;

use std::sync::Arc;

use commands_common::*;
use futures_util::future::BoxFuture;
use teff_core::commands::{Command, CommandSpec, Registry, say_lines, say_sections};
use teff_core::engine::CommandCx;
use teff_core::protocol::{Event, TextKind};
use teff_core::session::Approvals;
use teff_core::testing::{ScriptedProvider, engine_with};

/// `/rows-probe {case}` answers through `say_lines` or `say_sections`.
struct Rows(CommandSpec);

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_string()).collect()
}

fn group(title: &str, lines: &[&str]) -> (String, Vec<String>) {
    (title.to_string(), strings(lines))
}

impl Command for Rows {
    fn spec(&self) -> &CommandSpec {
        &self.0
    }

    fn run<'a>(&'a self, args: &'a str, cx: &'a mut CommandCx<'_>) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            match args {
                "three" => say_lines(cx, &strings(&["alpha", "bravo", "charlie"])).await,
                "one" => say_lines(cx, &strings(&["alpha"])).await,
                "none" => say_lines(cx, &[]).await,
                "groups" => {
                    let groups = [group("first group", &["alpha", "bravo"]), group("empty group", &[]), group("last group", &["charlie"])];
                    say_sections(cx, &groups).await;
                }
                "bare" => say_sections(cx, &[group("empty group", &[])]).await,
                _ => {}
            }
        })
    }
}

/// Every text block of `/rows-probe {case}`, with its kind.
async fn answer(case: &str) -> Vec<(TextKind, String)> {
    let env = Env::new();
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |b| {
        let rows = Rows(CommandSpec::new("rows-probe", "a probe", "/rows-probe"));
        b.get::<Registry>().expect("the registry is installed").register(Arc::new(rows));
    });
    start(&mut front).await;
    let events = command(&mut front, "rows-probe", case).await;
    finish(front, handle).await;
    events
        .into_iter()
        .filter_map(|e| match e {
            Event::Text { kind, text, done: true } => Some((kind, text)),
            _ => None,
        })
        .collect()
}

fn finding(text: &str) -> (TextKind, String) {
    (TextKind::Finding, text.to_string())
}

#[tokio::test]
async fn several_lines_are_one_finding() {
    assert_eq!(answer("three").await, [finding("alpha\nbravo\ncharlie")]);
    assert_eq!(answer("one").await, [finding("alpha")]);
    assert!(answer("none").await.is_empty(), "none");
}

#[tokio::test]
async fn grouped_lines_are_one_finding_with_their_titles() {
    assert_eq!(answer("groups").await, [finding("first group\nalpha\nbravo\nlast group\ncharlie")]);
    assert!(answer("bare").await.is_empty(), "bare");
}
