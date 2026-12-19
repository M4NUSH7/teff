-- 0001_core: the core tables of a project's teff.db. Later deliverables add their own file.
-- Times are Unix milliseconds. Ids are text (new_id: UUID v7, 32 hex characters).
--
-- The FTS tables use external content keyed on the implicit rowid. VACUUM may renumber
-- implicit rowids, so any VACUUM must be followed by
-- INSERT INTO messages_fts(messages_fts) VALUES('rebuild') (and the same for decisions_fts).

CREATE TABLE sessions (
  id TEXT PRIMARY KEY,
  parent_id TEXT REFERENCES sessions(id),
  role TEXT NOT NULL,
  agent_name TEXT,
  provider TEXT,
  model TEXT,
  title TEXT,
  mode TEXT NOT NULL,
  output_style TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  ended_at INTEGER
);
CREATE INDEX sessions_created_at ON sessions(created_at);

CREATE TABLE messages (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  role TEXT NOT NULL CHECK (role IN ('system', 'user', 'assistant', 'tool')),
  content TEXT,
  blocks TEXT,
  tokens INTEGER,
  created_at INTEGER NOT NULL,
  origin TEXT NOT NULL DEFAULT 'user' CHECK (origin IN ('user', 'harness')),
  UNIQUE (session_id, turn, seq)
);
CREATE INDEX messages_session_turn_seq ON messages(session_id, turn, seq);

CREATE VIRTUAL TABLE messages_fts USING fts5(content, content='messages', content_rowid='rowid');
CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts(rowid, content) VALUES (new.rowid, new.content);
END;
CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
END;
CREATE TRIGGER messages_fts_au AFTER UPDATE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
  INSERT INTO messages_fts(rowid, content) VALUES (new.rowid, new.content);
END;

CREATE TABLE blobs (
  sha256 TEXT PRIMARY KEY,
  bytes INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);

CREATE TABLE tool_calls (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  message_id TEXT REFERENCES messages(id),
  turn INTEGER NOT NULL,
  tool TEXT NOT NULL,
  server TEXT,
  input TEXT NOT NULL,
  output TEXT,
  blob TEXT REFERENCES blobs(sha256),
  status TEXT NOT NULL,
  approval TEXT CHECK (approval IS NULL OR approval IN ('allow_once', 'allow_always', 'deny', 'rule', 'mode')),
  exit_code INTEGER,
  duration_ms INTEGER,
  created_at INTEGER NOT NULL
);
CREATE INDEX tool_calls_session_turn ON tool_calls(session_id, turn);

CREATE TABLE usage_log (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  provider TEXT NOT NULL,
  model_requested TEXT NOT NULL,
  model_served TEXT,
  input INTEGER NOT NULL DEFAULT 0,
  output INTEGER NOT NULL DEFAULT 0,
  cache_read INTEGER NOT NULL DEFAULT 0,
  cache_write INTEGER NOT NULL DEFAULT 0,
  reasoning INTEGER NOT NULL DEFAULT 0,
  cost_usd REAL,
  latency_ms INTEGER,
  created_at INTEGER NOT NULL
);
CREATE INDEX usage_log_session ON usage_log(session_id);

CREATE TABLE errors (
  id TEXT PRIMARY KEY,
  session_id TEXT REFERENCES sessions(id),
  kind TEXT NOT NULL CHECK (kind IN ('provider', 'tool', 'hook', 'store', 'internal')),
  code TEXT,
  message TEXT NOT NULL,
  context TEXT,
  created_at INTEGER NOT NULL
);

CREATE TABLE decisions (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  input TEXT NOT NULL,
  understanding TEXT CHECK (understanding IS NULL OR length(understanding) <= 200),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX decisions_session_turn ON decisions(session_id, turn);

CREATE VIRTUAL TABLE decisions_fts USING fts5(input, understanding, content='decisions', content_rowid='rowid');
CREATE TRIGGER decisions_fts_ai AFTER INSERT ON decisions BEGIN
  INSERT INTO decisions_fts(rowid, input, understanding) VALUES (new.rowid, new.input, new.understanding);
END;
CREATE TRIGGER decisions_fts_ad AFTER DELETE ON decisions BEGIN
  INSERT INTO decisions_fts(decisions_fts, rowid, input, understanding)
    VALUES ('delete', old.rowid, old.input, old.understanding);
END;
CREATE TRIGGER decisions_fts_au AFTER UPDATE ON decisions BEGIN
  INSERT INTO decisions_fts(decisions_fts, rowid, input, understanding)
    VALUES ('delete', old.rowid, old.input, old.understanding);
  INSERT INTO decisions_fts(rowid, input, understanding) VALUES (new.rowid, new.input, new.understanding);
END;
