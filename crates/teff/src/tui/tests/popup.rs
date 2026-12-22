//! `/` completion: the matching list, Tab and Enter.

use teff_core::protocol::{CommandInfo, CommandKind};

use ratatui::text::Line as RLine;

use super::menu::draw;
use super::*;
use crate::tui::{complete, palette};
use crate::transcript::Style;

fn info(name: &str, summary: &str, args: &[&str]) -> CommandInfo {
    CommandInfo {
        name: name.into(),
        summary: summary.into(),
        args: args.iter().map(|a| (*a).to_string()).collect(),
        ..CommandInfo::default()
    }
}

fn with_commands() -> App {
    let mut app = app();
    let roles = ["orchestrator", "implementor", "worker", "reviewer", "utility", "default"];
    let commands = vec![
        info("clear", "Start a fresh context", &[]),
        info("compact", "Compact the context now", &[]),
        info("config", "Browse and edit settings", &[]),
        info("mode", "Show or set the permission mode", &["manual", "auto", "yolo"]),
        info("model", "Show or override a role's model", &roles),
        info("quit", "End the session", &[]),
    ];
    app.on_event(&Event::CommandList { commands });
    app.full = true;
    app
}

/// A row of the frame without its margin and the bar of the chosen row or the prompt.
fn bare(row: &str) -> &str {
    row.trim_start_matches([' ', '\u{2503}']).trim_end()
}

/// The rows of the `/` list: they stand above the row of the prompt that shows `typed`.
fn listed(rows: &[String], typed: &str) -> Vec<String> {
    let input = rows.iter().rposition(|r| bare(r) == typed.trim_end()).expect("the row of the prompt");
    rows[..input].iter().map(|r| bare(r).to_owned()).filter(|r| r.starts_with('/')).collect()
}

#[test]
fn typing_a_slash_lists_the_matching_commands_with_their_summaries() {
    let mut app = with_commands();
    type_text(&mut app, "/");
    let (_s, rows) = draw(&app, 100, 30);
    assert_eq!(listed(&rows, "/").len(), 6, "{rows:#?}");
    assert!(rows.iter().any(|r| r.contains("/mode") && r.contains("Show or set the permission mode")));

    type_text(&mut app, "mo");
    let (_s, rows) = draw(&app, 100, 30);
    let listed = listed(&rows, "/mo");
    assert_eq!(listed.len(), 2, "{rows:#?}");
    assert!(listed[0].contains("/mode") && listed[1].contains("/model"));
}

#[test]
fn a_slash_lists_every_command_and_the_list_scrolls_with_the_selection() {
    let mut app = app();
    app.full = true;
    let commands = (0..12).map(|i| info(&format!("cmd{i:02}"), "x", &[])).collect();
    app.on_event(&Event::CommandList { commands });
    type_text(&mut app, "/");
    assert_eq!(complete::matches(&app.commands, "/").len(), 12, "no cap");
    // a comfortable terminal shows ten of the twelve and counts the other two
    let (_s, rows) = draw(&app, 100, 30);
    assert_eq!(listed(&rows, "/").len(), 10, "{rows:#?}");
    assert!(rows.iter().any(|r| bare(r) == "+2 more"), "{rows:#?}");

    // a short window scrolls with the selection and the last command is reachable
    let commands = app.commands.clone();
    let list = |sel: usize| complete::lines_full(&commands, "/", sel, 100, 14);
    assert!(text(&list(0)[0]).contains("/cmd00"));
    for _ in 0..11 {
        press(&mut app, KeyCode::Down);
    }
    let window = list(app.complete_sel);
    let at = window.iter().position(|l| text(l).contains("/cmd11")).expect("the last command is shown");
    assert!(!window.iter().any(|l| text(l).contains("/cmd00")), "the top scrolled away");
    let barred: Vec<usize> = (0..window.len()).filter(|i| text(&window[*i]).starts_with('\u{2503}')).collect();
    assert_eq!(barred, [at], "the bar stands on the chosen row only");
    assert_eq!(window[at].spans[0].style.bg, palette::selected().bg, "the chosen row is on the tint");
    // the frame shows the same end of the list
    let (_s, rows) = draw(&app, 100, 30);
    let shown = listed(&rows, "/");
    assert!(shown.iter().any(|r| r.starts_with("/cmd11")) && !shown.iter().any(|r| r.starts_with("/cmd00")), "{rows:#?}");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.input.text(), "/cmd11 ");

    // plain text, or a second word after the arguments, list nothing
    let mut plain = with_commands();
    type_text(&mut plain, "model");
    assert!(listed(&draw(&plain, 100, 30).1, "model").is_empty());
    let mut args = with_commands();
    type_text(&mut args, "/mode auto x");
    assert!(listed(&draw(&args, 100, 30).1, "/mode auto x").is_empty());
    // a command without arguments lists nothing after its name
    let mut none = with_commands();
    type_text(&mut none, "/clear ");
    assert!(listed(&draw(&none, 100, 30).1, "/clear ").is_empty());
}

