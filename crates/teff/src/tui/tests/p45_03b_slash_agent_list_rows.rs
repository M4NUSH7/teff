//! Agent rows of the `/` list: shown in an `Agents` group after three typed characters, never in the bare list.

use teff_core::protocol::{CommandInfo, CommandKind};

use crate::tui::complete::{self, Enter, Group};

fn primary(name: &str, summary: &str) -> CommandInfo {
    CommandInfo::new(name, summary)
}

fn agent(name: &str, summary: &str) -> CommandInfo {
    CommandInfo { kind: CommandKind::Agent, ..CommandInfo::new(name, summary) }
}

/// The sixteen commands and two agent rows.
fn commands() -> Vec<CommandInfo> {
    let mut list: Vec<CommandInfo> = [
        ("new", "Start a fresh session"),
        ("resume", "Open an earlier session"),
        ("model", "Choose the models"),
        ("settings", "Change how teff works"),
        ("compact", "Shrink the context now"),
        ("providers", "Connect model providers"),
        ("agents", "Running agents and replies"),
        ("context", "What fills the context, and the cost"),
        ("permissions", "What teff may do without asking"),
        ("memory", "What teff remembers here"),
        ("skills", "Show and hide skills"),
        ("mcp", "MCP servers and their tools"),
        ("workflow", "Waves, gate, git and branches"),
        ("handoff", "Write notes for the next session"),
        ("help", "Keys, commands and a health check"),
        ("quit", "End teff"),
    ]
    .iter()
    .map(|(name, summary)| primary(name, summary))
    .collect();
    list.push(agent("scout", "Finds where something lives"));
    list.push(agent("scribe", "Writes the reason for a span of work"));
    list
}

fn agent_hits(commands: &[CommandInfo], input: &str) -> Vec<String> {
    complete::matches(commands, input).into_iter().filter(|h| h.group == Group::Agents).map(|h| h.label).collect()
}

#[test]
fn p45_03b_the_bare_slash_list_has_no_agent_rows() {
    let commands = commands();
    let all = complete::matches(&commands, "/");
    assert_eq!(all.len(), 16, "{all:?}");
    assert!(agent_hits(&commands, "/").is_empty());
}

#[test]
fn p45_03b_two_typed_characters_show_no_agent_rows() {
    let commands = commands();
    assert!(agent_hits(&commands, "/sc").is_empty(), "{:?}", complete::matches(&commands, "/sc"));
}

#[test]
fn p45_03b_three_typed_characters_show_the_agent_rows() {
    let commands = commands();
    let found = complete::matches(&commands, "/sco");
    let hit = found.iter().find(|h| h.label == "/scout").unwrap_or_else(|| panic!("no /scout row in {found:?}"));
    assert_eq!(hit.group, Group::Agents);
    assert_eq!(hit.summary, "Finds where something lives");
    assert!(!hit.run.is_empty(), "an agent row can be chosen");
    assert!(found.iter().all(|h| h.label != "/scribe"), "{found:?}");
}

#[test]
fn p45_03b_an_agent_row_completes_with_a_trailing_space() {
    let commands = commands();
    assert_eq!(complete::completion(&commands, "/sco", 0), Some("/scout ".to_string()));
}

#[test]
fn p45_03b_the_primaries_keep_their_place() {
    let mut commands = commands();
    commands.push(agent("modeler", "Drafts a data model"));
    let found = complete::matches(&commands, "/mod");
    let model = found.iter().position(|h| h.label == "/model" && h.group == Group::Commands).expect("the model primary");
    let drafted = found.iter().position(|h| h.label == "/modeler" && h.group == Group::Agents).expect("the agent row");
    assert!(model < drafted, "{found:?}");
}

#[test]
fn p45_03b_an_exact_agent_name_is_a_complete_name() {
    let mut commands = commands();
    commands.push(primary("scouts", "Lists the scouts"));
    assert_eq!(complete::enter(&commands, "/scout", 0), Enter::Send("/scout".to_string()));
}
