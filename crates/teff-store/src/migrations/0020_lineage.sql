-- 0020_lineage: commits made by the harness and the ids that tie usage, runs and routing together (S1).
-- [SOT:lineage:commits] commits table and lineage columns
CREATE TABLE commits (
  sha TEXT PRIMARY KEY, parent_sha TEXT, branch TEXT, session_id TEXT REFERENCES sessions(id),
  turn INTEGER, run_id TEXT, decision_id TEXT, paths TEXT NOT NULL DEFAULT '', subject TEXT NOT NULL,
  made_by_teff INTEGER NOT NULL DEFAULT 1, at INTEGER NOT NULL);
CREATE INDEX commits_session ON commits(session_id);
CREATE INDEX commits_paths ON commits(paths);
ALTER TABLE usage_log ADD COLUMN response_id TEXT;
ALTER TABLE usage_log ADD COLUMN cache_write_known INTEGER NOT NULL DEFAULT 1;
ALTER TABLE subagent_runs ADD COLUMN tool_call_id TEXT;
ALTER TABLE subagent_runs ADD COLUMN inputs_hash TEXT;
ALTER TABLE subagent_runs ADD COLUMN attempt INTEGER NOT NULL DEFAULT 1;
ALTER TABLE routing_outcomes ADD COLUMN model TEXT;
ALTER TABLE routing_outcomes ADD COLUMN tokens INTEGER;
ALTER TABLE routing_outcomes ADD COLUMN cost_usd REAL;
