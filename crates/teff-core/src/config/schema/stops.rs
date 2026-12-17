//! The recommended stops of number and duration keys, set once on the registry rows.

use super::Key;
use crate::config::rules::{self, ValueKind};

/// Hand lists for the keys whose default has no even spread; each holds the default, if there is one, and stays in range.
const HAND: &[(&str, &[&str])] = &[
    ("subagents.max", &["1", "2", "3", "5", "8"]),
    ("workflow.budget.session_usd", &["1", "5", "10", "25", "50"]),
    ("general.resize_settle_ms", &["0", "150", "400", "1000"]),
    ("cache.ttl", &["5m", "1h"]),
];

// [SOT:cfg:stops] Sets `Key.stops` of each number or duration key by one rule, with hand lists for a few.
pub fn apply_stops(keys: Vec<Key>) -> Vec<Key> {
    keys.into_iter()
        .map(|mut key| {
            key.stops = stops_of(&key);
            key
        })
        .collect()
}

fn stops_of(key: &Key) -> Vec<String> {
    if key.path.contains('*') || key.template {
        return Vec::new();
    }
    if let Some((_, list)) = HAND.iter().find(|(path, _)| *path == key.path) {
        return list.iter().map(|s| (*s).to_string()).collect();
    }
    by_rule(key)
}

/// The default as a number; a duration default may be text such as `30m`.
fn default_number(key: &Key) -> Option<f64> {
    match key.default.as_ref()? {
        toml::Value::Integer(n) => Some(*n as f64),
        toml::Value::Float(f) => Some(*f),
        toml::Value::String(s) if matches!(key.kind.0, ValueKind::DurationMs { .. }) => rules::duration_ms(s).map(|n| n as f64),
        _ => None,
    }
}

fn by_rule(key: &Key) -> Vec<String> {
    let (min, max, whole, duration) = match key.kind.0 {
        ValueKind::Int { min, max } => (min as f64, max as f64, true, false),
        ValueKind::Float { min, max } => (min, max, false, false),
        ValueKind::DurationMs { min, max } => (min as f64, max as f64, true, true),
        _ => return Vec::new(),
    };
    let Some(d) = default_number(key) else { return Vec::new() };
    let ratio = !whole && min >= 0.0 && max <= 1.0;
    let fix = |x: f64| if whole { sig2(x).round() } else { sig2(x) };
    let mut stops: Vec<f64> = if d == 0.0 {
        zero_stops(max - min).into_iter().map(|x| if x == 0.0 { x } else { fix(x) }).collect()
    } else if ratio {
        [-0.2, -0.1, 0.0, 0.1, 0.2].iter().map(|step| if *step == 0.0 { d } else { sig2(d + step) }).collect()
    } else {
        [0.25, 0.5, 1.0, 2.0, 4.0].iter().map(|factor| if *factor == 1.0 { d } else { fix(d * factor) }).collect()
    };
    stops.retain(|x| (min..=max).contains(x));
    stops.sort_by(f64::total_cmp);
    stops.dedup_by(|a, b| same(*a, *b));
    if stops.len() < 3 || !stops.iter().any(|x| same(*x, d)) {
        return Vec::new();
    }
    let plain_ms = key.path.ends_with("_ms");
    stops.into_iter().map(|x| text(x, whole, duration && !plain_ms)).collect()
}

/// `0` and the first three of 1, 2, 5, 10 times the smallest power of ten that is at least range/1000.
fn zero_stops(range: f64) -> Vec<f64> {
    if range <= 0.0 {
        return vec![0.0];
    }
    let unit = 10f64.powi(((range / 1000.0).log10() - 1e-9).ceil() as i32);
    vec![0.0, unit, 2.0 * unit, 5.0 * unit]
}

/// `x` to 2 significant digits, read back from its decimal text so 0.45 stays 0.45.
fn sig2(x: f64) -> f64 {
    if x == 0.0 {
        return 0.0;
    }
    format!("{x:.1e}").parse().unwrap_or(x)
}

fn same(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

/// The text `config::set` accepts: a plain number, or a duration such as `30m` for a duration key that is not in milliseconds.
fn text(x: f64, whole: bool, spelled: bool) -> String {
    if spelled {
        return duration_text(x as u64);
    }
    if whole { format!("{}", x as i64) } else { format!("{x}") }
}

/// `1h`, `36m`, `90s`: the largest unit that divides `ms`.
pub(crate) fn duration_text(ms: u64) -> String {
    if ms > 0 && ms.is_multiple_of(3_600_000) {
        format!("{}h", ms / 3_600_000)
    } else if ms > 0 && ms.is_multiple_of(60_000) {
        format!("{}m", ms / 60_000)
    } else if ms > 0 && ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else {
        format!("{ms}ms")
    }
}
