//! Typed returns: the JSON a subagent replies with, checked per role.

use serde_json::{Map, Value, json};

use super::SubRole;
use crate::agents::ReturnShape;
use crate::tokens::count;

/// A return is at most this many tokens.
pub const RETURN_TOKENS: usize = 1000;
// [SOT:kernel:scout] Lines an explore return may carry in total.
pub const SCOUT_LINES: usize = 15;
const SEVERITIES: [&str; 3] = ["blocker", "major", "minor"];

/// The exact field list the brief and the retry prompt give a subagent.
// [SOT:agents:return-fields] the fields each role's return must carry
pub fn schema_text(role: SubRole) -> &'static str {
    shape_text(ReturnShape::of_role(role))
}

/// The field list the brief and the retry prompt give for `shape`.
pub fn shape_text(shape: ReturnShape) -> &'static str {
    match shape {
        ReturnShape::Ranges => {
            "files (array of strings), snippets (array of objects with location as file:line and text), summary (string, at most 150 words); at most 15 lines in total"
        }
        ReturnShape::Record => {
            "files_changed (array of strings), check_output (string: the check output, or why you could not run it), summary (string, at most 100 words)"
        }
        ReturnShape::Verdict => {
            "approved (true or false), issues (array of objects with severity as blocker, major or minor, location as file:line, and text)"
        }
        ReturnShape::Text => "plain text, at most 150 words, no JSON",
    }
}

/// The reply as the shape's return, or the one-line reason it is not one.
// [SOT:agents:returns-shape] Validates a sub-agent reply against the `returns` shape of its agent.
pub fn validate_shape(shape: ReturnShape, reply: &str) -> Result<Value, String> {
    let value = if shape == ReturnShape::Text {
        let text = unwrap_fence(reply);
        if text.is_empty() {
            return Err("the reply is empty".into());
        }
        if serde_json::from_str::<Value>(text).is_ok_and(|v| v.is_object()) {
            return Err("the reply is a JSON object; plain text expected".into());
        }
        json!({ "summary": text })
    } else {
        let value: Value =
            serde_json::from_str(unwrap_fence(reply)).map_err(|e| format!("not a JSON object: {e}"))?;
        let object = value.as_object().ok_or("not a JSON object")?;
        match shape {
            ReturnShape::Ranges => explore(object)?,
            ReturnShape::Record => worker(object)?,
            _ => reviewer(object)?,
        }
        value
    };
    let tokens = count(&value.to_string());
    if tokens > RETURN_TOKENS {
        return Err(format!("the return is {tokens} tokens; the limit is {RETURN_TOKENS}"));
    }
    Ok(value)
}

/// The summary of a dropped return: the reason and what was expected.
pub fn dropped_summary(shape: ReturnShape, reason: &str) -> String {
    format!("return dropped: {reason}; expected: {}", shape_text(shape))
}

/// The prompt that asks a subagent once more for a valid return.
pub fn retry_prompt(shape: ReturnShape, reason: &str) -> String {
    if shape == ReturnShape::Text {
        return format!("your reply was not valid: {reason}; reply with {} only", shape_text(shape));
    }
    format!(
        "your reply was not valid: {reason}; reply with the JSON only, with exactly these fields: {}",
        shape_text(shape)
    )
}

/// A reply with a fenced block unwrapped.
fn unwrap_fence(text: &str) -> &str {
    let t = text.trim();
    let Some(rest) = t.strip_prefix("```") else { return t };
    let body = rest.split_once('\n').map_or("", |(_, body)| body);
    body.trim_end().strip_suffix("```").unwrap_or(body).trim()
}

/// The reply as the role's return, or the one-line reason it is not one.
pub fn validate(role: SubRole, reply: &str) -> Result<Value, String> {
    validate_shape(ReturnShape::of_role(role), reply)
}

/// The line that stands for a valid return in `SubagentStopped` and the inbox.
pub fn summary(ret: &Value) -> String {
    if let Some(s) = ret.get("summary").and_then(Value::as_str) {
        return s.to_string();
    }
    let issues = ret.get("issues").and_then(Value::as_array).map_or(0, Vec::len);
    match ret.get("approved").and_then(Value::as_bool) {
        Some(true) if issues == 0 => "approved".into(),
        Some(true) => format!("approved with {issues} issues"),
        _ => format!("not approved: {issues} issues"),
    }
}

