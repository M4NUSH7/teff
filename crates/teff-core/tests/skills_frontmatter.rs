#[path = "skills_support.rs"]
mod support;

use teff_core::skills::{Invocation, Skill, Skills};
use teff_store::TeffHome;

fn load(extra: &str) -> (Option<Skill>, Vec<String>) {
    let tmp = tempfile::tempdir().unwrap();
    let home = TeffHome::at(tmp.path().join("home"));
    support::write_skill(&home.skills(), "demo", "demo", "A description.", extra, "body");
    let (skills, warnings) = Skills::load(&home, &tmp.path().join("project"), &[]);
    (skills.get("demo").cloned(), warnings)
}

#[test]
fn unknown_nested_blocks_are_ignored_without_consuming_following_fields() {
    for block in [
        "metadata:\n  author: someone\n  options:\n    nested: true\n",
        "tools:\n  - read\n  - write\n",
        "tools:\n- read\n- write\n",
        "metadata:\n\n# comment\n  invocation: user\n  command: false\n",
        "metadata: {nested: {value: true}}\n",
    ] {
        let (skill, warnings) = load(&format!("{block}hook: Still here\n"));
        assert!(warnings.is_empty(), "{block}: {warnings:?}");
        let skill = skill.unwrap();
        assert_eq!(skill.hook, "Still here");
        assert_eq!(skill.description, "A description.");
        assert_eq!(skill.body, "body");
        assert_eq!((skill.invocation, skill.command), (Invocation::Auto, true));
    }
}

#[test]
fn unknown_keys_never_cause_a_skip_whatever_their_value() {
    for extra in [
        "argument-hint: [pr-number] [priority]\n",
        "argument-hint: @file *glob !tag %x &anchor `code`\n",
        "allowed-tools: [Read, \"unclosed\n",
        "license: *\nmodel: &x 1\n",
        "notes: >\n  folded\n  text\n",
        "notes: |\n  literal {\n  text [\n",
    ] {
        let (skill, warnings) = load(extra);
        assert!(warnings.is_empty(), "{extra}: {warnings:?}");
        assert!(skill.is_some(), "{extra}");
    }
}

#[test]
fn an_unknown_key_with_a_value_cannot_be_followed_by_indented_lines() {
    for extra in [
        "license: MIT\n  description: Real text\n",
        "metadata: value\n\n# comment\n  invocation: user\n",
        "a: 1\n b: 2\n",
    ] {
        let (skill, warnings) = load(extra);
        assert!(skill.is_none(), "{extra}");
        assert!(warnings.iter().any(|w| w.contains("unexpected indentation") && w.contains("skipped")), "{extra}: {warnings:?}");
    }
}

#[test]
fn duplicate_unknown_keys_are_reported() {
    for extra in ["license: MIT\nlicense: BSD\n", "metadata:\n  a: 1\nmetadata:\n  b: 2\n"] {
        let (skill, warnings) = load(extra);
        assert!(skill.is_none(), "{extra}");
        assert!(warnings.iter().any(|w| w.contains("appears twice") && w.contains("skipped")), "{extra}: {warnings:?}");
    }
}

#[test]
fn compatibility_booleans_ignore_letter_case_and_reject_other_words() {
    for (extra, invocation, command) in [
        ("disable-model-invocation: True\n", Invocation::User, true),
        ("disable-model-invocation: FALSE\n", Invocation::Auto, true),
        ("user-invocable: False\n", Invocation::Auto, false),
        ("user-invocable: TRUE\n", Invocation::Auto, true),
    ] {
        let (skill, warnings) = load(extra);
        assert!(warnings.is_empty(), "{extra}: {warnings:?}");
        let skill = skill.unwrap();
        assert_eq!((skill.invocation, skill.command), (invocation, command), "{extra}");
    }
    for extra in ["disable-model-invocation: yes\n", "user-invocable: no\n", "user-invocable: on\n", "disable-model-invocation: maybe\n"] {
        let (skill, warnings) = load(extra);
        assert!(skill.is_none(), "{extra}");
        assert!(warnings.iter().any(|w| w.contains("must be true or false") && w.contains("skipped")), "{extra}: {warnings:?}");
    }
}

#[test]
fn disable_model_invocation_true_requires_user_invocation() {
    for (value, invocation) in [("true", Invocation::User), ("false", Invocation::Auto)] {
        let (skill, warnings) = load(&format!("disable-model-invocation: {value}\n"));
        assert!(warnings.is_empty(), "{warnings:?}");
        let skill = skill.unwrap();
        assert_eq!(skill.invocation, invocation);
        assert!(skill.command);
    }
}

#[test]
fn user_invocable_false_disables_the_command() {
    for (value, command) in [("false", false), ("true", true)] {
        let (skill, warnings) = load(&format!("user-invocable: {value}\n"));
        assert!(warnings.is_empty(), "{warnings:?}");
        let skill = skill.unwrap();
        assert_eq!(skill.command, command);
        assert_eq!(skill.invocation, Invocation::Auto);
    }
}

#[test]
fn explicit_keys_override_compatibility_keys_in_either_order() {
    for extra in [
        "disable-model-invocation: true\nuser-invocable: false\ninvocation: auto\ncommand: true\n",
        "invocation: auto\ncommand: true\ndisable-model-invocation: true\nuser-invocable: false\n",
    ] {
        let (skill, warnings) = load(extra);
        assert!(warnings.is_empty(), "{warnings:?}");
        let skill = skill.unwrap();
        assert_eq!((skill.invocation, skill.command), (Invocation::Auto, true));
    }
}

#[test]
fn malformed_known_fields_still_skip_the_skill() {
    for extra in [
        "hook:\n  - nested\n",
        "hook: {nested: map}\n",
        "invocation: auto\n  nested: value\n",
        "invocation: invalid\ndisable-model-invocation: true\n",
        "command: invalid\nuser-invocable: false\n",
        "command: [true]\nuser-invocable: false\n",
        "hook: first\nhook: second\n",
    ] {
        let (skill, warnings) = load(extra);
        assert!(skill.is_none(), "{extra}");
        assert_eq!(warnings.len(), 1, "{extra}: {warnings:?}");
        assert!(warnings[0].contains("skipped"), "{warnings:?}");
    }
}
