//! A sub-agent reply is checked against the return shape of its agent; a bad one is never repaired.

use serde_json::{Value, json};
use teff_core::agents::ReturnShape;
use teff_core::subagents::SubRole;
use teff_core::subagents::returns::{RETURN_TOKENS, dropped_summary, schema_text, shape_text, validate, validate_shape};
use teff_core::tokens::count;

const ROLES: [SubRole; 5] = [SubRole::Explore, SubRole::Worker, SubRole::Implementor, SubRole::Reviewer, SubRole::Utility];
const RANGES_FIELDS: &str = "files (array of strings), snippets (array of objects with location as file:line and text), summary (string, at most 150 words); at most 15 lines in total";
const RECORD_FIELDS: &str = "files_changed (array of strings), check_output (string: the check output, or why you could not run it), summary (string, at most 100 words)";
const VERDICT_FIELDS: &str = "approved (true or false), issues (array of objects with severity as blocker, major or minor, location as file:line, and text)";
const TEXT_FIELDS: &str = "plain text, at most 150 words, no JSON";

fn ranges_reply(location: &str) -> String {
    json!({"files": ["src/a.rs"], "snippets": [{"location": location, "text": "fn a()"}], "summary": "found"}).to_string()
}

fn record_reply() -> String {
    json!({"files_changed": ["a.rs"], "check_output": "ok", "summary": "changed"}).to_string()
}

fn verdict_reply() -> String {
    json!({"approved": false, "issues": [{"severity": "major", "location": "a.rs:3", "text": "bug"}]}).to_string()
}

/// A body of well over the return token limit that is one line and few fields.
fn big() -> String {
    "lorem ipsum dolor sit amet ".repeat(400)
}

fn too_big_reply(shape: ReturnShape) -> String {
    match shape {
        ReturnShape::Ranges => json!({"files": [big()], "snippets": [], "summary": "ok"}).to_string(),
        ReturnShape::Record => json!({"files_changed": [], "check_output": big(), "summary": "ok"}).to_string(),
        ReturnShape::Verdict => json!({"approved": false, "issues": [{"severity": "minor", "location": "a.rs:1", "text": big()}]}).to_string(),
        ReturnShape::Text => big(),
    }
}

#[test]
fn ranges_accepts_a_line_range_and_a_single_line() {
    for location in ["src/a.rs:10-20", "src/a.rs:10"] {
        let reply = ranges_reply(location);
        let value = validate_shape(ReturnShape::Ranges, &reply).unwrap_or_else(|e| panic!("{location}: {e}"));
        assert_eq!(value, serde_json::from_str::<Value>(&reply).unwrap());
    }
}

#[test]
fn ranges_refuses_a_location_without_a_line() {
    let error = validate_shape(ReturnShape::Ranges, &ranges_reply("src/a.rs")).unwrap_err();
    assert!(error.contains("is not file:line"), "{error}");
    assert!(error.contains("src/a.rs"), "{error}");
}

#[test]
fn verdict_and_record_match_the_old_role_rules() {
    let (verdict, record, ranges) = (verdict_reply(), record_reply(), ranges_reply("a.rs:1"));
    assert_eq!(validate_shape(ReturnShape::Verdict, &verdict), validate(SubRole::Reviewer, &verdict));
    assert_eq!(validate_shape(ReturnShape::Record, &record), validate(SubRole::Worker, &record));
    assert_eq!(validate_shape(ReturnShape::Record, &record), validate(SubRole::Implementor, &record));
    assert!(validate_shape(ReturnShape::Verdict, &verdict).is_ok());
    assert!(validate_shape(ReturnShape::Record, &record).is_ok());
    assert!(validate_shape(ReturnShape::Record, &ranges).is_err());
    assert!(validate_shape(ReturnShape::Verdict, &record).is_err());
    assert!(validate_shape(ReturnShape::Ranges, &verdict).is_err());
    let worded = json!({"files_changed": [], "check_output": "", "summary": vec!["w"; 101].join(" ")}).to_string();
    assert_eq!(validate_shape(ReturnShape::Record, &worded).unwrap_err(), "`summary` is 101 words; the limit is 100");
}

