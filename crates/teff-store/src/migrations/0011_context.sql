CREATE TABLE budget_ledger (
  id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
  kind TEXT NOT NULL CHECK (kind IN ('limit','extend','pause','resume')),
  amount_usd REAL NOT NULL, spent_usd REAL NOT NULL, created_at INTEGER NOT NULL);
