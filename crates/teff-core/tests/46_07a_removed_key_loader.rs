//! 46-07a: the table of removed keys, the refusal that names the replacement, and the rewrite that moves a file to the new keys.

use std::collections::BTreeSet;
use std::path::Path;

use teff_core::config::ConfigError;
use teff_core::config::removed::{TABLE, check, find, rewrite};
use teff_core::config::schema::Registry;

/// A workflow file holding every removed key.
const ALL_KEYS: &str = r#"output_style = "descriptive"

[budget]
on_limit = "pause"

[[hooks]]
event = "pre_tool"
match = "shell(*)"
run = "echo checked"
timeout_ms = 2000
fail_closed = true

[cache.anthropic]
enabled = true
ttl = "1h"
breakpoints = "auto"
min_prefix_tokens = 1000

[subagents]
max = 8

[deviation]
require_reason = "warn"
on_unapproved = "refuse"
stop_after = 3
main_contract = false
"#;

const WORKFLOW: &str = "workflow.toml";

fn table(text: &str) -> toml::Table {
    toml::from_str(text).unwrap_or_else(|e| panic!("not TOML: {e}\n{text}"))
}

#[test]
fn table_has_sixteen_entries() {
    assert_eq!(TABLE.len(), 16);
    let keys: BTreeSet<&str> = TABLE.iter().map(|e| e.key).collect();
    assert_eq!(keys.len(), 16, "no key twice");
    let registry = Registry::shared();
    for entry in TABLE {
        assert!(entry.key.starts_with("workflow."), "{}", entry.key);
        assert!(entry.to.is_some() || !entry.note.is_empty(), "{} names neither a replacement nor a note", entry.key);
        if let Some(to) = entry.to {
            assert!(registry.get(to).is_some(), "{}: {to} is no registry key", entry.key);
        }
    }
}

#[test]
fn find_matches_wildcards() {
    let cache = find("workflow.cache.anthropic.ttl").expect("the cache entry");
    assert_eq!(cache.key, "workflow.cache.*.ttl");
    assert_eq!(find("workflow.output_style").and_then(|e| e.to), Some("general.output_style"));
    assert!(find("workflow.roles.default").is_none());
}

#[test]
fn check_is_silent_when_not_enforced() {
    assert!(check(Path::new(WORKFLOW), ALL_KEYS, false).is_ok());
}

#[test]
fn check_names_the_replacement() {
    let err = check(Path::new(WORKFLOW), "[hooks]\nrun = \"echo hi\"\n", true).unwrap_err();
    let message = err.to_string();
    assert!(message.contains("hooks.run") && message.contains("teff config upgrade"), "{message}");
    match err {
        ConfigError::Removed { file, line, col, to, .. } => {
            assert_eq!(file, Path::new(WORKFLOW));
            assert_eq!((line, col), (2, 1), "the position of the key");
            assert_eq!(to.as_deref(), Some("hooks.run"));
        }
        other => panic!("not a Removed error: {other:?}"),
    }
}

#[test]
fn check_drop_note() {
    let err = check(Path::new(WORKFLOW), "[budget]\non_limit = \"pause\"\n", true).unwrap_err();
    let message = err.to_string();
    let note = find("workflow.budget.on_limit").expect("the entry").note;
    assert!(message.contains(note), "{message}");
    assert!(!message.contains(" use "), "{message}");
    match err {
        ConfigError::Removed { to, .. } => assert_eq!(to, None),
        other => panic!("not a Removed error: {other:?}"),
    }
}

