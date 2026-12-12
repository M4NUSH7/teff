//! `workflow.kernel` keys: the run kernel.

use super::super::Key;
use crate::config::rules::{RATIO, ValueKind};

pub fn rows() -> Vec<Key> {
    vec![
        Key::workflow("workflow.kernel.enabled", ValueKind::Bool, "Run requests through the kernel: size, plan file, check, verify, checkpoint").d_bool(false),
        Key::workflow("workflow.kernel.plan_at", RATIO, "P(needs a plan) from which a request is sized Large and planned into a file").d_float(0.65),
        Key::workflow("workflow.kernel.check_rounds", ValueKind::Int { min: 1, max: 20 }, "Most check rounds of a milestone before the run pauses").d_int(3),
        Key::workflow("workflow.kernel.verify_rounds", ValueKind::Int { min: 1, max: 20 }, "Most verify rounds of a milestone before the run pauses").d_int(3),
        Key::workflow("workflow.kernel.loop_repeat", ValueKind::Int { min: 2, max: 20 }, "The same tool call this many times in a row counts as a loop").d_int(3),
        Key::workflow("workflow.kernel.loop_idle_turns", ValueKind::Int { min: 2, max: 50 }, "Turns without a write or a new result before the run is steered").d_int(4),
        Key::workflow("workflow.kernel.window_assumed", ValueKind::Int { min: 1000, max: 10_000_000 }, "Context window in tokens assumed for a model whose catalogue entry has none").d_int(64_000),
        Key::workflow("workflow.kernel.keepalive", ValueKind::Bool, "Ping a short prompt cache while the run waits so it does not expire").d_bool(true),
        Key::workflow("workflow.kernel.keepalive_max", ValueKind::Int { min: 0, max: 100 }, "Most keepalive pings in one wait").d_int(6),
        Key::workflow("workflow.kernel.idle_compact", ValueKind::Bool, "Compact the history while idle, just before the cache expires").d_bool(true),
        Key::workflow("workflow.kernel.idle_min_use", RATIO, "Share of the window in use from which idle compaction runs").d_float(0.30),
        Key::workflow("workflow.kernel.parallel_reads", ValueKind::Int { min: 1, max: 64 }, "Most read-only tool calls run at once").d_int(8),
        Key::workflow("workflow.kernel.evidence_blob_kib", ValueKind::Int { min: 1, max: 4096 }, "KiB of the end of a command's output kept in an evidence row").d_int(64),
        Key::workflow("workflow.kernel.escalate", ValueKind::Choice(&["on", "off"]), "Climb the escalation ladder when a milestone keeps failing: more effort, a consult, a model switch, a pause").d_text("on"),
    ]
}