#[test]
fn after_the_name_and_a_space_the_commands_arguments_are_listed_and_tab_completes_one() {
    let mut app = with_commands();
    type_text(&mut app, "/model ");
    let (_s, rows) = draw(&app, 100, 30);
    let shown = listed(&rows, "/model ");
    assert!(shown.iter().all(|r| r.starts_with("/model ")), "{rows:#?}");
    assert_eq!(shown.len(), 6, "{rows:#?}");
    assert!(shown[0].contains("orchestrator") && shown[5].contains("default"));

    type_text(&mut app, "w");
    let (_s, rows) = draw(&app, 100, 30);
    let shown = listed(&rows, "/model w");
    assert_eq!(shown.len(), 1, "{rows:#?}");
    assert!(shown[0].starts_with("/model worker"), "{rows:#?}");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.input.text(), "/model worker ");

    // a unique prefix of the name lists the arguments of that command
    let mut short = with_commands();
    type_text(&mut short, "/mode a");
    assert_eq!(
        complete::matches(&short.commands, "/mode a")[0].label,
        "/mode auto"
    );
    assert_eq!(complete::matches(&short.commands, "/qu ").len(), 0);
}

#[test]
fn tab_completes_the_selected_command_and_up_down_choose() {
    let mut app = with_commands();
    type_text(&mut app, "/mo");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.input.text(), "/mode ", "the first match, with a space for the arguments");

    let mut app = with_commands();
    type_text(&mut app, "/mo");
    press(&mut app, KeyCode::Down);
    let (buffer, rows) = draw(&app, 100, 30);
    let tint = palette::selected().bg.expect("a tint at truecolor");
    let row_of = |name: &str| rows.iter().position(|r| bare(r).starts_with(name)).expect("a row of the list");
    let bar = |row: usize| {
        let cell = (0..100).map(|x| &buffer[(x, row as u16)]).find(|c| c.symbol() != " ").expect("a cell with text");
        (cell.symbol().to_owned(), cell.bg)
    };
    assert_eq!(bar(row_of("/model ")), ("\u{2503}".to_owned(), tint), "the chosen row: {rows:#?}");
    assert_ne!(bar(row_of("/mode ")).1, tint, "the row above is not chosen: {rows:#?}");
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.input.text(), "/model ");

    // Up at the top stays on the first match
    let mut app = with_commands();
    type_text(&mut app, "/c");
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.input.text(), "/clear ");
}

#[test]
fn enter_still_sends_what_was_typed_and_a_slash_line_becomes_a_command() {
    let mut app = with_commands();
    type_text(&mut app, "/mode auto");
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert_eq!(
        out.ops,
        [Op::SlashCommand {
            name: "mode".into(),
            args: "auto".into()
        }]
    );

    // a prefix with one match runs that match
    let mut app = with_commands();
    type_text(&mut app, "/qu");
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert_eq!(out.ops, [Op::SlashCommand { name: "quit".into(), args: String::new() }]);
}

#[test]
fn enter_on_a_match_chosen_with_down_runs_that_match() {
    let mut app = with_commands();
    type_text(&mut app, "/mo");
    press(&mut app, KeyCode::Down);
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert_eq!(out.ops, [Op::SlashCommand { name: "model".into(), args: String::new() }]);
    assert!(app.input.is_empty());

    let mut app = with_commands();
    type_text(&mut app, "/model ");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert_eq!(out.ops, [Op::SlashCommand { name: "model".into(), args: "worker".into() }]);
}

// ---- the match tiers, children, skills, settings, Enter and the layout (unit 02) ----

fn text(line: &RLine<'_>) -> String {
    line.spans.iter().map(|s| s.content.as_ref()).collect()
}

fn primary(name: &str, summary: &str) -> CommandInfo {
    CommandInfo::new(name, summary)
}

