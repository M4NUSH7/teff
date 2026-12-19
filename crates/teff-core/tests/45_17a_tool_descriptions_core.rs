//! The descriptions of `read`, `search`, `edit`, `write` and `shell`: one sentence, one example, a token cap; `code` adds one line per verb.

#[path = "suite/tools_common/mod.rs"]
mod tools_common;

use serde_json::{Value, json};
use teff_core::code_tool::CodeTools;
use teff_core::tokens;
use teff_core::tool::ToolProvider;
use tools_common::{Env, session_agent, session_tools, tool};

const NAMES: [&str; 6] = ["read", "search", "edit", "write", "shell", "code"];

/// `(name, description, schema)` of the six tools, in `NAMES` order.
fn six() -> Vec<(String, String, Value)> {
    let env = Env::new();
    let mut tools = session_tools(&env);
    tools.extend(CodeTools::new(None).tools(&session_agent()));
    NAMES
        .iter()
        .map(|name| {
            let found = tool(&tools, name);
            let def = found.def();
            (def.name.clone(), def.description.clone(), def.schema.clone())
        })
        .collect()
}

/// The sentence and the example object of `{sentence} Example: {object}.`
fn parts(name: &str, description: &str) -> (String, Value) {
    let (sentence, rest) = description
        .split_once(" Example: ")
        .unwrap_or_else(|| panic!("{name}: the description has no ` Example: `: {description}"));
    let object = rest.strip_suffix('.').unwrap_or(rest);
    let example = serde_json::from_str(object).unwrap_or_else(|e| panic!("{name}: the example is not JSON ({e}): {rest}"));
    (sentence.to_string(), example)
}

fn without_property_descriptions(schema: &Value) -> Value {
    let mut stripped = schema.clone();
    if let Some(properties) = stripped.get_mut("properties").and_then(Value::as_object_mut) {
        for property in properties.values_mut().filter_map(Value::as_object_mut) {
            property.remove("description");
        }
    }
    stripped
}

#[test]
fn each_description_is_one_sentence_and_one_example() {
    for (name, description, _) in six() {
        let (sentence, example) = parts(&name, &description);
        if name != "code" {
            assert!(sentence.ends_with('.') && sentence.matches('.').count() == 1, "{name}: one full stop, at the end: {sentence}");
            assert!(!sentence.contains('\n'), "{name}: {sentence}");
        }
        assert!(example.as_object().is_some_and(|o| !o.is_empty()), "{name}: the example is one JSON object with arguments: {example}");
    }
}

#[test]
fn the_example_uses_only_schema_arguments() {
    for (name, description, schema) in six() {
        let (_, example) = parts(&name, &description);
        let properties = schema["properties"].as_object().unwrap_or_else(|| panic!("{name}: no properties"));
        for key in example.as_object().expect("an object").keys() {
            assert!(properties.contains_key(key), "{name}: `{key}` is not a property of the schema");
        }
    }
}

#[test]
fn each_description_is_within_its_token_cap() {
    for (name, description, _) in six() {
        parts(&name, &description);
        let used = tokens::count(&description);
        let cap = if name == "code" { 200 } else { 45 };
        assert!(used <= cap, "{name}: {used} tokens: {description}");
    }
}

#[test]
fn the_other_five_together_are_within_210_tokens() {
    let all = six();
    let used: usize = all.iter().filter(|(name, _, _)| name != "code").map(|(_, description, _)| tokens::count(description)).sum();
    assert!(used <= 210, "{used} tokens in all");
}

#[test]
fn the_first_sentences_are_as_specified() {
    let shell = if cfg!(windows) { "PowerShell" } else { "sh" };
    let expected = [
        "Read a file or a stored blob; pass start_line and end_line for exact lines.".to_string(),
        "Search file contents with a regex in Rust syntax.".to_string(),
        "Replace exact text in a file; old must occur once unless replace_all is set.".to_string(),
        "Write a whole file, replacing it if it exists.".to_string(),
        format!("Run a command with {shell} in the project."),
        "Query the code index with one operation: map, find, show, callers, callees or pattern.".to_string(),
    ];
    for ((name, description, _), want) in six().iter().zip(&expected) {
        let sentence = parts(name, description).0;
        assert_eq!(sentence.lines().next(), Some(want.as_str()), "{name}");
    }
}

#[test]
fn the_schemas_are_unchanged_but_for_property_descriptions() {
    let former = [
        json!({"type": "object", "properties": {"path": {"type": "string"}, "blob": {"type": "string"}, "start_line": {"type": "integer", "minimum": 1}, "end_line": {"type": "integer", "minimum": 1}}}),
        json!({"type": "object", "properties": {"pattern": {"type": "string"}, "path": {"type": "string"}, "glob": {"type": "string"}, "literal": {"type": "boolean"}, "ignore_case": {"type": "boolean"}, "max": {"type": "integer", "minimum": 1, "maximum": 500}}, "required": ["pattern"]}),
        json!({"type": "object", "properties": {"path": {"type": "string"}, "old": {"type": "string"}, "new": {"type": "string"}, "replace_all": {"type": "boolean"}}, "required": ["path", "old", "new"]}),
        json!({"type": "object", "properties": {"path": {"type": "string"}, "content": {"type": "string"}}, "required": ["path", "content"]}),
        json!({"type": "object", "properties": {"command": {"type": "string"}, "timeout_ms": {"type": "integer", "minimum": 1, "maximum": 600_000}, "cwd": {"type": "string"}}, "required": ["command"]}),
        json!({"type": "object", "properties": {
            "op": {"type": "string", "enum": ["map", "find", "show", "callers", "callees", "pattern", "path", "affected", "explain", "file", "query", "hubs", "history", "diff"]},
            "path": {"type": "string"},
            "budget": {"type": "integer", "minimum": 100, "maximum": 8000},
            "query": {"type": "string"},
            "id": {"type": "string"},
            "to": {"type": "string"},
            "by": {"type": "string", "enum": ["in", "out", "total"]},
            "commit": {"type": "string"},
            "before": {"type": "string"},
            "from_line": {"type": "integer", "minimum": 1},
            "limit": {"type": "integer", "minimum": 1, "maximum": 100},
            "pattern": {"type": "string"},
            "rule": {"type": "string"},
            "lang": {"type": "string", "enum": ["rust", "typescript", "tsx", "javascript", "python", "go"]},
            "fix": {"type": "string"}
        }, "required": ["op"]}),
    ];
    for ((name, _, schema), want) in six().iter().zip(&former) {
        assert_eq!(&without_property_descriptions(schema), want, "{name}");
    }
}
