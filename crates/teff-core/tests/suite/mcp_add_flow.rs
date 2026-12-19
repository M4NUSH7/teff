//! `/mcp` empty state and the add and remove flows: three steps (command or URL, name, scope)
//! that write the server to the user or the project file, and the sentences of the toggles.

use crate::mcp_common;

use mcp_common::*;
use teff_core::protocol::{Event, FrontEnd, MenuEmpty, MenuRow, Op};
use teff_core::session::{Approvals, SessionHandle};
use teff_core::testing::{ScriptedProvider, engine_with};

async fn session(env: &Env) -> (FrontEnd, SessionHandle) {
    let (mut front, handle) = engine_with(&env.root, ScriptedProvider::new(vec![]), Approvals::Interactive, |_| {});
    start(&mut front).await;
    (front, handle)
}

async fn run(front: &mut FrontEnd, name: &str, args: &str) -> Vec<Event> {
    send(front, Op::SlashCommand { name: name.into(), args: args.into() }).await;
    fence(front).await
}

async fn act(front: &mut FrontEnd, menu: &str, row: Option<&str>, key: &str, input: Option<&str>) -> Vec<Event> {
    send(
        front,
        Op::MenuAction {
            menu: menu.into(),
            row: row.map(str::to_owned),
            key: key.into(),
            input: input.map(str::to_owned),
        },
    )
    .await;
    fence(front).await
}

/// The last `Event::Menu` of `events` with id `id`.
fn menu<'e>(events: &'e [Event], id: &str) -> &'e Event {
    events
        .iter()
        .rev()
        .find(|e| matches!(e, Event::Menu { menu, .. } if menu == id))
        .unwrap_or_else(|| panic!("no {id} menu in {events:?}"))
}