fn child(parent: &str, name: &str, summary: &str, keywords: &[&str]) -> CommandInfo {
    CommandInfo {
        kind: CommandKind::Child,
        parent: Some(parent.into()),
        keywords: keywords.iter().map(|k| (*k).to_string()).collect(),
        ..CommandInfo::new(name, summary)
    }
}

fn old(name: &str, summary: &str, canonical: Option<&str>) -> CommandInfo {
    CommandInfo { hidden: true, canonical: canonical.map(str::to_owned), ..CommandInfo::new(name, summary) }
}

fn skill(name: &str, summary: &str) -> CommandInfo {
    CommandInfo { kind: CommandKind::Skill, ..CommandInfo::new(name, summary) }
}

fn setting(key: &str, category: &str, keywords: &[&str]) -> CommandInfo {
    CommandInfo {
        kind: CommandKind::Setting,
        keywords: keywords.iter().map(|k| (*k).to_string()).collect(),
        ..CommandInfo::new(key, category)
    }
}

/// The sixteen commands in the owner's order, `session` and its children unlisted, the old names and nothing else.
fn catalogue() -> Vec<CommandInfo> {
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
    .map(|(n, s)| primary(n, s))
    .collect();
    list.extend([
        CommandInfo { hidden: true, ..primary("session", "Start, resume, compact or end a session") },
        child("session", "new", "Start a fresh session", &["clear", "restart"]),
        child("session", "resume", "Pick up an earlier session", &[]),
        child("session", "compact", "Compact the context now", &[]),
        child("session", "handoff", "Write a handoff note", &[]),
        child("session", "quit", "End the session", &["exit"]),
        child("agents", "reply", "Reply to an agent", &[]),
        child("model", "worker", "Model of the worker role", &[]),
        child("model", "reviewer", "Model of the reviewer role", &["judge"]),
        old("clear", "Start a fresh context", Some("session new")),
        old("reply", "Reply to an agent", Some("agents reply")),
        old("agent-config-worker", "Worker model", Some("model worker")),
        old("agent-config-reviewer", "Reviewer model", Some("model reviewer")),
        old("shell", "Run a shell command", None),
    ]);
    list
}

fn labels(commands: &[CommandInfo], input: &str) -> Vec<String> {
    complete::matches(commands, input).into_iter().map(|h| h.label).collect()
}

fn zeds(n: u8) -> Vec<CommandInfo> {
    (0..n).map(|i| skill(&format!("zed-{}", (b'a' + i) as char), "Zed helper")).collect()
}

#[test]
fn a_bare_slash_lists_the_sixteen_commands_in_server_order() {
    let list = catalogue();
    let all = complete::matches(&list, "/");
    let names: Vec<&str> = all.iter().map(|h| h.label.as_str()).collect();
    assert_eq!(
        names,
        [
            "/new", "/resume", "/model", "/settings", "/compact", "/providers", "/agents", "/context",
            "/permissions", "/memory", "/skills", "/mcp", "/workflow", "/handoff", "/help", "/quit"
        ]
    );
    assert!(all.iter().all(|h| h.group == complete::Group::Commands && h.insert == format!("{} ", h.label)));
    let mut more = catalogue();
    more.push(skill("review", "Review the diff"));
    more.push(setting("workflow.roles.judge", "models", &[]));
    assert_eq!(labels(&more, "/").len(), 16, "no skill and no setting on a bare slash");
    assert!(labels(&more, "/").iter().all(|l| !l.starts_with("/session")), "no child and no unlisted command");
}

#[test]
fn the_match_tiers_run_prefix_then_word_start_then_keyword_then_summary_then_fuzzy() {
    // given in the reverse of the expected order
    let fuzzy = primary("sxhxixp", "x");
    let summary = primary("dd", "the relationship");
    let keyword = CommandInfo { keywords: vec!["shipping".into()], ..primary("cc", "other") };
    let word = primary("bb", "go and ship it");
    let prefix = primary("shipit", "x");
    let list = vec![fuzzy, summary, keyword, word, prefix];
    assert_eq!(labels(&list, "/ship"), ["/shipit", "/bb", "/cc", "/dd", "/sxhxixp"]);
    // a row appears once even when several tiers fit it
    let twice = vec![CommandInfo { keywords: vec!["ship".into()], ..primary("ship", "ship ship") }];
    assert_eq!(labels(&twice, "/ship"), ["/ship"]);
    // fuzzy needs three characters
    assert!(!labels(&list, "/sp").contains(&"/sxhxixp".to_owned()));
    assert!(labels(&list, "/shp").contains(&"/sxhxixp".to_owned()));
    // case does not matter
    assert_eq!(labels(&list, "/SHIPI"), ["/shipit"]);
}