pub fn files_changed(ret: &Value) -> Vec<String> {
    strings(ret.get("files_changed"))
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

fn only(o: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    match o.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(format!("unknown field `{k}`")),
        None => Ok(()),
    }
}

fn string_list(o: &Map<String, Value>, key: &str) -> Result<(), String> {
    match o.get(key) {
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => Ok(()),
        Some(_) => Err(format!("`{key}` must be an array of strings")),
        None => Err(format!("missing `{key}`")),
    }
}

fn string_field<'a>(o: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    match o.get(key) {
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(format!("`{key}` must be a string")),
        None => Err(format!("missing `{key}`")),
    }
}

fn words(o: &Map<String, Value>, key: &str, limit: usize) -> Result<(), String> {
    let n = string_field(o, key)?.split_whitespace().count();
    if n > limit {
        return Err(format!("`{key}` is {n} words; the limit is {limit}"));
    }
    Ok(())
}

fn location(text: &str) -> bool {
    text.rsplit_once(':')
        .is_some_and(|(file, line)| !file.is_empty() && line.starts_with(|c: char| c.is_ascii_digit()))
}

fn explore(o: &Map<String, Value>) -> Result<(), String> {
    only(o, &["files", "snippets", "summary"])?;
    string_list(o, "files")?;
    let snippets = match o.get("snippets") {
        Some(Value::Array(s)) => s,
        Some(_) => return Err("`snippets` must be an array".into()),
        None => return Err("missing `snippets`".into()),
    };
    let mut lines = 0;
    for (i, s) in snippets.iter().enumerate() {
        let s = s.as_object().ok_or(format!("snippets[{i}] must be an object"))?;
        only(s, &["location", "text"]).map_err(|e| format!("snippets[{i}]: {e}"))?;
        let at = string_field(s, "location").map_err(|e| format!("snippets[{i}]: {e}"))?;
        if !location(at) {
            return Err(format!("snippets[{i}].location `{at}` is not file:line"));
        }
        let text = string_field(s, "text").map_err(|e| format!("snippets[{i}]: {e}"))?;
        lines += text.lines().count();
    }
    words(o, "summary", 150)?;
    lines += string_field(o, "summary")?.lines().count();
    if lines > SCOUT_LINES {
        return Err(format!("return has {lines} lines; the limit is {SCOUT_LINES}"));
    }
    Ok(())
}

fn worker(o: &Map<String, Value>) -> Result<(), String> {
    only(o, &["files_changed", "check_output", "summary"])?;
    string_list(o, "files_changed")?;
    string_field(o, "check_output")?;
    words(o, "summary", 100)
}

fn reviewer(o: &Map<String, Value>) -> Result<(), String> {
    only(o, &["approved", "issues"])?;
    if !matches!(o.get("approved"), Some(Value::Bool(_))) {
        return Err("`approved` must be true or false".into());
    }
    let issues = match o.get("issues") {
        Some(Value::Array(i)) => i,
        Some(_) => return Err("`issues` must be an array".into()),
        None => return Err("missing `issues`".into()),
    };
    for (i, issue) in issues.iter().enumerate() {
        let issue = issue.as_object().ok_or(format!("issues[{i}] must be an object"))?;
        only(issue, &["severity", "location", "text"]).map_err(|e| format!("issues[{i}]: {e}"))?;
        let severity = string_field(issue, "severity").map_err(|e| format!("issues[{i}]: {e}"))?;
        if !SEVERITIES.contains(&severity) {
            return Err(format!("issues[{i}].severity `{severity}` is not blocker, major or minor"));
        }
        let at = string_field(issue, "location").map_err(|e| format!("issues[{i}]: {e}"))?;
        if !location(at) {
            return Err(format!("issues[{i}].location `{at}` is not file:line"));
        }
        string_field(issue, "text").map_err(|e| format!("issues[{i}]: {e}"))?;
    }
    Ok(())
}
