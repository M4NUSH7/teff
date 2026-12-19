-- Subagent runs: one row per spawned agent. The transcript lives in the agent's own sessions row.
CREATE TABLE subagent_runs (
  agent_id TEXT NOT NULL, session_id TEXT NOT NULL REFERENCES sessions(id),
  parent_session TEXT NOT NULL REFERENCES sessions(id), turn INTEGER NOT NULL, role TEXT NOT NULL,
  task_id TEXT, brief TEXT NOT NULL, brief_sha TEXT, brief_tokens INTEGER NOT NULL, ret TEXT, ret_tokens INTEGER,
  ok INTEGER, verified INTEGER, queued_ms INTEGER, started_at INTEGER, ended_at INTEGER,
  PRIMARY KEY (parent_session, agent_id));
