//! The old config names (`[local]`, the old judge value and `[agents.name]` tables): how a load refuses them and how a file is rewritten.

use std::path::Path;

use super::ConfigError;
use super::removed::Rewrite;

/// One old name: where it was, what replaces it (if anything) and the text a refusal gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Renamed {
    /// The key as the file knew it; a `*` segment is one name. `config.toml` keys have no prefix, `workflow.toml` keys start `workflow.`.
    pub key: &'static str,
    /// The old value that selects this entry; `None` when any value does.
    pub value: Option<&'static str>,
    /// The key that replaces it; `None` when nothing does.
    pub to: Option<&'static str>,
    /// What the refusal says between `was removed;` and `run teff config upgrade`.
    pub text: &'static str,
}

// [SOT:config:renamed-names] `TABLE`, `check`, `rewrite`: the old config names and what refuses or rewrites them.
pub const TABLE: &[Renamed] = &[
    Renamed { key: "local.judge", value: Some("laya"), to: Some("judge.mode"), text: "use judge.mode; the old value is now auto" },
    Renamed { key: "local.judge", value: None, to: Some("judge.mode"), text: "use judge.mode" },
    Renamed { key: "local.judge_remote_ok", value: None, to: None, text: "consent not carried over: answer the question again" },
    Renamed { key: "local.judge_redact", value: None, to: Some("judge.redact"), text: "use judge.redact" },
    Renamed { key: "local.judge_timeout_ms", value: None, to: Some("judge.timeout_ms"), text: "use judge.timeout_ms" },
    Renamed { key: "local.judge_cooldown_s", value: None, to: Some("judge.cooldown_s"), text: "use judge.cooldown_s" },
    Renamed { key: "local.judge_context_tokens", value: None, to: Some("judge.context_tokens"), text: "use judge.context_tokens" },
    Renamed { key: "local.judge_unsure_low", value: None, to: Some("judge.unsure_low"), text: "use judge.unsure_low" },
    Renamed { key: "local.judge_unsure_high", value: None, to: Some("judge.unsure_high"), text: "use judge.unsure_high" },
    Renamed { key: "local.judge_cascade", value: None, to: Some("judge.cascade"), text: "use judge.cascade" },
    Renamed { key: "local.judge_source", value: None, to: Some("judge.jev_gateway"), text: "use judge.jev_gateway" },
    Renamed { key: "workflow.agents.*", value: None, to: None, text: "agents live in agent files; run teff agents migrate" },
];

/// Refuses the first old name in `text` with its position; accepts every text until 49-01f fills it.
pub fn check(file: &Path, text: &str) -> Result<(), ConfigError> {
    // 49-01f writes the body; a neutral check keeps every config test green until then.
    let _ = (file, text);
    Ok(())
}

/// Moves the old names of one file pair to their replacements; the `Rewrite` type is the one `removed` returns.
pub fn rewrite(workflow: &str, config: &str) -> Result<Rewrite, String> {
    let _ = (workflow, config);
    unimplemented!()
}
