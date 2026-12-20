-- A project's code file: every table, index and trigger of a new `code.teffdb`, and the rows it starts with.

CREATE TABLE index_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE views (
  id INTEGER PRIMARY KEY,
  root TEXT NOT NULL UNIQUE,
  branch TEXT NOT NULL DEFAULT '',
  head TEXT NOT NULL DEFAULT '',
  at INTEGER NOT NULL
);

CREATE TABLE view_files (
  view INTEGER NOT NULL REFERENCES views(id) ON DELETE CASCADE,
  path TEXT NOT NULL,
  blob TEXT NOT NULL,
  PRIMARY KEY (view, path)
) WITHOUT ROWID;

CREATE INDEX view_files_blob ON view_files(blob);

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

CREATE TABLE tags (
  view INTEGER NOT NULL DEFAULT 0,
  path TEXT NOT NULL,
  line INTEGER NOT NULL,
  tag TEXT NOT NULL,
  PRIMARY KEY (view, path, line, tag)
) WITHOUT ROWID;

CREATE INDEX tags_tag ON tags(view, tag);

CREATE TABLE h_commits (
  sha TEXT PRIMARY KEY,
  parents TEXT NOT NULL DEFAULT '',   -- full ids, separated by one space
  at INTEGER NOT NULL,
  subject TEXT NOT NULL,
  files INTEGER NOT NULL DEFAULT 0    -- files the commit touched
) WITHOUT ROWID;

CREATE INDEX h_commits_at ON h_commits(at);

CREATE TABLE h_files (
  sha TEXT NOT NULL REFERENCES h_commits(sha) ON DELETE CASCADE,
  path TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('added','modified','deleted','renamed')),
  old_path TEXT,                      -- set for a rename only
  old_blob TEXT,                      -- NULL for an added file
  new_blob TEXT,                      -- NULL for a deleted file
  added INTEGER NOT NULL DEFAULT 0,   -- lines; 0 for a binary file
  removed INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (sha, path)
) WITHOUT ROWID;

CREATE INDEX h_files_path ON h_files(path, sha);

CREATE INDEX h_files_old_path ON h_files(old_path) WHERE old_path IS NOT NULL;

CREATE INDEX h_files_old_blob ON h_files(old_blob);

CREATE INDEX h_files_new_blob ON h_files(new_blob);

CREATE TABLE h_symbols (
  sha TEXT NOT NULL REFERENCES h_commits(sha) ON DELETE CASCADE,
  path TEXT NOT NULL,
  qualified TEXT NOT NULL,
  kind TEXT NOT NULL,
  change TEXT NOT NULL CHECK (change IN ('added','removed','changed')),
  PRIMARY KEY (sha, path, qualified, kind)
) WITHOUT ROWID;

CREATE INDEX h_symbols_name ON h_symbols(qualified, kind);

CREATE TABLE h_state (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;

CREATE TABLE h_hunks (
  sha TEXT NOT NULL,
  path TEXT NOT NULL,
  text TEXT NOT NULL,
  at INTEGER NOT NULL,
  PRIMARY KEY (sha, path)
) WITHOUT ROWID;

INSERT INTO index_meta (key, value) VALUES
  ('collisions', '0'),
  ('rank_dirty', '0'),
  ('schema', '2');
