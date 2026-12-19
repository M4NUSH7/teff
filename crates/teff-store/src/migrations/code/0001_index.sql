-- code/0001_index: the tables and search triggers of the code index.

CREATE TABLE index_files (
  path TEXT PRIMARY KEY,
  lang TEXT,
  hash TEXT,
  lines INTEGER,
  dirty INTEGER NOT NULL DEFAULT 0,
  refs TEXT,
  error TEXT,
  indexed_at INTEGER,
  mtime INTEGER,
  size INTEGER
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
  rank REAL NOT NULL DEFAULT 0,
  name_lc TEXT NOT NULL DEFAULT '',
  qual_rev TEXT NOT NULL DEFAULT ''
);
CREATE TABLE edges (
  caller TEXT NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  callee TEXT NOT NULL REFERENCES symbols(id) ON DELETE CASCADE,
  PRIMARY KEY (caller, callee)
);
CREATE TABLE index_meta (
  key TEXT PRIMARY KEY,
  value TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE index_mentions (
  name TEXT NOT NULL,
  file TEXT NOT NULL REFERENCES index_files(path) ON DELETE CASCADE,
  PRIMARY KEY (name, file)
) WITHOUT ROWID;

CREATE INDEX symbols_file ON symbols(file, start_line);
CREATE INDEX symbols_name ON symbols(name);
CREATE INDEX edges_callee ON edges(callee);
CREATE INDEX index_mentions_file ON index_mentions(file);
CREATE INDEX symbols_name_lc ON symbols(name_lc);
CREATE INDEX symbols_qual_rev ON symbols(qual_rev);

CREATE VIRTUAL TABLE symbols_tri USING fts5(
  id UNINDEXED, name, qualified, signature, tokenize='trigram'
);

CREATE TRIGGER symbols_tri_ai AFTER INSERT ON symbols BEGIN
  INSERT INTO symbols_tri (rowid, id, name, qualified, signature)
  VALUES (
    ((instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 1, 1)) - 1) * 34359738368
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 2, 1)) - 1) * 1073741824
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 3, 1)) - 1) * 33554432
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 4, 1)) - 1) * 1048576
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 5, 1)) - 1) * 32768
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 6, 1)) - 1) * 1024
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 7, 1)) - 1) * 32
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 8, 1)) - 1)),
    new.id, new.name, new.qualified, new.signature
  );
END;
CREATE TRIGGER symbols_tri_ad AFTER DELETE ON symbols BEGIN
  DELETE FROM symbols_tri WHERE rowid =
    ((instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 1, 1)) - 1) * 34359738368
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 2, 1)) - 1) * 1073741824
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 3, 1)) - 1) * 33554432
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 4, 1)) - 1) * 1048576
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 5, 1)) - 1) * 32768
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 6, 1)) - 1) * 1024
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 7, 1)) - 1) * 32
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 8, 1)) - 1));
END;
CREATE TRIGGER symbols_tri_au AFTER UPDATE OF name, qualified, signature ON symbols BEGIN
  DELETE FROM symbols_tri WHERE rowid =
    ((instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 1, 1)) - 1) * 34359738368
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 2, 1)) - 1) * 1073741824
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 3, 1)) - 1) * 33554432
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 4, 1)) - 1) * 1048576
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 5, 1)) - 1) * 32768
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 6, 1)) - 1) * 1024
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 7, 1)) - 1) * 32
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(old.id, 8, 1)) - 1));
  INSERT INTO symbols_tri (rowid, id, name, qualified, signature)
  VALUES (
    ((instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 1, 1)) - 1) * 34359738368
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 2, 1)) - 1) * 1073741824
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 3, 1)) - 1) * 33554432
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 4, 1)) - 1) * 1048576
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 5, 1)) - 1) * 32768
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 6, 1)) - 1) * 1024
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 7, 1)) - 1) * 32
     + (instr('abcdefghijklmnopqrstuvwxyz234567', substr(new.id, 8, 1)) - 1)),
    new.id, new.name, new.qualified, new.signature
  );
END;

INSERT INTO index_meta (key, value) VALUES
  ('schema', '2'),
  ('rank_dirty', '0'),
  ('collisions', '0');
