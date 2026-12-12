//! `judge` keys of `config.toml`: the decision layer and its sources.

use super::super::{Key, Strict};
use crate::config::rules::ValueKind;

pub fn rows() -> Vec<Key> {
    vec![
        Key::config("judge.mode", ValueKind::Choice(&["auto", "remote", "off"]), "Decision layer: auto or remote (both need consent for a source), off").d_text("auto").locked(Strict::Order(&["remote", "auto", "off"])),
        Key::config("judge.source", ValueKind::Choice(&["auto", "google", "jev"]), "Which source answers: auto picks per use, or google, or jev").d_text("auto"),
        Key::config("judge.jev_gateway", ValueKind::Choice(&["auto", "openrouter", "vercel", "typesafe"]), "Which gateway serves Jev; auto probes in that order").d_text("auto"),
        Key::config("judge.consent.google", ValueKind::Bool, "True lets cards leave this machine for Gemini Decision").d_bool(false).locked(Strict::Bool(false)).trusted(),
        Key::config("judge.consent.jev", ValueKind::Bool, "True lets cards leave this machine for Jev").d_bool(false).locked(Strict::Bool(false)).trusted(),
        Key::config("judge.redact", ValueKind::Text, "Regular expressions removed from cards before they leave").with_range("string[]").d_list(&[]),
        Key::config("judge.timeout_ms", ValueKind::Int { min: 500, max: 30_000 }, "Milliseconds one decision request may take").d_int(2000),
        Key::config("judge.batch_timeout_ms", ValueKind::Int { min: 1000, max: 120_000 }, "Milliseconds one batch request may take").d_int(10_000),
        Key::config("judge.cooldown_s", ValueKind::Int { min: 0, max: 3600 }, "Seconds of pause after a source fails").d_int(60),
        Key::config("judge.concurrency", ValueKind::Int { min: 1, max: 32 }, "Requests of one call sent at once").d_int(8),
        Key::config("judge.context_tokens", ValueKind::Int { min: 200, max: 4000 }, "Size of the harness context block").d_int(1500),
        Key::config("judge.unsure_low", ValueKind::Float { min: 0.0, max: 1.0 }, "A yes/no answer with P(true) at or below this is no").d_float(0.30),
        Key::config("judge.unsure_high", ValueKind::Float { min: 0.0, max: 1.0 }, "A yes/no answer with P(true) at or above this is yes").d_float(0.90),
        Key::config("judge.google.unsure_low", ValueKind::Float { min: 0.0, max: 1.0 }, "The no bound for Gemini Decision answers; unset uses judge.unsure_low"),
        Key::config("judge.google.unsure_high", ValueKind::Float { min: 0.0, max: 1.0 }, "The yes bound for Gemini Decision answers; unset uses judge.unsure_high"),
        Key::config("judge.jev.unsure_low", ValueKind::Float { min: 0.0, max: 1.0 }, "The no bound for Jev answers; unset uses judge.unsure_low"),
        Key::config("judge.jev.unsure_high", ValueKind::Float { min: 0.0, max: 1.0 }, "The yes bound for Jev answers; unset uses judge.unsure_high"),
        Key::config("judge.cascade", ValueKind::Bool, "An unsure judge answer goes to the reviewer model for that question").d_bool(true),
    ]
}
