//! `memory` keys; `unfiltered_max` lives in `config.toml` although the plan lists it under workflow.toml (D11).

use super::super::Key;
use crate::config::rules::ValueKind;

const WEIGHT: ValueKind = ValueKind::Float { min: 0.0, max: 100.0 };

pub fn rows() -> Vec<Key> {
    vec![
        Key::config("memory.unfiltered_max", ValueKind::Int { min: 0, max: 20 }, "Memories injected unfiltered when no judge answers").d_int(5),
        Key::config("memory.recall.weights.line", WEIGHT, "bm25 weight of a recall row's one-line summary").d_float(1.0),
        Key::config("memory.recall.weights.body", WEIGHT, "bm25 weight of a recall row's body").d_float(0.5),
        Key::config("memory.recall.weights.keys_path", WEIGHT, "bm25 weight of the path keys").d_float(2.0),
        Key::config("memory.recall.weights.keys_symbol", WEIGHT, "bm25 weight of the symbol keys").d_float(2.0),
        Key::config("memory.recall.weights.keys_tag", WEIGHT, "bm25 weight of the SOT tag keys").d_float(1.5),
        Key::config("memory.sources.markdown", ValueKind::Text, "Globs under the project root indexed as markdown recall sources").with_range("string[]").d_list(&["TEFF.md", "docs/**/*.md"]),
        Key::config("memory.recall.weights.keys_meta", WEIGHT, "bm25 weight of the role, run and kind keys").d_float(1.0),
        Key::config("memory.compile.idle_minutes", ValueKind::Int { min: 0, max: 1440 }, "Compile memory after this many idle minutes; 0 is off").d_int(10),
        Key::config("memory.compile.every_turns", ValueKind::Int { min: 0, max: 10000 }, "Compile memory every this many turns; 0 is off").d_int(0),
        Key::config("memory.compile.session_end", ValueKind::Bool, "Compile memory when the session ends").d_bool(true),
        Key::config("memory.compile.before_compaction", ValueKind::Bool, "Compile memory before the context is compacted").d_bool(true),
        Key::config("memory.archive.enabled", ValueKind::Bool, "Move raw memory files older than after_days into a zip").d_bool(true),
        Key::config("memory.archive.after_days", ValueKind::Int { min: 1, max: 3650 }, "Age in days after which raw memory files are archived").d_int(30),
        Key::config("memory.archive.roots", ValueKind::Text, "Globs of raw memory files to archive; empty is the library's handoff and transcript export folders").with_range("string[]").d_list(&[]),
        Key::config("memory.archive.db_rows", ValueKind::Bool, "Also archive raw turn, message and tool rows older than after_days").d_bool(false),
        Key::config("memory.archive.out", ValueKind::Text, "Folder of the archive zips; empty is <library>/archive/").d_text(""),
        Key::config("memory.archive.compiled", ValueKind::Text, "Folder of the compiled files; empty is <out>/compiled/").d_text(""),
        Key::config("memory.archive.tracked", ValueKind::Bool, "Allow archiving files git tracks clean in HEAD").d_bool(false),
        Key::config("memory.recall.floor", WEIGHT, "Lowest bm25 score a recalled note needs to count as a match").d_float(1.0),
        Key::config("memory.support_check", ValueKind::Bool, "Check an answer's claims against the notes recalled in the turn").d_bool(false),
        Key::config("memory.failures.days", ValueKind::Int { min: 1, max: 365 }, "Days a failure stays in the failures view").d_int(30),
        Key::config("memory.mode", ValueKind::Choice(&["auto", "on_request", "off"]), "Whether the model gets the memory tool: auto, on_request or off").d_text("auto"),
        Key::config("memory.sieve.pass_at", ValueKind::Float { min: 0.01, max: 0.99 }, "Lowest probability of yes at which the sieve keeps a record").d_float(0.30),
        Key::config("memory.sieve.shape", ValueKind::Choice(&["instructions", "input"]), "Where the sieve puts a record: its own field or inside the question input").d_text("instructions"),
        Key::config("memory.exhaustive_max_cards", ValueKind::Int { min: 0, max: 100000 }, "Stores of at most this many records are read whole by memory ask").d_int(1000),
        Key::config("memory.compile.at_checkpoint", ValueKind::Bool, "Write memory from the span at each checkpoint").d_bool(true),
    ]
}
