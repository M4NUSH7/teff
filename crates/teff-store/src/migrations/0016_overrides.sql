-- 0016_overrides: audit of user-only policy overrides (ADR 0013). Times are Unix milliseconds.
CREATE TABLE overrides (
  id TEXT PRIMARY KEY, session_id TEXT, rule TEXT NOT NULL, action_hash TEXT NOT NULL, action TEXT NOT NULL,
  path TEXT NOT NULL CHECK (path IN ('A','B','command')), user_text TEXT,
  judge_answer TEXT CHECK (judge_answer IS NULL OR judge_answer IN ('yes','no','unknown','skipped')),
  outcome TEXT NOT NULL CHECK (outcome IN ('granted','asked','refused','used','expired')),
  created_at INTEGER NOT NULL, expires_at INTEGER, used_at INTEGER);
CREATE INDEX overrides_session ON overrides(session_id, created_at);
