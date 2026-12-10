CREATE TABLE routing_outcomes (
  id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id), turn INTEGER NOT NULL,
  task_id TEXT NOT NULL, role TEXT NOT NULL, attempt INTEGER NOT NULL,
  difficulty REAL NOT NULL, static_difficulty REAL NOT NULL, laya_difficulty REAL,
  confidence REAL NOT NULL, outcome TEXT CHECK (outcome IN ('success','failure','aborted')),
  created_at INTEGER NOT NULL);
CREATE INDEX routing_outcomes_role ON routing_outcomes(role, difficulty);
