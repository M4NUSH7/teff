-- 0017_agent_messages: the typed channel between subagents and the orchestrator (ADR 0015). Times are Unix milliseconds.
CREATE TABLE agent_messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  from_agent TEXT NOT NULL, to_agent TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('question','deviation','progress','needs_override','redirect','stop')),
  task_id TEXT, subject TEXT NOT NULL, body TEXT NOT NULL DEFAULT '', detail TEXT,
  blocking INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open','answered','expired','cancelled')),
  decision TEXT CHECK (decision IS NULL OR decision IN ('answer','approve','deny','adjust')),
  answer TEXT, decided_by TEXT CHECK (decided_by IS NULL OR decided_by IN ('judge','orchestrator','user','default')),
  default_applied INTEGER NOT NULL DEFAULT 0,
  created_ms INTEGER NOT NULL, due_ms INTEGER, answered_ms INTEGER);
CREATE INDEX agent_messages_open ON agent_messages(session_id, status);
ALTER TABLE subagent_runs ADD COLUMN contract TEXT;
ALTER TABLE subagent_runs ADD COLUMN audit TEXT;
