//! The control of a setting: a toggle or a slider over its stops.

use crate::config::schema::Key;
use crate::protocol::{Control, ControlKind, ControlStop};

// [SOT:cmd:controls] The control a key shows, from its kind, its stops and the value in use; `None` keeps the text editor.
pub fn for_key(_key: &Key, _value: Option<&toml::Value>) -> Option<Control> {
    None
}

/// An on and off toggle (values `true` and `false`); `key` is the menu key a save sends.
pub fn toggle(on: bool, key: &str) -> Control {
    let stop = |value: &str, label: &str| ControlStop { value: value.into(), label: label.into() };
    Control {
        kind: ControlKind::Toggle,
        stops: vec![stop("true", "on"), stop("false", "off")],
        current: Some(usize::from(!on)),
        recommended: None,
        typed: false,
        key: key.into(),
    }
}
