//! The three agent files that ship in the binary: names, keys, values and ceilings.

use teff_core::agents::bundled::files;

const NAMES: [&str; 3] = ["explore.scout.toml", "reviewer.verifier.toml", "utility.scribe.toml"];
const OVERRIDE_COMMENT: &str = "# Copy to ~/.teff/agents/ or .teff/agents/ and edit; the copy wins by name.";
const KEYS: [&str; 19] = [
    "description", "models", "effort", "skills", "tools", "read", "write", "exec", "network", "mcp", "max_turns", "budget_usd",
    "budget_tokens", "deviation", "prompt", "prompt_file", "returns", "slash", "spawnable",
];

fn text_of(name: &str) -> &'static str {
    files().iter().find(|(n, _)| *n == name).map(|(_, text)| *text).unwrap_or_else(|| panic!("no bundled file {name}"))
}

fn table_of(name: &str) -> toml::Table {
    toml::from_str(text_of(name)).unwrap_or_else(|e| panic!("{name} is not valid TOML: {e}"))
}

fn strings(table: &toml::Table, key: &str) -> Vec<String> {
    table
        .get(key)
        .and_then(toml::Value::as_array)
        .unwrap_or_else(|| panic!("`{key}` is not a list"))
        .iter()
        .map(|v| v.as_str().expect("a string").to_string())
        .collect()
}

#[test]
fn files_returns_the_three_names_in_order() {
    let names: Vec<&str> = files().iter().map(|(name, _)| *name).collect();
    assert_eq!(names, NAMES);
}

#[test]
fn each_file_is_valid_toml_with_known_keys() {
    for name in NAMES {
        let text = text_of(name);
        assert!(text.starts_with(OVERRIDE_COMMENT), "{name} must start with the override comment");
        for key in table_of(name).keys() {
            assert!(KEYS.contains(&key.as_str()), "{name}: `{key}` is not an agent key");
        }
    }
}

#[test]
fn scout_matches_the_spec() {
    let scout = table_of("explore.scout.toml");
    assert_eq!(scout["description"].as_str(), Some("Finds where something lives. Returns file and line ranges."));
    assert_eq!(scout["effort"].as_str(), Some("low"));
    assert_eq!(scout["max_turns"].as_integer(), Some(4));
    assert_eq!(scout["returns"].as_str(), Some("ranges"));
    assert_eq!(scout["slash"].as_bool(), Some(true));
    assert_eq!(strings(&scout, "tools"), ["read", "search"]);
    assert!(strings(&scout, "skills").is_empty());
    assert!(strings(&scout, "mcp").is_empty());
}

#[test]
fn verifier_returns_a_verdict_and_asks_for_file_and_line() {
    let verifier = table_of("reviewer.verifier.toml");
    assert_eq!(verifier["returns"].as_str(), Some("verdict"));
    let prompt = verifier["prompt"].as_str().expect("an inline prompt");
    assert!(prompt.contains("file:line"), "{prompt}");
}

#[test]
fn scribe_is_user_only_and_has_no_tools() {
    let scribe = table_of("utility.scribe.toml");
    assert_eq!(scribe["spawnable"].as_bool(), Some(false));
    assert!(!scribe.contains_key("tools"));
    assert_eq!(scribe["returns"].as_str(), Some("text"));
    assert_eq!(scribe["max_turns"].as_integer(), Some(1));
}

#[test]
fn no_file_sets_access_keys() {
    for name in NAMES {
        let table = table_of(name);
        for key in ["write", "exec", "network", "models", "prompt_file"] {
            assert!(!table.contains_key(key), "{name} sets `{key}`");
        }
    }
}

#[test]
fn tools_stay_inside_the_prefix_ceiling() {
    for (name, ceiling) in [("explore.scout.toml", &["read", "search"][..]), ("reviewer.verifier.toml", &["read", "search", "shell"][..])] {
        for tool in strings(&table_of(name), "tools") {
            assert!(ceiling.contains(&tool.as_str()), "{name}: `{tool}` is above the ceiling");
        }
    }
}
