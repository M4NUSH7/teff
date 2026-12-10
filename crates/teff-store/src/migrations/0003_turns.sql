-- 0003_turns: per-turn facts written mechanically off the event stream, and the three-field
-- summaries the turn compiler writes. Times are Unix milliseconds.

CREATE TABLE turn_facts (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('tool', 'model', 'hook', 'turn')),
  tool TEXT,
  call_id TEXT,
  paths TEXT NOT NULL DEFAULT '[]',
  exit_code INTEGER,
  error TEXT,
  tokens_in INTEGER,
  tokens_out INTEGER,
  bytes_before INTEGER,
  bytes_after INTEGER,
  compression TEXT,
  detail TEXT,
  created_at INTEGER NOT NULL,
  UNIQUE (session_id, turn, seq)
);

CREATE TABLE turn_summaries (
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('INFO', 'SUCCESS', 'FAILURE', 'PARTIAL')),
  summary TEXT NOT NULL CHECK (length(summary) <= 200),
  sot_tags TEXT NOT NULL DEFAULT '[]',
  model TEXT,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (session_id, turn)
);

CREATE INDEX turn_facts_session ON turn_facts(session_id, turn);
