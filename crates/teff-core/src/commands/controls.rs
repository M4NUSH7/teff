//! The control of a setting: a toggle or a slider over its stops.

use super::settings_units;
use crate::config::rules::{self, ValueKind};
use crate::config::schema::Key;
use crate::protocol::{Control, ControlKind, ControlStop};

/// The menu key a save from a control sends.
const SAVE_KEY: &str = "enter";

// [SOT:cmd:controls] The control a key shows, from its kind, its stops and the value in use; `None` keeps the text editor.
pub fn for_key(key: &Key, value: Option<&toml::Value>) -> Option<Control> {
    match key.kind.0 {
        ValueKind::Bool => Some(of_words(ControlKind::Toggle, vec![stop("true", "on"), stop("false", "off")], key, value)),
        ValueKind::Choice(options) => {
            let kind = match options.len() {
                2 => ControlKind::Toggle,
                3..=5 => ControlKind::Slider,
                _ => return None,
            };
            Some(of_words(kind, options.iter().map(|o| stop(o, o)).collect(), key, value))
        }
        ValueKind::Int { .. } | ValueKind::Float { .. } | ValueKind::DurationMs { .. } => of_numbers(key, value),
        ValueKind::Model | ValueKind::ModelList | ValueKind::Text => None,
    }
}

/// An on and off toggle (values `true` and `false`); `key` is the menu key a save sends.
pub fn toggle(on: bool, key: &str) -> Control {
    Control {
        kind: ControlKind::Toggle,
        stops: vec![stop("true", "on"), stop("false", "off")],
        current: Some(usize::from(!on)),
        recommended: None,
        typed: false,
        key: key.into(),
    }
}

fn stop(value: &str, label: &str) -> ControlStop {
    ControlStop { value: value.into(), label: label.into() }
}

/// The word a switch or a choice value is written as.
fn word(value: &toml::Value) -> Option<String> {
    match value {
        toml::Value::Boolean(b) => Some(b.to_string()),
        toml::Value::String(s) => Some(s.clone()),
        _ => None,
    }
}

fn of_words(kind: ControlKind, stops: Vec<ControlStop>, key: &Key, value: Option<&toml::Value>) -> Control {
    let at = |v: Option<&toml::Value>| v.and_then(word).and_then(|w| stops.iter().position(|s| s.value == w));
    let (current, recommended) = (at(value), at(key.default.as_ref()));
    Control { kind, stops, current, recommended, typed: false, key: SAVE_KEY.into() }
}

fn of_numbers(key: &Key, value: Option<&toml::Value>) -> Option<Control> {
    if key.stops.is_empty() {
        return None;
    }
    let kind = key.kind.0;
    let stops: Vec<ControlStop> = key
        .stops
        .iter()
        .map(|text| {
            let label = settings_units::parse(key.path, text)
                .map(|v| settings_units::human(key.path, &v))
                .unwrap_or_else(|_| text.clone());
            stop(text, &label)
        })
        .collect();
    let at = |v: Option<&toml::Value>| {
        let wanted = quantity(kind, v?)?;
        key.stops.iter().position(|text| text_quantity(kind, text).is_some_and(|n| close(n, wanted)))
    };
    let (current, recommended) = (at(value), at(key.default.as_ref()));
    Some(Control { kind: ControlKind::Slider, stops, current, recommended, typed: false, key: SAVE_KEY.into() })
}

/// A value as a number; a duration may be text such as `30m`.
fn quantity(kind: ValueKind, value: &toml::Value) -> Option<f64> {
    match value {
        toml::Value::Integer(n) => Some(*n as f64),
        toml::Value::Float(f) => Some(*f),
        toml::Value::String(s) if matches!(kind, ValueKind::DurationMs { .. }) => rules::duration_ms(s).map(|n| n as f64),
        _ => None,
    }
}

fn text_quantity(kind: ValueKind, text: &str) -> Option<f64> {
    match kind {
        ValueKind::DurationMs { .. } => rules::duration_ms(text).map(|n| n as f64).or_else(|| text.parse().ok()),
        _ => text.parse().ok(),
    }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}
