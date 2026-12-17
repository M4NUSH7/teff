CREATE TABLE failure_registry (
  key TEXT PRIMARY KEY, tool TEXT NOT NULL, sample TEXT NOT NULL, fix TEXT,
  hits INTEGER NOT NULL DEFAULT 1, sessions INTEGER NOT NULL DEFAULT 1,
  last_session TEXT NOT NULL, first_at INTEGER NOT NULL, last_at INTEGER NOT NULL, fixed_at INTEGER
);
CREATE TABLE memory_ledger (
  seq INTEGER PRIMARY KEY AUTOINCREMENT, memory_id TEXT NOT NULL,
  action TEXT NOT NULL CHECK (action IN ('insert','update','import')),
  writer TEXT NOT NULL, session_id TEXT, turn INTEGER, content_sha TEXT, quote TEXT, at INTEGER NOT NULL
);
CREATE INDEX memory_ledger_by_id ON memory_ledger (memory_id, seq);
INSERT INTO memory_ledger (memory_id, action, writer, at)
  SELECT id, 'import', 'import', CAST(strftime('%s','now') AS INTEGER) * 1000 FROM memories;
CREATE TRIGGER memory_ledger_no_update BEFORE UPDATE ON memory_ledger BEGIN SELECT RAISE(ABORT, 'memory_ledger is append-only'); END;
CREATE TRIGGER memory_ledger_no_delete BEFORE DELETE ON memory_ledger BEGIN SELECT RAISE(ABORT, 'memory_ledger is append-only'); END;
