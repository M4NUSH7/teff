//! The settings index: titles, categories, keywords, ranking and the popup rows.

use std::collections::HashSet;

use teff_core::commands::settings_index::{
    CATEGORIES, CHIPS, HAND, Setting, all, category_of, command_rows, for_key, rank, title,
};
use teff_core::config::schema::Registry;
use teff_core::protocol::CommandKind;

fn entry(key: &str) -> Setting {
    all().into_iter().find(|s| s.key == key).unwrap_or_else(|| panic!("no entry {key}"))
}

fn has(setting: &Setting, words: &[&str]) {
    for word in words {
        assert!(setting.keywords.iter().any(|k| k == word), "{} lacks {word}: {:?}", setting.key, setting.keywords);
    }
}

fn sample() -> Setting {
    Setting {
        key: "workflow.roles.judge".into(),
        title: "Roles judge".into(),
        category: "models",
        description: "Remote decisions providers for the typed judge".into(),
        keywords: vec!["critic".into(), "grader".into()],
        default_text: String::new(),
        values: String::new(),
    }
}

#[test]
fn every_non_hidden_schema_key_has_an_entry_and_no_hidden_key_does() {
    let registry = Registry::shared();
    let indexed: HashSet<String> = all().into_iter().map(|s| s.key).collect();
    for key in registry.all() {
        assert_eq!(indexed.contains(key.path), !key.hidden, "{}", key.path);
    }
    assert_eq!(indexed.len(), registry.all().iter().filter(|k| !k.hidden).map(|k| k.path).collect::<HashSet<_>>().len());
    for hidden in ["providers.*.base_url", "providers.*.format", "permissions.mode", "permissions.allow"] {
        assert!(!indexed.contains(hidden), "{hidden}");
    }
}

#[test]
fn an_entry_carries_the_doc_the_default_and_the_allowed_values() {
    let style = entry("general.output_style");
    assert_eq!(style.description, "How terse the replies are");
    assert_eq!(style.default_text, "efficient");
    assert_eq!(style.values, "efficient|descriptive");
    assert_eq!(style.category, "output");
    assert_eq!(entry("subagents.max").values, "1-16");
    assert_eq!(entry("subagents.max").default_text, "3");
}

#[test]
fn sixty_hand_entries_name_real_keys_and_carry_three_to_eight_lower_case_words() {
    assert!(HAND.len() >= 60, "{}", HAND.len());
    let registry = Registry::shared();
    for (key, title, words) in HAND {
        assert!(registry.get(key).is_some_and(|k| k.path == *key), "{key} is not a schema key");
        assert!(!title.is_empty(), "{key}");
        let list: Vec<&str> = words.split_whitespace().collect();
        assert!((3..=8).contains(&list.len()), "{key}: {list:?}");
        for word in list {
            assert!(word.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()), "{key}: {word}");
        }
    }
    let keys: HashSet<&str> = HAND.iter().map(|h| h.0).collect();
    assert_eq!(keys.len(), HAND.len(), "a key listed twice");
}

#[test]
fn no_title_or_keyword_names_an_agent_tool_model_or_vendor() {
    // AGENTS.md rule 14: product files stay vendor-neutral.
    const NAMES: [&str; 10] =
        ["claude", "anthropic", "codex", "cursor", "openai", "gpt", "gemini", "opencode", "copilot", "windsurf"];
    for (key, title, words) in HAND {
        let text = format!("{title} {words}").to_lowercase();
        for name in NAMES {
            assert!(!text.contains(name), "{key} names {name}: {title} / {words}");
        }
    }
    for setting in all() {
        let text = format!("{} {}", setting.title, setting.keywords.join(" ")).to_lowercase();
        for name in NAMES {
            assert!(!text.contains(name), "{} names {name}", setting.key);
        }
    }
}

#[test]
fn the_required_associations_hold() {
    for key in ["workflow.roles.judge", "local.judge"] {
        has(&entry(key), &["reviewer", "critic", "grader", "evaluator", "decision"]);
    }
    has(&entry("providers.*.key_env"), &["provider", "login", "token", "secret", "api"]);
    has(&entry("context.shell_output_max"), &["shell", "bang", "bash", "terminal"]);
    has(&entry("general.output_style"), &["terse", "verbose", "style"]);
    for key in ["general.clear_on_start", "general.clear_scrollback"] {
        has(&entry(key), &["clear", "history", "scrollback"]);
    }
}

#[test]
fn a_key_without_a_hand_entry_gets_a_title_made_from_its_last_two_segments() {
    assert_eq!(title("workflow.waves.min_units"), "Waves min units");
    assert_eq!(title("routing.difficulty.files"), "Difficulty files");
    assert_eq!(entry("workflow.waves.min_units").title, "Waves min units");
    assert!(entry("workflow.waves.min_units").keywords.is_empty());
    // a hand title wins over the made one
    assert_eq!(title("workflow.roles.judge"), "Judge model");
}

#[test]
fn title_works_for_a_wildcard_key_and_for_a_concrete_key_under_it() {
    assert_eq!(title("providers.*.key_env"), "API key source");
    assert_eq!(title("providers.acme.key_env"), "API key source");
    assert_eq!(title("providers.*.models.*.price_input"), "Models price input");
    assert_eq!(title("mcp.servers.docs.enabled"), "MCP server on");
    assert_eq!(for_key("providers.acme.key_env").key, "providers.*.key_env");
    // a hidden key is not in the index but still has a title
    assert_eq!(for_key("permissions.mode").title, "Permissions mode");
    assert_eq!(title(""), "");
}

