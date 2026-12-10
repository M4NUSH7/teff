-- 0018_turn_state: what the harness believed when each orchestrator turn started (ADR 0017). Times are Unix milliseconds.
CREATE TABLE turn_state (
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  created_ms INTEGER NOT NULL,
  role TEXT NOT NULL,
  mode TEXT NOT NULL,
  model TEXT,
  effort TEXT,
  output_style TEXT NOT NULL,
  plan_enforce INTEGER NOT NULL,
  git_push TEXT,
  branch TEXT,
  context_used REAL,
  prefix_sha TEXT NOT NULL,
  tools_sha TEXT NOT NULL,
  prefix_tokens INTEGER NOT NULL,
  settings_sha TEXT NOT NULL,
  PRIMARY KEY (session_id, turn));
