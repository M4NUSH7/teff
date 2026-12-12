//! Counters and quantities in the units a person reads: `1.5 s`, `$5.00`, `65%`; the files keep the raw numbers.

use serde_json::Value;

// [SOT:settings:units] `human` shows a stored value in its unit; `parse` takes that text or the raw form back.
pub fn human(_key: &str, _value: &Value) -> String {
    unimplemented!("46-03a: settings_units::human")
}

/// The stored value of `text` for `key`: what `human` prints or the raw form; out of bound is an `Err` with the bound label.
pub fn parse(_key: &str, _text: &str) -> Result<Value, String> {
    unimplemented!("46-03a: settings_units::parse")
}