#[test]
fn the_categories_follow_the_key() {
    let of = category_of;
    for key in ["workflow.roles.worker", "workflow.effort.reviewer", "local.judge", "local.judge_source", "providers.*.key_env"] {
        assert_eq!(of(key), "models", "{key}");
    }
    assert_eq!(of("harness.rtk"), "harness");
    assert_eq!(of("harness.prompt.sot"), "harness");
    assert_eq!(of("general.output_style"), "output");
    assert_eq!(of("workflow.output_style"), "output");
    assert_eq!(of("workflow.checks.test_at_end"), "workflow");
    assert_eq!(of("workflow.output.narration"), "workflow");
    assert_eq!(of("cache.ttl"), "cache");
    assert_eq!(of("workflow.cache.*.ttl"), "cache");
    assert_eq!(of("hooks.run"), "hooks");
    assert_eq!(of("workflow.hooks.run"), "hooks");
    assert_eq!(of("context.compact_at"), "general");
    assert_eq!(of("index.enabled"), "general");
    assert_eq!(CHIPS, ["all", "models", "harness", "output", "workflow", "cache", "hooks", "general"]);
    assert_eq!(CATEGORIES.to_vec(), CHIPS[1..].to_vec());
}

#[test]
fn the_index_lists_by_category_then_key() {
    let order: Vec<(usize, String)> = all()
        .into_iter()
        .map(|s| (CATEGORIES.iter().position(|c| *c == s.category).unwrap(), s.key))
        .collect();
    let mut sorted = order.clone();
    sorted.sort();
    assert_eq!(order, sorted);
}

#[test]
fn tier_0_is_an_exact_title_or_key() {
    let s = sample();
    assert_eq!(rank(&s, "Roles Judge", ""), Some(0));
    assert_eq!(rank(&s, "workflow.roles.judge", ""), Some(0));
    assert_eq!(rank(&s, "  WORKFLOW.ROLES.JUDGE ", ""), Some(0));
}

#[test]
fn tier_1_is_every_query_word_as_a_word_of_the_title() {
    assert_eq!(rank(&sample(), "judge roles", ""), Some(1));
    assert_eq!(rank(&sample(), "judge", ""), Some(1));
}

#[test]
fn tier_2_is_the_query_as_a_phrase_inside_the_title() {
    assert_eq!(rank(&sample(), "oles jud", ""), Some(2));
    assert_eq!(rank(&sample(), "jud", ""), Some(2));
    // the words are in the title but not as one phrase, and no later tier has them
    assert_eq!(rank(&sample(), "roles ud", ""), None);
    assert_eq!(rank(&sample(), "judge ol", ""), None);
}

#[test]
fn tier_3_is_every_query_word_starting_a_keyword() {
    assert_eq!(rank(&sample(), "crit", ""), Some(3));
    assert_eq!(rank(&sample(), "critic grad", ""), Some(3));
    // every word must hit a keyword
    assert_eq!(rank(&sample(), "critic zebra", ""), None);
}

#[test]
fn tier_4_is_every_query_word_in_the_description() {
    assert_eq!(rank(&sample(), "remote typed", ""), Some(4));
    assert_eq!(rank(&sample(), "remote zebra", ""), None);
}

#[test]
fn tier_5_is_the_query_in_the_current_value_and_otherwise_no_match() {
    assert_eq!(rank(&sample(), "acme/judge-1", "acme/judge-1"), Some(5));
    assert_eq!(rank(&sample(), "acme/judge-1", "other"), None);
    assert_eq!(rank(&sample(), "zebra", "efficient"), None);
}

#[test]
fn an_empty_query_matches_everything_at_one_tier_so_the_index_order_stays() {
    for s in all().iter().take(20) {
        assert_eq!(rank(s, "", ""), Some(0), "{}", s.key);
        assert_eq!(rank(s, "  ", ""), Some(0), "{}", s.key);
    }
}

#[test]
fn words_split_at_space_dot_underscore_and_dash() {
    let hit = Setting { title: "Shell output limit".into(), ..sample() };
    assert_eq!(rank(&hit, "shell_output-limit", ""), Some(1));
    assert_eq!(rank(&hit, "limit.output", ""), Some(1));
}

#[test]
fn the_reviewer_word_finds_the_judge_model_through_its_keywords() {
    let judge = entry("workflow.roles.judge");
    assert_eq!(rank(&judge, "reviewer", ""), Some(3));
    assert_eq!(rank(&judge, "grader", ""), Some(3));
    assert_eq!(rank(&entry("context.shell_output_max"), "bash", ""), Some(3));
}

#[test]
fn command_rows_are_one_setting_row_per_key_without_a_wildcard() {
    let rows = command_rows();
    assert!(rows.len() > 100, "{}", rows.len());
    for row in &rows {
        assert_eq!(row.kind, CommandKind::Setting, "{}", row.name);
        assert!(!row.name.split('.').any(|p| p == "*"), "{}", row.name);
        assert!(CATEGORIES.contains(&row.summary.as_str()), "{}", row.summary);
        assert!(!row.hidden);
    }
    let names: HashSet<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert!(names.contains("workflow.roles.judge") && names.contains("context.shell_output_max"));
    assert!(!names.contains("providers.*.key_env") && !names.contains("permissions.mode"));
    let wildcards = all().iter().filter(|s| s.key.contains('*')).count();
    assert_eq!(rows.len() + wildcards, all().len());
}

#[test]
fn a_command_row_carries_the_title_words_and_the_keywords() {
    let rows = command_rows();
    let judge = rows.iter().find(|r| r.name == "workflow.roles.judge").unwrap();
    assert_eq!(judge.summary, "models");
    for word in ["judge", "model", "reviewer", "critic", "grader", "evaluator", "decision"] {
        assert!(judge.keywords.iter().any(|k| k == word), "{word}: {:?}", judge.keywords);
    }
}
