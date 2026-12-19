//! The default `config.toml` and `workflow.json` that `teff setup` writes.

use std::path::PathBuf;

use teff_store::TeffHome;

use super::{Result, io};

/// Plan section 14 without the example provider, MCP server and hook entries.
pub const DEFAULT_CONFIG_TOML: &str = r#"# teff machine settings. A project .teff/config.toml takes the same keys and overrides these.
# Keys are never written to this file: they come from the keychain or an environment variable.

[general]
output_style = "efficient"      # or "descriptive"
screen = "full"                 # or "inline"
update_check = true
clear_on_start = true           # clear the screen before the welcome box
clear_scrollback = true         # also erase the scrollback at launch; false keeps the history
resize_settle_ms = 400          # redraw once the size is still this long; 0 = at once

[index]
enabled = true                  # code index (symbols, call graph) for the project
max_files = 20000               # a folder without git above this is not indexed; 0 = no limit
# exclude = ["docs/**"]         # extra globs to skip (added to .gitignore and .teffignore)
# languages = ["rust", "python"] # rust, typescript, tsx, javascript, python, go; empty = all
# [index.history]               # on = ["start", "commit", "merge", "checkout", "push", "idle"]; [] never reads history
# [history.reasons]             # model = "decision" or "off"; backfill = false; backfill_tokens = 20000

[subagents]
max = 3

# [providers.<id>]              # base_url, format, key_env, window, headers, models

[judge]
# mode = "auto"                 # decision layer: "auto" or "remote" (a configured source answers), "off"
# source = "auto"               # "auto", "google" or "jev"
# provider = "auto"             # "auto" or one decision provider, e.g. "openrouter"
# redact = []                   # regular expressions removed from cards before they leave
# timeout_ms = 2000             # 500-30000, one decision request
# batch_timeout_ms = 10000      # 1000-120000, one batch request
# cooldown_s = 60               # 0-3600, pause after a source fails
# concurrency = 8               # 1-32, requests of one call sent at once
# decide_per_turn = 3           # 0-20, decide calls of the model in one turn; 0 removes the tool
# context_tokens = 1500         # 200-4000, harness context block size
# unsure_low = 0.30             # 0-1, a yes/no answer at or below this P(true) is no
# unsure_high = 0.90            # 0-1, at or above this is yes; between is unsure
# cascade = true                # an unsure answer goes to the reviewer model

[context]
compact_at = 0.6                # share of the context window
compact_hard = 0.9              # share for a hard compaction, not below compact_at
memory_budget = 1500            # tokens of memory per turn
shell_output_max = 4000         # characters kept; the rest goes to blobs
stub_after_turns = 10           # 2-100, long tool results older than this are stubbed by rule

[memory]
unfiltered_max = 5              # 0-20, memories injected unfiltered when no judge answers

[plan]
enforce = true                  # a plan before the first change of each turn
steps_at = 0.12                 # rule score from which numbered steps are required
judge_wait_ms = 1500            # 0-10000, 0 selects the rule alone

[plan.roles]
orchestrator = true
implementor = true
worker = true
reviewer = false
utility = false

[permissions]                   # deny, then ask, then allow
mode = "manual"                 # manual or auto; yolo is set per project with /mode
deny  = ["shell(rm -rf *)", "shell(git push --force*)"]
ask   = ["shell(*)", "write(*)", "edit(*)"]
allow = ["read(*)", "search(*)", "shell(git status)", "shell(git diff*)"]

[routing.difficulty]
files = 0.25
lines = 0.20
importers = 0.20
new_dependency = 0.15
risk_path = 0.10
prior_failure = 0.10
risk_patterns = ["**/auth/**", "**/crypto/**", "**/migrations/**", "**/*.env*"]
"#;

/// Plan section 6 with empty role lists (ADR 0001). `checks` and `mcp` are per project and
/// start empty.
pub const DEFAULT_WORKFLOW_JSON: &str = r#"{
  "version": 1,
  "roles": {
    "orchestrator": [],
    "implementor": [],
    "worker": [],
    "reviewer": [],
    "utility": [],
    "default": []
  },
  "effort": { "orchestrator": "high", "implementor": "medium", "worker": "low", "reviewer": "high", "utility": "low" },
  "output": {
    "narration": "strip",
    "narration_chars": 600,
    "max_output": { "orchestrator": 8192, "implementor": 0, "worker": 8192, "reviewer": 4096, "utility": 1024 },
    "continue_max": 3
  },
  "routing": { "worker_min_confidence": 0.85, "worker_max_difficulty": 0.5 },
  "gate": { "pass": 0.85, "fill": 0.75, "max_fill_rounds": 2, "max_replans": 2, "on_missing_plan": "direct" },
  "review": {
    "when": "per_task",
    "independent_model": true,
    "diff_check": "warn",
    "diff_ignore": ["**/*.lock", "**/package-lock.json", "**/pnpm-lock.yaml", "**/go.sum", "**/target/**"]
  },
  "checks": { "test_at_end": "affected" },
  "git": {
    "enabled": true,
    "base": "main",
    "branch": { "feature": "feat/{slug}", "fix": "fix/{slug}", "refactor": "refactor/{slug}" },
    "on_base": ["docs", "chore"],
    "commit": "per_task",
    "push": "ask",
    "protect": ["main"],
    "dirty_tree": "ask",
    "push_kinds": { "unit": false, "base": false, "integ": false, "main": true, "tags": true },
    "kinds": { "unit": ["feat/*", "fix/*", "refactor/*", "docs/*", "chore/*", "u/*"], "base": ["wave/*"], "integ": ["integ/*"] },
    "prune": { "unit": "after_wave_merge", "base": "after_main_merge", "integ": "after_main_merge" },
    "protect_default": false
  },
  "agents": {
    "message_timeout_s": 120,
    "max_messages_per_agent": 12,
    "max_deviations_per_agent": 6,
    "deviation_judge": true,
    "deviation_auto_allow": "remote",
    "audit": true,
    "digest_max": 5
  },
  "budget": { "session_usd": 5.0, "unpriced": "warn" },
  "mcp": {}
}
"#;

/// Writes the default files that are missing and returns the paths written.
pub fn write_defaults(home: &TeffHome) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(home.root()).map_err(io("create", home.root()))?;
    let mut written = Vec::new();
    for (path, text) in [
        (home.config_toml(), DEFAULT_CONFIG_TOML),
        (home.workflow_json(), DEFAULT_WORKFLOW_JSON),
    ] {
        if path.exists() {
            continue;
        }
        std::fs::write(&path, text).map_err(io("write", &path))?;
        written.push(path);
    }
    Ok(written)
}