#[test]
fn a_word_of_a_child_name_finds_the_child_and_an_old_name_shows_its_canonical_row() {
    let list = catalogue();
    let found = complete::matches(&list, "/clear");
    assert_eq!(found[0].label, "/session new", "the old name `clear` shows the row it maps to");
    assert_eq!(found.iter().filter(|h| h.label == "/session new").count(), 1);
    assert_eq!(found[0].insert, "/session new ");
    assert_eq!(found[0].run, "/session new");
    // an old name with a canonical never shows as itself
    assert_eq!(labels(&list, "/agent-config-wo"), ["/model worker"]);
    // an old name without a canonical shows itself
    assert_eq!(labels(&list, "/she"), ["/shell"]);
    // a word of an old name (split at `-`) finds it
    assert_eq!(labels(&list, "/config-rev"), ["/model reviewer"]);
}

#[test]
fn an_ambiguous_prefix_lists_every_row_it_fits() {
    let list = catalogue();
    let found = labels(&list, "/agent");
    assert_eq!(found[0], "/agents");
    assert!(found.contains(&"/model worker".to_owned()) && found.contains(&"/model reviewer".to_owned()));
    // the first row is highlighted, so Enter runs it, never the typed prefix
    assert_eq!(complete::enter(&list, "/agent", 0), complete::Enter::Send("/agents".into()));
}

#[test]
fn a_primary_and_a_separator_list_its_children() {
    let mut list = catalogue();
    // the children of a listed command; `session` itself is hidden in the catalogue
    list.iter_mut().filter(|c| c.name == "session").for_each(|c| c.hidden = false);
    let kids = ["/session new", "/session resume", "/session compact", "/session handoff", "/session quit"];
    for input in ["/session ", "/session-", "/session:"] {
        assert_eq!(labels(&list, input), kids, "{input}");
    }
    assert_eq!(labels(&list, "/session-re")[0], "/session resume");
    assert_eq!(labels(&list, "/session:q"), ["/session quit"]);
    assert_eq!(labels(&list, "/session:exit"), ["/session quit"], "a keyword finds a child");
    assert_eq!(labels(&list, "/session co"), ["/session compact"]);
    // the children only join the list through a typed word, never on a bare slash
    assert!(!labels(&list, "/").iter().any(|l| l.contains(' ')));
    // Tab puts the child in the input
    assert_eq!(complete::completion(&list, "/session-re", 0).as_deref(), Some("/session resume "));
    // text after a child lists nothing
    assert!(labels(&list, "/session new x").is_empty());
}

#[test]
fn first_argument_options_of_a_command_without_children_still_list() {
    let list = vec![info("mode", "Show or set the mode", &["manual", "auto", "yolo"])];
    let found = complete::matches(&list, "/mode a");
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].label.as_str(), found[0].summary.as_str()), ("/mode auto", ""));
    assert_eq!((found[0].insert.as_str(), found[0].run.as_str()), ("/mode auto ", "/mode auto"));
}

#[test]
fn skills_show_from_three_characters_at_most_ten_under_a_header() {
    let mut list = catalogue();
    list.extend(zeds(12));
    assert!(labels(&list, "/ze").iter().all(|l| !l.starts_with("/zed")), "two characters show no skill");
    let three = complete::matches(&list, "/zed");
    assert_eq!(three[0].label, "Skills");
    assert!(three[0].run.is_empty() && three[0].insert.is_empty());
    assert_eq!(three.len(), 11, "the header and ten skills");
    assert!(three[1..].iter().all(|h| h.group == complete::Group::Skills && h.run == h.label));
    // commands come first, the skills after them
    assert_eq!(labels(&list, "/ses")[0], "/session");
    // a skill matches by its summary too
    assert_eq!(complete::matches(&list, "/helper")[1].label, "/zed-a");
}

