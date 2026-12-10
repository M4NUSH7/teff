-- 0002_code_index: symbol index, call graph, per-file extraction cache.

CREATE TABLE index_files (
  path TEXT PRIMARY KEY,
  lang TEXT,
  hash TEXT,
  lines INTEGER,
  dirty INTEGER NOT NULL DEFAULT 0,
  refs TEXT,
  error TEXT,
  indexed_at INTEGER
);
CREATE TABLE symbols (
  id TEXT PRIMARY KEY,
  file TEXT NOT NULL REFERENCES index_files(path) ON DELETE CASCADE,
  name TEXT NOT NULL,
  qualified TEXT NOT NULL,
  kind TEXT NOT NULL,
  signature TEXT NOT NULL,
  start_line INTEGER NOT NULL,
  end_line INTEGER NOT NULL,
  exported INTEGER NOT NULL,
  rank REAL NOT NULL DEFAULT 0
);
CREATE TABLE edges (
  caller TEXT NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  callee TEXT NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  PRIMARY KEY (caller, callee)
);
CREATE INDEX symbols_file ON symbols(file, start_line);
CREATE INDEX symbols_name ON symbols(name);
CREATE INDEX edges_callee ON edges(callee);
