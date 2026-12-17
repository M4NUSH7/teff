//! `/hooks`: the empty state, the list menu and the template flow that appends a `[[hooks]]` entry.

use crate::commands_common;

use commands_common::*;
use teff_core::commands::confirm::TRUSTED_NOTE;
use teff_core::protocol::{Event, MenuEmpty};
use teff_core::testing::ScriptedProvider;

const CLI: &str = "add a [[hooks]] entry to ~/.teff/config.toml; /settings hooks lists the keys";

fn read_doc(path: &std::path::Path) -> toml_edit::DocumentMut {
    std::fs::read_to_string(path).unwrap().parse().unwrap()
}

#[tokio::test]
async fn hooks_with_none_send_the_empty_state_and_the_list_is_a_menu() {
    let env = Env::new();
    {
        let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
        start(&mut front).await;
        let events = command(&mut front, "hooks", "").await;
        let Some(Event::Menu { columns, rows, keys, empty, footer, .. }) = menu_event(&events, "hooks") else {
            panic!("no hooks menu: {events:?}");
        };
        assert!(columns.len() >= 2 && columns.iter().all(|c| !c.is_empty()), "{columns:?}");
        assert!(rows.is_empty());
        assert_eq!(
            empty,
            &Some(MenuEmpty {
                status: "No hooks yet.".into(),
                key: Some("a".into()),
                action: Some("Add one from a template".into()),
                cli: Some(CLI.into()),
            })
        );
        assert_eq!(keys.iter().map(|k| k.key.as_str()).collect::<Vec<_>>(), ["a", "esc"]);
        assert_eq!(footer, &None);
        finish(front, handle).await;
    }
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(
        env.home().join("config.toml"),
        "[[hooks]]\nevent = \"turn_end\"\nrun = \"echo hi\"\n\n[[hooks]]\nevent = \"session_end\"\nrun = \"echo bye\"\n\n[[hooks]]\nevent = \"turn_end\"\nrun = \"echo again\"\n",
    )
    .unwrap();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    let events = command(&mut front, "hooks", "").await;
    let shown = menu_event(&events, "hooks").expect("the hooks menu");
    let shown_rows = menu_rows(shown);
    assert_eq!(shown_rows.len(), 3, "one row per hook: {shown_rows:?}");
    for ((_, cells), (event, run)) in shown_rows.iter().zip([("turn_end", "echo hi"), ("session_end", "echo bye"), ("turn_end", "echo again")]) {
        assert!(cells.iter().any(|c| c == event) && cells.iter().any(|c| c == run), "{event} {run}, in the order configured: {cells:?}");
    }
    let Event::Menu { keys, empty, .. } = shown else { unreachable!() };
    assert_eq!(keys.iter().map(|k| k.key.as_str()).collect::<Vec<_>>(), ["a", "esc"], "a is offered with hooks too");
    assert_eq!(empty, &None);
    finish(front, handle).await;
}

/// Opens the template menu, picks `template` with `command`, then the scope row.
async fn add(front: &mut teff_core::protocol::FrontEnd, template: &str, command_text: &str, scope: &str) -> Vec<Event> {
    command(front, "hooks", "").await;
    let templates = menu_action(front, "hooks", None, "a", None).await;
    assert!(menu_event(&templates, "hooks.template").is_some(), "{templates:?}");
    let scoped = menu_action(front, "hooks.template", Some(template), "enter", Some(command_text)).await;
    assert!(menu_event(&scoped, "hooks.scope").is_some(), "{scoped:?}");
    menu_action(front, "hooks.scope", Some(scope), "enter", None).await
}

#[tokio::test]
async fn the_template_menu_has_three_rows_with_default_commands() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    command(&mut front, "hooks", "").await;
    let events = menu_action(&mut front, "hooks", None, "a", None).await;
    let Some(Event::Menu { rows, .. }) = menu_event(&events, "hooks.template") else { panic!("{events:?}") };
    let shown: Vec<(&str, &str, &str)> = rows
        .iter()
        .map(|r| (r.cells[0].as_str(), r.cells[1].as_str(), r.prompt.as_ref().unwrap().initial.as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("Format after each edit", "post_tool", "cargo fmt"),
            ("Check before a commit", "pre_git", "cargo check"),
            ("Show git status when a session starts", "session_start", "git status --short"),
        ]
    );
    finish(front, handle).await;
}