#[test]
fn settings_show_from_three_characters_as_titled_rows_after_the_skills() {
    let mut list = catalogue();
    list.push(skill("judge-code", "Judge code quality"));
    list.push(setting("workflow.roles.judge", "models", &["reviewer", "critic"]));
    for i in 0..12u8 {
        list.push(setting(&format!("general.thing_{}", (b'a' + i) as char), "general", &[]));
    }
    assert!(labels(&list, "/ju").iter().all(|l| !l.starts_with("Settings")));
    let found = complete::matches(&list, "/judge");
    let at = found.iter().position(|h| h.label == "Settings").expect("the settings header");
    assert_eq!(found[at - 2].label, "Skills");
    assert_eq!(found[at - 1].label, "/judge-code");
    assert_eq!(found[at + 1].label, "Settings: Judge model");
    assert_eq!(found[at + 1].summary, "models");
    assert_eq!(found[at + 1].insert, "/settings workflow.roles.judge ");
    assert_eq!(found[at + 1].run, "/settings workflow.roles.judge");
    // a keyword finds it
    assert_eq!(complete::matches(&list, "/critic").len(), 2);
    // ten at most
    let many = complete::matches(&list, "/thing");
    assert_eq!(many.len(), 11, "{many:?}");
    assert_eq!(many[0].label, "Settings");
}

#[test]
fn enter_runs_a_chosen_row_an_exact_input_or_the_one_match_and_the_highlighted_row_of_an_ambiguous_prefix() {
    let mut list = catalogue();
    list.extend(zeds(2));
    let send = |t: &str| complete::Enter::Send(t.to_owned());
    // a row chosen with Down runs that row
    assert_eq!(complete::enter(&list, "/agent", 1), send("/model worker"));
    // an exact command, child, old name or skill, and text after a complete name, go as typed
    for typed in [
        "/model", "/session new", "/session-new", "/session:new", "/clear", "/zed-a", "/model worker",
        "/session new x",
    ] {
        assert_eq!(complete::enter(&list, typed, 0), send(typed), "{typed}");
    }
    // one match runs that row
    assert_eq!(complete::enter(&list, "/permi", 0), send("/permissions"));
    assert_eq!(complete::enter(&list, "/agent-config-wo", 0), send("/model worker"));
    // two or more run the highlighted row, row 0 included, never the typed prefix
    assert_eq!(complete::enter(&list, "/zed", 0), send("/zed-a"));
    assert_eq!(complete::enter(&list, "/agent", 0), send("/agents"));
    // no row sends what was typed
    assert_eq!(complete::enter(&list, "/qzx", 0), send("/qzx"));
    assert_eq!(complete::enter(&list, "plain", 0), send("plain"));
}

#[test]
fn the_count_row_shows_for_an_ambiguous_prefix_and_enter_runs_the_highlighted_row() {
    let mut app = app();
    app.on_event(&Event::CommandList { commands: catalogue() });
    type_text(&mut app, "/agent");
    let rows = complete::lines(&app.commands, "/agent", 0, 10);
    let last = text(rows.last().unwrap());
    assert!(last.contains("matches: Up and Down choose, Enter runs"), "{last:?}");
    assert_eq!(rows.last().unwrap().spans[0].style, palette::style(Style::Dim));
    // Enter on the first row runs /agents, not the typed prefix
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert_eq!(out.ops, [Op::SlashCommand { name: "agents".into(), args: String::new() }]);
    assert!(app.input.is_empty());

    // Down then Enter runs the chosen row
    type_text(&mut app, "/agent");
    press(&mut app, KeyCode::Down);
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert_eq!(out.ops.len(), 1, "{:?}", out.ops);
    assert!(matches!(&out.ops[0], Op::SlashCommand { name, .. } if name == "model"));
}

#[test]
fn a_slash_new_runs_the_session_child_through_the_app() {
    let mut app = app();
    app.on_event(&Event::CommandList { commands: catalogue() });
    type_text(&mut app, "/cle");
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert_eq!(out.ops, [Op::SlashCommand { name: "session".into(), args: "new".into() }]);
    // the whole old name goes as typed, and the app still knows it starts a fresh screen
    type_text(&mut app, "/clear");
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert_eq!(out.ops, [Op::SlashCommand { name: "clear".into(), args: String::new() }]);
}

#[test]
fn up_and_down_skip_the_header_rows() {
    let list = zeds(3);
    let rows = complete::lines(&list, "/zed", 0, 10);
    assert_eq!(text(&rows[0]).trim(), "Skills");
    assert_eq!(rows[0].spans[0].style, palette::style(Style::Dim), "a header is dim");
    assert_eq!(rows[1].spans[0].style, palette::style(Style::Reverse), "the first row is selected");
    for (sel, want) in [(0, "/zed-a"), (1, "/zed-b"), (2, "/zed-c"), (9, "/zed-c")] {
        assert_eq!(complete::selected(&list, "/zed", sel).unwrap().label, want, "selection {sel}");
    }
    assert_eq!(complete::completion(&list, "/zed", 1).as_deref(), Some("/zed-b "));
}

