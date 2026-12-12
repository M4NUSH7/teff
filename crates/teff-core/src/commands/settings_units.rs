//! Counters and quantities in the units a person reads: `1.5 s`, `$5.00`, `65%`; the files keep the raw numbers.

use serde_json::{Value, json};

use crate::config::rules::{self, ValueKind};

// [SOT:settings:units] `human` shows a stored value in its unit; `parse` takes that text or the raw form back.
pub fn human(key: &str, value: &Value) -> String {
    match rules::rule(key).map(|r| r.kind) {
        Some(ValueKind::DurationMs { .. }) if key.ends_with("_ms") => match value.as_u64() {
            Some(ms) => duration_text(ms),
            None => plain(value),
        },
        Some(kind) if is_ratio(kind) => match value.as_f64() {
            Some(n) if whole_percent(n) => format!("{}%", (n * 100.0).round()),
            _ => plain(value),
        },
        _ if key.ends_with("_usd") => match value.as_f64() {
            Some(n) if shows_cents(n) => format!("${n:.2}"),
            _ => plain(value),
        },
        _ => plain(value),
    }
}

/// The stored value of `text` for `key`: what `human` prints or the raw form; out of bound is an `Err` with the bound label.
pub fn parse(key: &str, text: &str) -> Result<Value, String> {
    let text = text.trim();
    let kind = rules::rule(key).map(|r| r.kind);
    match kind {
        Some(kind @ ValueKind::DurationMs { min, max }) if key.ends_with("_ms") => {
            let ms = parse_ms(text).ok_or_else(|| not_a_number(key))?;
            if !(min..=max).contains(&ms) {
                return Err(bound_error(key, kind));
            }
            Ok(json!(ms))
        }
        Some(kind @ ValueKind::Float { min, max }) if is_ratio(kind) => {
            let n = parse_percent(text).ok_or_else(|| not_a_number(key))?;
            if !(min..=max).contains(&n) {
                return Err(bound_error(key, kind));
            }
            Ok(json!(n))
        }
        _ if key.ends_with("_usd") => {
            let n = parse_money(text).ok_or_else(|| not_a_number(key))?;
            if let Some(kind @ ValueKind::Float { min, max }) = kind
                && !(min..=max).contains(&n)
            {
                return Err(bound_error(key, kind));
            }
            Ok(json!(n))
        }
        _ => Ok(serde_json::from_str::<Value>(text).unwrap_or_else(|_| Value::String(text.into()))),
    }
}

/// A ratio: a float from 0 to 1.
fn is_ratio(kind: ValueKind) -> bool {
    matches!(kind, ValueKind::Float { min, max } if min == 0.0 && max == 1.0)
}

/// Whether `n` printed with two decimals reads back as the same number.
fn shows_cents(n: f64) -> bool {
    ((n * 100.0).round() / 100.0 - n).abs() < 1e-9
}

/// Whether `n` is a whole percent, so `65%` reads back as the same number.
fn whole_percent(n: f64) -> bool {
    let percent = n * 100.0;
    (percent - percent.round()).abs() < 1e-9
}

/// The largest unit that divides `ms` exactly, else seconds with one decimal, else milliseconds.
fn duration_text(ms: u64) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else if ms.is_multiple_of(60_000) {
        format!("{} min", ms / 60_000)
    } else if ms.is_multiple_of(1000) {
        format!("{} s", ms / 1000)
    } else if ms.is_multiple_of(100) {
        format!("{:.1} s", ms as f64 / 1000.0)
    } else {
        format!("{ms} ms")
    }
}

/// Digits alone as milliseconds; else a number then `ms`, `s` or `min`.
fn parse_ms(text: &str) -> Option<u64> {
    let Some(i) = text.find(|c: char| !(c.is_ascii_digit() || c == '.')) else {
        return text.parse().ok();
    };
    let (number, unit) = text.split_at(i);
    let n: f64 = number.parse().ok()?;
    let factor = match unit.trim() {
        "ms" => 1.0,
        "s" => 1000.0,
        "min" => 60_000.0,
        _ => return None,
    };
    Some((n * factor).round() as u64)
}

/// A number then `%` is a ratio; a bare number is itself.
fn parse_percent(text: &str) -> Option<f64> {
    match text.strip_suffix('%') {
        Some(number) => number.trim().parse::<f64>().ok().map(|n| n / 100.0),
        None => text.parse().ok(),
    }
}

/// An optional leading `$` then a number.
fn parse_money(text: &str) -> Option<f64> {
    text.strip_prefix('$').unwrap_or(text).trim().parse().ok()
}

fn not_a_number(key: &str) -> String {
    format!("{key} must be a number")
}

fn bound_error(key: &str, kind: ValueKind) -> String {
    format!("{key} must be within {}", kind.label().unwrap_or_default())
}

/// The cell text the settings view falls back to: strings bare, everything else JSON.
fn plain(v: &Value) -> String {
    match v {
        Value::Null => "unset".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}