fn rows(event: &Event) -> Vec<MenuRow> {
    match event {
        Event::Menu { rows, .. } => rows.clone(),
        _ => Vec::new(),
    }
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

fn doc(path: &std::path::Path) -> toml_edit::DocumentMut {
    std::fs::read_to_string(path).unwrap().parse().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_with_no_server_sends_the_empty_state_and_the_add_key() {
    let env = Env::new();
    let (mut front, handle) = session(&env).await;
    let events = run(&mut front, "mcp", "").await;
    let shown = menu(&events, "mcp");
    let Event::Menu { empty, keys, rows, footer, .. } = shown else { unreachable!() };
    assert!(rows.is_empty());
    assert_eq!(
        empty,
        &Some(MenuEmpty {
            status: "No MCP servers yet.".into(),
            key: Some("a".into()),
            action: Some("Add a server".into()),
            cli: Some("teff mcp add <name> --command <cmd>".into()),
        })
    );
    let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
    assert_eq!(names, ["a", "esc"], "no toggle or tools key over nothing");
    assert_eq!(keys[0].prompt.as_ref().map(|p| p.label.as_str()), Some("command or URL"));
    assert_eq!(footer, &None);
    finish(front, handle).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_servers_menu_lists_the_add_key_when_servers_exist() {
    let env = Env::new();
    env.write_global(&stdio_server("fake", false, &[]));
    let (mut front, handle) = session(&env).await;
    let events = run(&mut front, "mcp", "list").await;
    let Event::Menu { keys, empty, .. } = menu(&events, "mcp") else { unreachable!() };
    let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
    assert_eq!(names, ["space", "enter", "a", "esc"]);
    assert_eq!(empty, &None);
    finish(front, handle).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn three_steps_add_a_stdio_server_to_the_user_file() {
    let env = Env::new();
    env.write_global("# my settings\n[general]\noutput_style = \"efficient\"\n");
    let (mut front, handle) = session(&env).await;
    run(&mut front, "mcp", "").await;
    let named = act(&mut front, "mcp", None, "a", Some("/opt/tools/acme-files.exe --root /tmp")).await;
    let step = rows(menu(&named, "mcp.add.name"));
    let prompt = step[0].prompt.clone().expect("the row opens the name editor");
    assert_eq!((prompt.label.as_str(), prompt.initial.as_str()), ("name", "acme-files"));
    let scoped = act(&mut front, "mcp.add.name", Some("name"), "enter", Some("files")).await;
    let scopes = rows(menu(&scoped, "mcp.add.scope"));
    assert_eq!(scopes.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), ["user", "project"]);
    let done = act(&mut front, "mcp.add.scope", Some("user"), "enter", None).await;
    assert!(findings(&done).contains(&"Added MCP server files (saved to user)".to_string()), "{done:?}");
    let reopened = menu(&done, "mcp");
    let Event::Menu { selected, .. } = reopened else { unreachable!() };
    assert_eq!(selected, &Some("files".to_string()));
    assert!(rows(reopened).iter().any(|r| r.key == "files"), "{reopened:?}");
    finish(front, handle).await;

    let text = std::fs::read_to_string(env.global_config()).unwrap();
    assert!(text.starts_with("# my settings\n[general]"), "comments and the rest are kept: {text}");
    let server = &env.prepare().settings.config.mcp.servers["files"];
    assert_eq!(server.command.as_deref(), Some("/opt/tools/acme-files.exe"));
    assert_eq!(server.args, ["--root", "/tmp"]);
    assert!(server.enabled);
    assert!(server.url.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn three_steps_add_a_url_server_to_the_project_file() {
    let env = Env::new();
    let (mut front, handle) = session(&env).await;
    run(&mut front, "mcp", "add").await;
    let named = act(&mut front, "mcp.add.command", Some("command"), "enter", Some("https://mcp.acme.com/sse")).await;
    let prompt = rows(menu(&named, "mcp.add.name"))[0].prompt.clone().unwrap();
    assert_eq!(prompt.initial, "mcp-acme-com", "the host of the URL");
    act(&mut front, "mcp.add.name", Some("name"), "enter", Some("acme")).await;
    let done = act(&mut front, "mcp.add.scope", Some("project"), "enter", None).await;
    let said = findings(&done);
    assert!(said.contains(&"Added MCP server acme (saved to project)".to_string()), "{said:?}");
    assert!(said.contains(&teff_core::commands::confirm::TRUSTED_NOTE.to_string()), "{said:?}");
    finish(front, handle).await;

    let file = env.root.join(".teff").join("config.toml");
    let table = &doc(&file)["mcp"]["servers"]["acme"];
    assert_eq!(table["url"].as_str(), Some("https://mcp.acme.com/sse"));
    assert_eq!(table["enabled"].as_bool(), Some(true));
    assert!(!std::fs::read_to_string(env.global_config()).unwrap_or_default().contains("acme"));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_or_taken_name_is_refused_and_asked_again() {
    let env = Env::new();
    env.write_global(&stdio_server("fake", false, &[]));
    let (mut front, handle) = session(&env).await;
    run(&mut front, "mcp", "").await;
    act(&mut front, "mcp", Some("fake"), "a", Some("npx srv")).await;
    let bad = act(&mut front, "mcp.add.name", Some("name"), "enter", Some("bad name!")).await;
    assert_eq!(errors(&bad), ["bad name! is not a valid server name"], "{bad:?}");
    menu(&bad, "mcp.add.name");
    let taken = act(&mut front, "mcp.add.name", Some("name"), "enter", Some("fake")).await;
    assert_eq!(errors(&taken), ["There is already a server named fake"], "{taken:?}");
    menu(&taken, "mcp.add.name");
    // the flow is still alive: a good name moves on
    let scoped = act(&mut front, "mcp.add.name", Some("name"), "enter", Some("other")).await;
    menu(&scoped, "mcp.add.scope");
    // esc drops the flow and writes nothing
    act(&mut front, "mcp.add.scope", None, "esc", None).await;
    finish(front, handle).await;
    assert!(!std::fs::read_to_string(env.global_config()).unwrap().contains("other"));
}

#[tokio::test(flavor = "multi_thread")]
async fn remove_asks_first_and_then_removes_from_its_file() {
    let env = Env::new();
    env.write_global(&format!("{}\n{}", stdio_server("fake", false, &[]), stdio_server("keep", false, &[])));
    let (mut front, handle) = session(&env).await;
    let asked = run(&mut front, "mcp", "remove fake").await;
    let step = rows(menu(&asked, "mcp.remove"));
    assert_eq!(step[0].prompt.as_ref().map(|p| p.label.as_str()), Some("remove fake? (y/n)"));
    let kept = act(&mut front, "mcp.remove", Some("fake"), "enter", Some("n")).await;
    assert!(findings(&kept).contains(&"Kept MCP server fake".to_string()), "{kept:?}");
    assert!(std::fs::read_to_string(env.global_config()).unwrap().contains("mcp.servers.fake"));
    run(&mut front, "mcp", "remove fake").await;
    let gone = act(&mut front, "mcp.remove", Some("fake"), "enter", Some("y")).await;
    assert!(findings(&gone).contains(&"Removed MCP server fake".to_string()), "{gone:?}");
    let listed: Vec<String> = rows(menu(&gone, "mcp")).into_iter().map(|r| r.key).collect();
    assert_eq!(listed, ["keep"], "the removed server leaves the list");
    let unknown = run(&mut front, "mcp", "remove nope").await;
    assert_eq!(errors(&unknown), ["There is no MCP server named nope"], "{unknown:?}");
    finish(front, handle).await;
    let text = std::fs::read_to_string(env.global_config()).unwrap();
    assert!(!text.contains("mcp.servers.fake") && text.contains("mcp.servers.keep"), "{text}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tools_of_a_server_that_is_not_connected_send_their_own_empty_state() {
    let env = Env::new();
    env.write_global(&stdio_server("fake", false, &[]));
    let (mut front, handle) = session(&env).await;
    run(&mut front, "mcp", "").await;
    let events = act(&mut front, "mcp", Some("fake"), "enter", None).await;
    let Event::Menu { empty, rows, footer, keys, .. } = menu(&events, "mcp.tools") else { unreachable!() };
    assert!(rows.is_empty());
    assert_eq!(
        empty,
        &Some(MenuEmpty { status: "fake is off; its tools show once it connects".into(), ..MenuEmpty::default() })
    );
    assert_eq!(footer, &None);
    assert_eq!(keys.iter().map(|k| k.key.as_str()).collect::<Vec<_>>(), ["esc"]);
    finish(front, handle).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn toggle_and_permission_lines_are_sentences_with_the_scope() {
    let env = Env::new();
    env.write_global(&stdio_server("fake", false, &[]));
    env.write_project(".teff/config.toml", &stdio_server("proj", true, &[]));
    env.prepare().approve_trust().unwrap();
    let (mut front, handle) = session(&env).await;
    run(&mut front, "mcp", "").await;
    let off = act(&mut front, "mcp", Some("proj"), "space", None).await;
    let said = findings(&off);
    assert_eq!(said[0], "Turned MCP server proj off (saved to project)", "{said:?}");
    assert_eq!(said[1], teff_core::commands::confirm::TRUSTED_NOTE, "{said:?}");
    let on = act(&mut front, "mcp", Some("proj"), "space", None).await;
    assert_eq!(findings(&on)[0], "Turned MCP server proj on (saved to project)");
    finish(front, handle).await;
}