#[test]
fn down_stops_on_the_last_selectable_row_so_up_always_moves() {
    let mut app = app();
    app.on_event(&Event::CommandList { commands: zeds(3) });
    type_text(&mut app, "/zed");
    for _ in 0..5 {
        press(&mut app, KeyCode::Down);
    }
    assert_eq!(app.complete_sel, 2, "the header row is not a row to move onto");
    press(&mut app, KeyCode::Up);
    assert_eq!(app.complete_sel, 1);
    let out = app.on_key(key(KeyCode::Enter), Instant::now());
    assert_eq!(out.ops, [Op::SlashCommand { name: "zed-b".into(), args: String::new() }]);
}

#[test]
fn the_label_column_is_as_wide_as_the_widest_label_of_every_row() {
    let mut list: Vec<CommandInfo> = (0..10).map(|i| info(&format!("c{i}"), "sum", &[])).collect();
    list.push(info("a-very-long-command-name", "sum", &[]));
    let summary_at = |sel: usize| -> Vec<usize> {
        complete::lines(&list, "/", sel, 4).iter().filter_map(|l| text(l).find("sum")).collect()
    };
    let first = summary_at(0);
    assert!(!first.is_empty());
    assert!(first.iter().all(|c| *c == first[0]), "{first:?}");
    assert_eq!(summary_at(10), first, "the summary column does not shift while scrolling");
    assert!(first[0] > "a-very-long-command-name".len(), "the long label is in the width though not shown");
}

#[test]
fn rows_past_the_room_become_a_plus_n_more_row_and_summaries_are_cut() {
    let list: Vec<CommandInfo> = (0..12).map(|i| info(&format!("cmd{i:02}"), "x", &[])).collect();
    // 12 rows and the count row, 6 visible: five rows and `+8 more`
    let top = complete::lines(&list, "/", 0, 6);
    assert_eq!(top.len(), 6);
    assert_eq!(text(&top[5]).trim(), "+8 more");
    assert_eq!(top[5].spans[0].style, palette::style(Style::Dim));
    assert!(text(&top[0]).contains("/cmd00") && text(&top[4]).contains("/cmd04"));
    // at the end nothing remains below, so no `+N more`
    let end = complete::lines(&list, "/", 11, 6);
    assert_eq!(end.len(), 6);
    assert!(end.iter().all(|l| !text(l).contains("more")), "{:?}", end.iter().map(text).collect::<Vec<_>>());
    assert!(end.iter().any(|l| text(l).contains("/cmd11")));
    // header rows count toward the room
    let rows = complete::lines(&zeds(4), "/zed", 0, 3);
    assert_eq!(rows.len(), 3);
    assert_eq!(text(&rows[0]).trim(), "Skills");
    assert!(text(&rows[2]).contains("more"));
    // a long summary ends in an ellipsis at the width
    let long = vec![info("c", &"word ".repeat(30), &[])];
    let cut = text(&complete::lines_fit(&long, "/", 0, 5, 30)[0]);
    assert_eq!(cut.chars().count(), 30, "{cut:?}");
    assert!(cut.ends_with('\u{2026}'));
}

#[test]
fn the_target_of_a_typed_command_reads_children_and_old_names() {
    let list = catalogue();
    for (name, args) in [
        ("new", ""),
        ("clear", ""),
        ("session", "new"),
        ("session-new", ""),
        ("session:new", ""),
        ("session", "new x"),
    ] {
        assert_eq!(complete::target(&list, name, args).as_deref(), Some("new"), "/{name} {args}");
    }
    for (name, args) in [("reply", "hi"), ("agents", "reply hi")] {
        assert_eq!(complete::target(&list, name, args).as_deref(), Some("reply"), "/{name} {args}");
    }
    assert_eq!(complete::target(&list, "sett", "").as_deref(), Some("settings"));
    assert_eq!(complete::target(&list, "session", "").as_deref(), Some("session"));
    assert_eq!(complete::target(&list, "zzz", ""), None);
    // a command typed as a plain row
    assert_eq!(complete::target(&with_commands().commands, "clear", "").as_deref(), Some("clear"));
}
