//! `local` keys of `config.toml`: the typed judge.

use super::super::{Key, Strict};
use crate::config::rules::ValueKind;

pub fn rows() -> Vec<Key> {
    vec![
        // "laya" stays an accepted value: it is read as auto with a warning (D1).
        Key::config("local.judge", ValueKind::Choice(&["auto", "remote", "laya", "off"]), "Typed judge: auto or remote (both need judge_remote_ok), off; laya is a deprecated alias of auto").d_text("auto").locked(Strict::Order(&["remote", "auto|laya", "off"])),
        Key::config("local.judge_remote_ok", ValueKind::Bool, "True lets cards leave this machine for the judge model in roles.judge").d_bool(false).locked(Strict::Bool(false)),
        Key::config("local.judge_redact", ValueKind::Text, "Regular expressions removed from cards before they leave").with_range("string[]").d_list(&[]),
        Key::config("local.judge_timeout_ms", ValueKind::Int { min: 500, max: 30_000 }, "Milliseconds a judge answer may take").d_int(4000),
        Key::config("local.judge_cooldown_s", ValueKind::Int { min: 0, max: 3600 }, "Seconds of pause after a remote failure").d_int(60),
        Key::config("local.judge_context_tokens", ValueKind::Int { min: 200, max: 4000 }, "Size of the harness context block").d_int(1500),
        Key::config("local.judge_unsure_low", ValueKind::Float { min: 0.0, max: 1.0 }, "A yes/no answer with P(true) at or below this is no").d_float(0.30),
        Key::config("local.judge_unsure_high", ValueKind::Float { min: 0.0, max: 1.0 }, "A yes/no answer with P(true) at or above this is yes").d_float(0.90),
        Key::config("local.judge_cascade", ValueKind::Bool, "An unsure judge answer goes to the reviewer model for that question").d_bool(true),
        Key::config("local.judge_source", ValueKind::Choice(&["auto", "openrouter", "vercel", "typesafe"]), "Which provider serves typed decisions; auto probes in that order").d_text("auto"),
    ]
}