#[tokio::test]
async fn each_template_appends_a_hook_entry_to_the_chosen_file_and_keeps_the_rest() {
    let env = Env::new();
    std::fs::create_dir_all(env.home()).unwrap();
    std::fs::write(env.home().join("config.toml"), "# my settings\n[general]\noutput_style = \"efficient\"\n").unwrap();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;

    let done = add(&mut front, "format", "cargo fmt --all", "user").await;
    assert!(
        findings(&done).contains(&"Added a post_tool hook that runs cargo fmt --all (saved to user)".to_string()),
        "{done:?}"
    );
    assert!(!findings(&done).contains(&TRUSTED_NOTE.to_string()), "a user hook needs no approval note");
    let done = add(&mut front, "check", "cargo check", "user").await;
    assert!(findings(&done).contains(&"Added a pre_git hook that runs cargo check (saved to user)".to_string()));
    let done = add(&mut front, "status", "git status --short", "project").await;
    let said = findings(&done);
    assert!(said.contains(&"Added a session_start hook that runs git status --short (saved to project)".to_string()), "{said:?}");
    assert!(said.contains(&TRUSTED_NOTE.to_string()), "a project hook adds the note: {said:?}");
    finish(front, handle).await;

    let user = env.home().join("config.toml");
    let text = std::fs::read_to_string(&user).unwrap();
    assert!(text.starts_with("# my settings\n[general]\noutput_style = \"efficient\"\n"), "comments and keys kept: {text}");
    let doc = read_doc(&user);
    let hooks = doc["hooks"].as_array_of_tables().expect("[[hooks]]");
    assert_eq!(hooks.len(), 2);
    let first = hooks.get(0).unwrap();
    assert_eq!(first["event"].as_str(), Some("post_tool"));
    assert_eq!(first["match"].as_str(), Some("edit"));
    assert_eq!(first["run"].as_str(), Some("cargo fmt --all"));
    assert_eq!(first["timeout_ms"].as_integer(), Some(5000));
    let second = hooks.get(1).unwrap();
    assert_eq!((second["event"].as_str(), second["match"].as_str()), (Some("pre_git"), Some("commit")));
    assert_eq!(second["run"].as_str(), Some("cargo check"));

    let project = read_doc(&env.root.join(".teff").join("config.toml"));
    let hooks = project["hooks"].as_array_of_tables().expect("[[hooks]] in the project file");
    assert_eq!(hooks.len(), 1);
    let only = hooks.get(0).unwrap();
    assert_eq!(only["event"].as_str(), Some("session_start"));
    assert!(only.get("match").is_none(), "no match for a template without one");
    assert_eq!(only["run"].as_str(), Some("git status --short"));
    // the written file is valid config: the settings load and the hooks are there
    let settings = teff_core::session::prepare_in(env.teff_home(), &env.root).unwrap().settings;
    assert_eq!(settings.config.hooks.len(), 2, "the user file loads; the project file waits for approval");
}

#[tokio::test]
async fn a_blank_command_is_refused_and_nothing_is_written() {
    let env = Env::new();
    let (mut front, handle) = session(&env, ScriptedProvider::new(vec![]));
    start(&mut front).await;
    command(&mut front, "hooks", "").await;
    menu_action(&mut front, "hooks", None, "a", None).await;
    let refused = menu_action(&mut front, "hooks.template", Some("format"), "enter", Some("   ")).await;
    assert_eq!(errors(&refused), ["A hook needs a command to run"], "{refused:?}");
    assert!(menu_event(&refused, "hooks.template").is_some(), "asked again");
    finish(front, handle).await;
    assert!(!env.home().join("config.toml").exists());
}
