//! What each settings key accepts, in one table (ADR 0006 A.6). `teff config`, `/config` and
//! `load` all check values here: a write out of range is refused, a loaded one is a warning and
//! the default applies.

use std::sync::LazyLock;

use serde_json::Value;

use super::merge::join;
use super::schema::Registry;

/// The values a key takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ValueKind {
    Int { min: i64, max: i64 },
    Float { min: f64, max: f64 },
    DurationMs { min: u64, max: u64 },
    Choice(&'static [&'static str]),
    Bool,
    /// One `provider/model`.
    Model,
    /// A list of `provider/model`; a bare one is a one-element list when written.
    ModelList,
    Text,
}

impl ValueKind {
    /// The type name shown in the schema table.
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Int { .. } => "int",
            Self::Float { .. } => "float",
            Self::DurationMs { .. } => "duration",
            Self::Choice(_) => "enum",
            Self::Bool => "bool",
            Self::Model => "model",
            Self::ModelList => "model[]",
            Self::Text => "string",
        }
    }

    /// The bound as a short label for a prompt (`0-1`, `low|medium|high`); `None` for text.
    pub fn label(&self) -> Option<String> {
        match self {
            Self::Int { min, max } => Some(format!("{min}-{max}")),
            Self::Float { min, max } => Some(format!("{min}-{max}")),
            Self::DurationMs { min, max } => Some(format!("{min}-{max} ms")),
            Self::Choice(options) => Some(options.join("|")),
            Self::Bool => Some("true|false".into()),
            Self::Model | Self::ModelList => Some("provider/model".into()),
            Self::Text => None,
        }
    }
}

/// One row: a dotted key (`*` matches one segment; array elements share their array's key, as
/// `hooks.timeout_ms`) and what it accepts. `workflow.json` keys carry the `workflow.` prefix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeyRule {
    pub key: &'static str,
    pub kind: ValueKind,
}

pub(crate) const RATIO: ValueKind = ValueKind::Float { min: 0.0, max: 1.0 };
pub(crate) const STYLES: ValueKind = ValueKind::Choice(&["efficient", "descriptive"]);
pub(crate) const EFFORT: ValueKind = ValueKind::Choice(&["low", "medium", "high"]);
pub(crate) const SUBAGENTS: ValueKind = ValueKind::Int { min: 1, max: 16 };
pub(crate) const HOOK_EVENTS: ValueKind = ValueKind::Choice(&[
    "session_start",
    "user_prompt",
    "pre_tool",
    "post_tool",
    "gate_result",
    "subagent_start",
    "subagent_stop",
    "pre_git",
    "pre_compact",
    "turn_end",
    "session_end",
]);
pub(crate) const HOOK_TIMEOUT: ValueKind = ValueKind::DurationMs { min: 1, max: 600_000 };
pub(crate) const ORCHESTRATOR_TTL: ValueKind = ValueKind::DurationMs { min: 60_000, max: 86_400_000 };
pub(crate) const PRICE: ValueKind = ValueKind::Float { min: 0.0, max: 10_000.0 };
pub(crate) const CACHE_TTL: ValueKind = ValueKind::Choice(&["5m", "1h"]);
pub(crate) const BREAKPOINTS: ValueKind = ValueKind::Choice(&["auto", "tools", "tools+system", "off"]);
pub(crate) const MIN_PREFIX: ValueKind = ValueKind::Int { min: 0, max: 1_000_000 };

/// Built from the key registry in registry order, so a specific row precedes any `*` row it overlaps.
pub static RULES: LazyLock<Vec<KeyRule>> = LazyLock::new(|| {
    Registry::shared().all().iter().map(|k| KeyRule { key: k.path, kind: k.kind.0 }).collect()
});

/// The row for a dotted key, if it has one.
pub fn rule(key: &str) -> Option<&'static KeyRule> {
    RULES.iter().find(|r| matches(r.key, key))
}

fn matches(pattern: &str, key: &str) -> bool {
    super::schema::path_matches(pattern, key)
}

