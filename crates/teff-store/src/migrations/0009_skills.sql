CREATE TABLE skill_invocations (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  skill TEXT NOT NULL,
  hash TEXT NOT NULL,
  how TEXT NOT NULL CHECK (how IN ('auto','model','user')),
  outcome TEXT,
  created_at INTEGER NOT NULL
);
CREATE INDEX skill_invocations_skill ON skill_invocations(skill);