#[test]
fn text_accepts_plain_text_and_wraps_it() {
    assert_eq!(validate_shape(ReturnShape::Text, "  plain note  \n").unwrap(), json!({"summary": "plain note"}));
    assert_eq!(validate_shape(ReturnShape::Text, "```\nplain note\n```").unwrap(), json!({"summary": "plain note"}));
    let multi = validate_shape(ReturnShape::Text, "first line\nsecond line").unwrap();
    assert_eq!(multi["summary"], "first line\nsecond line");
}

#[test]
fn text_refuses_empty_and_json_objects() {
    for reply in ["", "   \n", "{\"a\":1}", "```json\n{\"a\":1}\n```"] {
        assert!(validate_shape(ReturnShape::Text, reply).is_err(), "{reply:?} was accepted");
    }
}

#[test]
fn every_shape_enforces_the_token_limit() {
    assert_eq!(RETURN_TOKENS, 1000);
    for shape in [ReturnShape::Ranges, ReturnShape::Record, ReturnShape::Verdict, ReturnShape::Text] {
        let reply = too_big_reply(shape);
        assert!(count(&reply) > RETURN_TOKENS, "{shape:?}: the fixture is too small");
        let error = validate_shape(shape, &reply).unwrap_err();
        let n = error
            .strip_prefix("the return is ")
            .and_then(|rest| rest.strip_suffix(&format!(" tokens; the limit is {RETURN_TOKENS}")))
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or_else(|| panic!("{shape:?}: unexpected message `{error}`"));
        assert!(n > RETURN_TOKENS, "{shape:?}: {error}");
    }
}

#[test]
fn of_role_maps_the_five_sub_roles() {
    assert_eq!(ReturnShape::of_role(SubRole::Explore), ReturnShape::Ranges);
    assert_eq!(ReturnShape::of_role(SubRole::Reviewer), ReturnShape::Verdict);
    assert_eq!(ReturnShape::of_role(SubRole::Worker), ReturnShape::Record);
    assert_eq!(ReturnShape::of_role(SubRole::Implementor), ReturnShape::Record);
    assert_eq!(ReturnShape::of_role(SubRole::Utility), ReturnShape::Text);
}

#[test]
fn shape_text_names_the_fields() {
    assert_eq!(shape_text(ReturnShape::Ranges), RANGES_FIELDS);
    assert_eq!(shape_text(ReturnShape::Record), RECORD_FIELDS);
    assert_eq!(shape_text(ReturnShape::Verdict), VERDICT_FIELDS);
    assert_eq!(shape_text(ReturnShape::Text), TEXT_FIELDS);
}

#[test]
fn the_old_entry_points_still_work() {
    assert_eq!(schema_text(SubRole::Explore), RANGES_FIELDS);
    assert_eq!(schema_text(SubRole::Worker), RECORD_FIELDS);
    assert_eq!(schema_text(SubRole::Implementor), RECORD_FIELDS);
    assert_eq!(schema_text(SubRole::Reviewer), VERDICT_FIELDS);
    assert_eq!(schema_text(SubRole::Utility), TEXT_FIELDS);
    let replies = [
        (SubRole::Explore, ranges_reply("a.rs:12")),
        (SubRole::Worker, record_reply()),
        (SubRole::Implementor, record_reply()),
        (SubRole::Reviewer, verdict_reply()),
        (SubRole::Utility, "plain note".to_string()),
    ];
    for (role, reply) in &replies {
        assert!(validate(*role, reply).is_ok(), "{role:?}");
        assert_eq!(validate(*role, reply), validate_shape(ReturnShape::of_role(*role), reply), "{role:?}");
        for other in ROLES {
            assert_eq!(schema_text(other), shape_text(ReturnShape::of_role(other)), "{other:?}");
        }
    }
    assert!(validate(SubRole::Worker, &ranges_reply("a.rs:12")).is_err());
}

#[test]
fn a_dropped_return_says_what_was_expected() {
    let text = dropped_summary(ReturnShape::Ranges, "missing `files`");
    assert_eq!(text, format!("return dropped: missing `files`; expected: {RANGES_FIELDS}"));
    assert_eq!(dropped_summary(ReturnShape::Text, "the reply is empty"), format!("return dropped: the reply is empty; expected: {TEXT_FIELDS}"));
}