/// Checks `value` for `key`, and every key below it when it is a table (or an array of
/// tables). The error is the one line to show: `<key> must be between 0 and 1`.
pub fn check(key: &str, value: &Value) -> Result<(), String> {
    check_leaf(key, value)?;
    match value {
        Value::Object(m) => {
            for (k, v) in m {
                check(&join(key, k), v)?;
            }
        }
        Value::Array(items) => {
            for item in items.iter().filter_map(Value::as_object) {
                for (k, v) in item {
                    check(&join(key, k), v)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn check_leaf(key: &str, value: &Value) -> Result<(), String> {
    if value.is_null() {
        return Ok(());
    }
    if let Some(id) = key_env_provider(key) {
        return check_key_env(id, value);
    }
    let Some(r) = rule(key) else { return Ok(()) };
    match r.kind {
        ValueKind::ModelList => match value {
            Value::String(s) if is_model(s) => Ok(()),
            Value::Array(items) if items.iter().all(|v| v.as_str().is_some_and(is_model)) => Ok(()),
            _ => Err(format!("{key} must be provider/model or a list of them")),
        },
        ValueKind::Model => match value.as_str() {
            Some(s) if is_model(s) => Ok(()),
            _ => Err(format!("{key} must be provider/model")),
        },
        ValueKind::Text => Ok(()),
        kind => match value {
            // an array: each element is checked.
            Value::Array(items) => items.iter().try_for_each(|v| scalar(key, kind, v)),
            v => scalar(key, kind, v),
        },
    }
}

fn scalar(key: &str, kind: ValueKind, v: &Value) -> Result<(), String> {
    // the field is a string, so a bare integer would not load
    if matches!(kind, ValueKind::DurationMs { .. }) && !key.ends_with("_ms") && v.is_number() {
        return Err(format!("{key} must be a duration such as 30m, 90s or 2h, not a bare number"));
    }
    let ok = match kind {
        ValueKind::Int { min, max } => v.as_i64().is_some_and(|n| (min..=max).contains(&n)),
        ValueKind::Float { min, max } => v.as_f64().is_some_and(|n| n >= min && n <= max),
        ValueKind::DurationMs { min, max } => {
            // `*_ms` keys are plain numbers; the others also take `30m`.
            let ms = if key.ends_with("_ms") { v.as_u64() } else { v.as_u64().or_else(|| v.as_str().and_then(duration_ms)) };
            ms.is_some_and(|n| (min..=max).contains(&n))
        }
        ValueKind::Choice(options) => v.as_str().is_some_and(|s| options.contains(&s)),
        ValueKind::Bool => v.is_boolean(),
        ValueKind::Model | ValueKind::ModelList | ValueKind::Text => true,
    };
    if ok {
        return Ok(());
    }
    Err(match kind {
        ValueKind::Int { min, max } => format!("{key} must be a whole number between {min} and {max}"),
        ValueKind::Float { min, max } => format!("{key} must be between {min} and {max}"),
        ValueKind::DurationMs { min, max } => format!("{key} must be between {min} and {max} ms"),
        ValueKind::Choice(options) => format!("{key} must be one of {}", options.join(", ")),
        _ => format!("{key} must be true or false"),
    })
}

/// `90s`, `30m`, `2h` or a bare number of milliseconds, as milliseconds.
pub fn duration_ms(text: &str) -> Option<u64> {
    let text = text.trim();
    let (digits, unit) = match text.char_indices().find(|(_, c)| !c.is_ascii_digit()) {
        Some((i, _)) => text.split_at(i),
        None => (text, "ms"),
    };
    let n: u64 = digits.parse().ok()?;
    let per = match unit.trim() {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        _ => return None,
    };
    n.checked_mul(per)
}

fn is_model(s: &str) -> bool {
    s.parse::<super::ModelRef>().is_ok()
}

/// `Some(<id>)` when `key` is `providers.<id>.key_env`.
fn key_env_provider(key: &str) -> Option<&str> {
    key.strip_prefix("providers.")?.strip_suffix(".key_env").filter(|id| !id.contains('.'))
}

/// `^[A-Za-z_][A-Za-z0-9_]{0,127}$`.
pub fn is_env_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && s.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn check_key_env(id: &str, value: &Value) -> Result<(), String> {
    match value.as_str() {
        Some(s) if is_env_name(s) => Ok(()),
        Some(s) => Err(key_env_message(id, s)),
        None => Err(format!("providers.{id}.key_env must name an environment variable")),
    }
}

pub(crate) fn key_env_message(id: &str, value: &str) -> String {
    format!(
        "providers.{id}.key_env does not name an environment variable ({}); store keys with teff \
         provider add {id}",
        teff_provider::keys::mask(value)
    )
}

/// Removes from a parsed file every value its rule refuses, so the default (or a lower file)
/// applies; returns `(key, message)` per removal. `prefix` is `""` or `"workflow"`.
pub(crate) fn prune(value: &mut Value, prefix: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    prune_into(value, prefix, &mut out);
    if prefix.is_empty() {
        compact_order(value, &mut out);
    }
    out
}

/// `context.compact_hard` is not below `context.compact_at`; a key the file leaves out counts as its default.
fn compact_order(value: &mut Value, out: &mut Vec<(String, String)>) {
    let Some(Value::Object(context)) = value.get_mut("context") else { return };
    let default = super::Context::default();
    let share = |key: &str, other: f64| context.get(key).and_then(Value::as_f64).unwrap_or(other);
    let at = share("compact_at", default.compact_at);
    let hard = share("compact_hard", default.compact_hard);
    if hard >= at {
        return;
    }
    let message = format!("context.compact_hard ({hard}) must not be below context.compact_at ({at})");
    for key in ["compact_at", "compact_hard"] {
        if context.shift_remove(key).is_some() {
            out.push((format!("context.{key}"), message.clone()));
        }
    }
}

fn prune_into(value: &mut Value, path: &str, out: &mut Vec<(String, String)>) {
    match value {
        Value::Object(m) => m.retain(|k, v| {
            let key = join(path, k);
            if let Err(message) = check_leaf(&key, v) {
                out.push((key, message));
                return false;
            }
            prune_into(v, &key, out);
            true
        }),
        Value::Array(items) => {
            for item in items.iter_mut().filter(|v| v.is_object()) {
                prune_into(item, path, out);
            }
        }
        _ => {}
    }
}

/// A header whose value is a credential: `authorization`, `x-api-key`, `api-key`, or a name
/// containing `token` or `key` (case-insensitive).
pub fn is_secret_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    matches!(n.as_str(), "authorization" | "x-api-key" | "api-key") || n.contains("token") || n.contains("key")
}

/// The value a leaf shows: a `key_env` that is not a variable name and a credential header are
/// masked, everything else as is.
pub(crate) fn display_value(key: &str, value: Value) -> Value {
    let secret = match key_env_provider(key) {
        Some(_) => value.as_str().is_some_and(|s| !is_env_name(s)),
        None => secret_header(key),
    };
    match value {
        Value::String(s) if secret => Value::String(teff_provider::keys::mask(&s)),
        other => other,
    }
}

/// `providers.<id>.headers.<name>` or `mcp.servers.<name>.headers.<name>` with a credential name.
fn secret_header(key: &str) -> bool {
    let segs: Vec<&str> = key.split('.').collect();
    match segs.as_slice() {
        ["providers", _, "headers", name] | ["mcp", "servers", _, "headers", name] => is_secret_header(name),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn plan_gate_rows_validate_every_plan_key_and_off() {
        for role in ["orchestrator", "implementor", "worker", "reviewer", "utility"] {
            let key = format!("plan.roles.{role}");
            assert_eq!(rule(&key).unwrap().kind, ValueKind::Bool);
            assert!(check(&key, &json!(true)).is_ok());
            assert!(check(&key, &json!("yes")).is_err());
        }
        assert_eq!(rule("plan.enforce").unwrap().kind, ValueKind::Bool);
        assert_eq!(rule("plan.steps_at").unwrap().kind, RATIO);
        assert_eq!(rule("plan.judge_wait_ms").unwrap().kind, ValueKind::Int { min:0, max:10_000 });
        assert!(check("plan.steps_at", &json!(2)).is_err());
        assert!(check("plan.judge_wait_ms", &json!(20_000)).is_err());
        assert!(check("plan.judge_wait_ms", &json!(0)).is_ok());
        assert!(rule("local.laya").is_none() && rule("plan.laya_wait_ms").is_none());
        assert!(check("local.judge", &json!("laya")).is_ok());
    }

    #[test]
    fn orchestrator_ttl_takes_durations_within_one_minute_and_one_day() {
        assert_eq!(rule("orchestrators.ttl").unwrap().kind, ORCHESTRATOR_TTL);
        assert_eq!(duration_ms("30m"), Some(1_800_000));
        assert_eq!(duration_ms("2h"), Some(7_200_000));
        assert_eq!(duration_ms("45"), Some(45));
        assert_eq!(duration_ms("m"), None);
        assert!(check("orchestrators.ttl", &json!("1m")).is_ok());
        assert!(check("orchestrators.ttl", &json!("30s")).is_err());
        assert!(check("orchestrators.ttl", &json!("25h")).is_err());
        assert!(check("orchestrators.ttl", &json!("soon")).is_err());
        let bare = check("orchestrators.ttl", &json!(1_800_000)).unwrap_err();
        assert!(bare.contains("30m"), "{bare}");
        assert!(check("hooks", &json!([{"event": "pre_tool", "run": "x", "timeout_ms": "5m"}])).is_err());
    }

    #[test]
    fn star_matches_one_segment() {
        assert_eq!(rule("workflow.roles.default").unwrap().kind, ValueKind::ModelList);
        assert!(rule("workflow.roles").is_none());
        assert!(rule("providers.a.b.base_url").is_none());
        assert_eq!(rule("providers.x.models.vendor/m.price_input").unwrap().kind, PRICE);
    }

    #[test]
    fn messages_name_the_bound() {
        assert_eq!(
            check("routing.difficulty.files", &json!(123124)).unwrap_err(),
            "routing.difficulty.files must be between 0 and 1"
        );
        assert!(check("routing.difficulty.files", &json!(0.3)).is_ok());
        assert!(check("subagents.max", &json!(2.5)).is_err());
        assert!(check("workflow.git.push", &json!("sometimes")).unwrap_err().contains("never, ask, auto"));
        assert!(check("workflow.roles.worker", &json!("openrouter/vendor/m")).is_ok());
        assert!(check("workflow.roles.worker", &json!(["nope"])).is_err());
        assert!(check("hooks", &json!([{"event": "pre_tool", "run": "x", "timeout_ms": 0}])).is_err());
        assert!(check("routing", &json!({"difficulty": {"lines": 2}})).is_err());
    }

    #[test]
    fn key_env_must_be_a_variable_name() {
        assert!(check("providers.openrouter.key_env", &json!("OPENROUTER_API_KEY")).is_ok());
        let err = check("providers.openrouter.key_env", &json!("sk-or-v1-0123456789abcdefa1b2")).unwrap_err();
        assert_eq!(
            err,
            "providers.openrouter.key_env does not name an environment variable (sk-…a1b2); store \
             keys with teff provider add openrouter"
        );
        assert!(!is_env_name("1ABC") && !is_env_name("") && !is_env_name(&"A".repeat(129)));
        assert!(is_env_name(&"A".repeat(128)));
    }

    #[test]
    fn prune_removes_only_refused_values() {
        let mut v = json!({"context": {"compact_at": 3.0, "memory_budget": 10}, "hooks": [{"timeout_ms": 0, "run": "x"}]});
        let gone = prune(&mut v, "");
        assert_eq!(gone.len(), 2, "{gone:?}");
        assert_eq!(v, json!({"context": {"memory_budget": 10}, "hooks": [{"run": "x"}]}));
    }
}
