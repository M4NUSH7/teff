//! `providers` keys of `config.toml`; a key is never stored here, only the name of its variable.

use super::super::Key;
use crate::config::rules::{PRICE, ValueKind};

pub fn rows() -> Vec<Key> {
    vec![
        Key::config("providers.*.base_url", ValueKind::Text, "Endpoint of a custom provider").hidden(),
        Key::config("providers.*.format", ValueKind::Choice(&["chat_completions", "responses", "messages", "gemini", "decisions"]), "Wire format of a custom provider").hidden(),
        Key::config("providers.*.key_env", ValueKind::Text, "Name of the environment variable that holds the key"),
        Key::config("providers.*.window", ValueKind::Text, "Plan window used when no reset header arrives"),
        Key::config("providers.*.rpm", ValueKind::Int { min: 1, max: 10_000 }, "Requests per minute; unset disables pacing"),
        Key::config("providers.*.key_failover", ValueKind::Bool, "Switch to the next stored key of this provider when the active one is rate limited").d_bool(false),
        Key::config("providers.*.decisions_path", ValueKind::Text, "Path of the decisions endpoint for the typed judge"),
        Key::config("providers.*.headers.*", ValueKind::Text, "Extra request header; a credential header is masked when shown"),
        Key::config("providers.*.models.*.price_input", PRICE, "Price per million input tokens"),
        Key::config("providers.*.models.*.image_input", ValueKind::Bool, "The model accepts images"),
        Key::config("providers.*.models.*.price_output", PRICE, "Price per million output tokens"),
        Key::config("providers.*.models.*.price_cache_read", PRICE, "Price per million cached input tokens read"),
        Key::config("providers.*.models.*.price_cache_write", PRICE, "Price per million input tokens written to the cache"),
        Key::config("providers.*.models.*.context_window", ValueKind::Int { min: 1, max: 100_000_000 }, "Context window in tokens"),
    ]
}