#[test]
fn rewrite_moves_with_comments() {
    let workflow = "# keep the replies short\noutput_style = \"descriptive\"\n\n[git]\nbase = \"main\"\n";
    let rw = rewrite(workflow, "").unwrap();
    assert!(!rw.workflow.contains("output_style"), "{}", rw.workflow);
    assert!(rw.workflow.contains("# keep the replies short"), "the comment stays: {}", rw.workflow);
    assert!(rw.workflow.contains("[git]") && rw.workflow.contains("base = \"main\""), "{}", rw.workflow);
    assert_eq!(table(&rw.config)["general"]["output_style"].as_str(), Some("descriptive"), "{}", rw.config);
    assert!(rw.moved.iter().any(|m| m.from == "workflow.output_style" && m.to == "general.output_style"), "{:?}", rw.moved);
}

#[test]
fn rewrite_moves_hook_entries_whole() {
    let workflow = "[[hooks]]\nevent = \"pre_tool\"\nmatch = \"shell(*)\"\nrun = \"echo one\"\ntimeout_ms = 2000\nfail_closed = true\n\n[[hooks]]\nevent = \"post_tool\"\nrun = \"echo two\"\n";
    let rw = rewrite(workflow, "").unwrap();
    assert!(!rw.workflow.contains("hooks"), "{}", rw.workflow);
    assert_eq!(table(&rw.config)["hooks"], table(workflow)["hooks"], "{}", rw.config);
}

#[test]
fn rewrite_is_idempotent() {
    let first = rewrite(ALL_KEYS, "# machine settings\n").unwrap();
    assert!(!first.moved.is_empty() && !first.dropped.is_empty(), "the first run does something");
    let second = rewrite(&first.workflow, &first.config).unwrap();
    assert!(second.moved.is_empty() && second.dropped.is_empty() && second.kept.is_empty(), "{second:?}");
    assert_eq!((second.workflow, second.config), (first.workflow, first.config));
}

#[test]
fn rewrite_keeps_existing_target() {
    let rw = rewrite("[subagents]\nmax = 8\n", "[subagents]\nmax = 4\n").unwrap();
    assert_eq!(table(&rw.config)["subagents"]["max"].as_integer(), Some(4), "{}", rw.config);
    assert_eq!(rw.kept.len(), 1, "{:?}", rw.kept);
    assert_eq!((rw.kept[0].from.as_str(), rw.kept[0].to.as_str()), ("workflow.subagents.max", "subagents.max"));
    assert!(rw.moved.is_empty(), "{:?}", rw.moved);
}

#[test]
fn rewrite_clean_file_unchanged() {
    let workflow = "# my workflow\n[git]\n# the trunk\nbase = \"main\"   # keep\n\n\n[review]\nwhen = \"per_wave\"\n";
    let config = "# machine\n[general]\nupdate_check = false\n";
    let rw = rewrite(workflow, config).unwrap();
    assert_eq!(rw.workflow, workflow);
    assert_eq!(rw.config, config);
    assert!(rw.moved.is_empty() && rw.dropped.is_empty() && rw.kept.is_empty(), "{rw:?}");
}

#[test]
fn rewrite_reports_dropped() {
    let workflow = "[budget]\non_limit = \"pause\"\n\n[deviation]\nrequire_reason = \"warn\"\non_unapproved = \"refuse\"\nstop_after = 3\nmain_contract = false\n\n[git]\nbase = \"main\"\n";
    let rw = rewrite(workflow, "").unwrap();
    for key in ["on_limit", "require_reason", "on_unapproved", "stop_after", "main_contract"] {
        assert!(!rw.workflow.contains(key), "{key} is still there: {}", rw.workflow);
    }
    assert!(rw.workflow.contains("base = \"main\""), "{}", rw.workflow);
    assert_eq!(rw.dropped.len(), 5, "{:?}", rw.dropped);
    for dropped in &rw.dropped {
        let entry = find(&dropped.key).unwrap_or_else(|| panic!("{} is no removed key", dropped.key));
        assert!(!dropped.note.is_empty() && dropped.note == entry.note, "{dropped:?}");
    }
    assert!(rw.dropped.iter().any(|d| d.key == "workflow.deviation.stop_after"));
    assert!(rw.moved.is_empty(), "{:?}", rw.moved);
}
