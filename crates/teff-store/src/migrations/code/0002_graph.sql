-- code/0002_graph: views, facts by blob, and the index tables with one set of rows per view.
-- The code file is rebuilt when missing, so the per-view tables are made again here. Times are Unix milliseconds.

DROP TABLE IF EXISTS symbols_tri;
DROP TABLE IF EXISTS edges;
DROP TABLE IF EXISTS index_mentions;
DROP TABLE IF EXISTS symbols;
DROP TABLE IF EXISTS index_files;

CREATE TABLE IF NOT EXISTS index_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;

-- One row per checkout that has run a session: the main checkout and each linked worktree.
CREATE TABLE views (
  id INTEGER PRIMARY KEY,
  root TEXT NOT NULL UNIQUE,
  branch TEXT NOT NULL DEFAULT '',
  head TEXT NOT NULL DEFAULT '',
  at INTEGER NOT NULL
);

-- The paths of a view and the git blob id of each, committed or not.
CREATE TABLE view_files (
  view INTEGER NOT NULL REFERENCES views(id) ON DELETE CASCADE,
  path TEXT NOT NULL,
  blob TEXT NOT NULL,
  PRIMARY KEY (view, path)
) WITHOUT ROWID;
CREATE INDEX view_files_blob ON view_files(blob);

-- The parsed facts of one content, shared by every view; `facts` is `index::facts::encode`.
CREATE TABLE facts (
  blob TEXT NOT NULL,
  version INTEGER NOT NULL,
  lang TEXT NOT NULL,
  facts BLOB NOT NULL,
  at INTEGER NOT NULL,
  PRIMARY KEY (blob, version)
) WITHOUT ROWID;

CREATE TABLE index_files (
  view INTEGER NOT NULL DEFAULT 0,
  path TEXT NOT NULL,
  lang TEXT,
  hash TEXT,
  lines INTEGER,
  dirty INTEGER NOT NULL DEFAULT 0,
  refs TEXT,
  error TEXT,
  indexed_at INTEGER,
  mtime INTEGER,
  size INTEGER,
  PRIMARY KEY (view, path)
);

CREATE TABLE symbols (
  view INTEGER NOT NULL DEFAULT 0,
  id TEXT NOT NULL,
  file TEXT NOT NULL,
  name TEXT NOT NULL,
  qualified TEXT NOT NULL,
  kind TEXT NOT NULL,
  signature TEXT NOT NULL,
  start_line INTEGER NOT NULL,
  end_line INTEGER NOT NULL,
  exported INTEGER NOT NULL,
  rank REAL NOT NULL DEFAULT 0,
  name_lc TEXT NOT NULL DEFAULT '',
  qual_rev TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (view, id),
  FOREIGN KEY (view, file) REFERENCES index_files(view, path) ON DELETE CASCADE
);
CREATE INDEX symbols_id ON symbols(id);
CREATE INDEX symbols_file ON symbols(view, file, start_line);
CREATE INDEX symbols_name ON symbols(name);
CREATE INDEX symbols_name_lc ON symbols(name_lc);
CREATE INDEX symbols_qual_rev ON symbols(qual_rev);

-- `caller` is the source of the edge and `callee` its destination. An end is a symbol id,
-- `f:<path>`, `pkg:<name>` or `tag:<name>`, so no foreign key holds them.
CREATE TABLE edges (
  view INTEGER NOT NULL DEFAULT 0,
  caller TEXT NOT NULL,
  rel TEXT NOT NULL DEFAULT 'calls' CHECK (rel IN ('contains','calls','imports','uses-type','implements','tests','tagged','changes-with')),
  callee TEXT NOT NULL,
  origin TEXT NOT NULL DEFAULT 'extracted' CHECK (origin IN ('extracted','inferred')),
  PRIMARY KEY (view, caller, rel, callee)
);
CREATE INDEX edges_callee ON edges(callee);

CREATE TRIGGER symbols_edges_ad AFTER DELETE ON symbols BEGIN
  DELETE FROM edges WHERE view = old.view AND (caller = old.id OR callee = old.id);
END;

CREATE TABLE index_mentions (
  name TEXT NOT NULL,
  view INTEGER NOT NULL DEFAULT 0,
  file TEXT NOT NULL,
  PRIMARY KEY (name, view, file),
  FOREIGN KEY (view, file) REFERENCES index_files(view, path) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX index_mentions_file ON index_mentions(view, file);

CREATE VIRTUAL TABLE symbols_tri USING fts5(id UNINDEXED, name, qualified, signature, tokenize='trigram');

-- The rowid is the view above 40 bits and the number the symbol id stands for below it.
CREATE TRIGGER symbols_tri_ai AFTER INSERT ON symbols BEGIN
  INSERT INTO symbols_tri (rowid, id, name, qualified, signature)
  VALUES (new.view * 1099511627776
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 1, 1)) - 1) * 34359738368
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 2, 1)) - 1) * 1073741824
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 3, 1)) - 1) * 33554432
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 4, 1)) - 1) * 1048576
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 5, 1)) - 1) * 32768
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 6, 1)) - 1) * 1024
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 7, 1)) - 1) * 32
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 8, 1)) - 1),
    new.id, new.name, new.qualified, new.signature);
END;
CREATE TRIGGER symbols_tri_ad AFTER DELETE ON symbols BEGIN
  DELETE FROM symbols_tri WHERE rowid = old.view * 1099511627776
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 1, 1)) - 1) * 34359738368
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 2, 1)) - 1) * 1073741824
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 3, 1)) - 1) * 33554432
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 4, 1)) - 1) * 1048576
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 5, 1)) - 1) * 32768
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 6, 1)) - 1) * 1024
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 7, 1)) - 1) * 32
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 8, 1)) - 1);
END;
CREATE TRIGGER symbols_tri_au AFTER UPDATE OF name, qualified, signature ON symbols BEGIN
  UPDATE symbols_tri SET name = new.name, qualified = new.qualified, signature = new.signature
  WHERE rowid = new.view * 1099511627776
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 1, 1)) - 1) * 34359738368
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 2, 1)) - 1) * 1073741824
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 3, 1)) - 1) * 33554432
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 4, 1)) - 1) * 1048576
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 5, 1)) - 1) * 32768
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 6, 1)) - 1) * 1024
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 7, 1)) - 1) * 32
    + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 8, 1)) - 1);
END;
