-- 0008_memory: compiled memories, their links, per-role agent memory and the compile-run
-- checkpoints. Times are Unix milliseconds. Ids are text (new_id).

ALTER TABLE decisions ADD COLUMN sot_tags TEXT NOT NULL DEFAULT '[]';

CREATE TABLE memories (
  id TEXT PRIMARY KEY,
  content TEXT NOT NULL CHECK (length(content) <= 200),
  type TEXT NOT NULL CHECK (type IN ('fact','convention','preference','decision','user','reference')),
  confidence REAL NOT NULL DEFAULT 1.0,
  sources TEXT NOT NULL DEFAULT '[]',  -- decision ids, and session:turn for summaries
  supersedes TEXT REFERENCES memories(id),
  staleness TEXT NOT NULL DEFAULT 'fresh' CHECK (staleness IN ('fresh','stale','archived')),
  sot_tags TEXT NOT NULL DEFAULT '[]',
  symbols TEXT NOT NULL DEFAULT '[]',  -- code-index ids
  origin TEXT,                         -- project name for imported memories
  deleted_at INTEGER,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  compiled_at INTEGER,
  branch TEXT,                         -- the branch it was learned on
  stale_since INTEGER                  -- set while a cited symbol's body differs from the pinned one
);
CREATE INDEX memories_type_staleness ON memories(type, staleness);

CREATE TABLE memory_links (
  source_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
  target_id TEXT NOT NULL REFERENCES memories(id) ON DELETE CASCADE,
  kind TEXT NOT NULL CHECK (kind IN ('related','contradicts','supersedes','merged')),
  created_at INTEGER NOT NULL,
  PRIMARY KEY (source_id, target_id, kind)
);

CREATE TABLE agent_memory (
  id TEXT PRIMARY KEY,
  role TEXT NOT NULL,
  content TEXT NOT NULL CHECK (length(content) <= 200),
  type TEXT NOT NULL,
  sources TEXT NOT NULL DEFAULT '[]',
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
);
CREATE INDEX agent_memory_role ON agent_memory(role);

CREATE TABLE compile_runs (
  id TEXT PRIMARY KEY,
  started_at INTEGER NOT NULL,
  finished_at INTEGER,
  through_decision TEXT,
  through_summary_at INTEGER,
  created INTEGER,
  merged INTEGER,
  superseded INTEGER,
  report TEXT
);

CREATE VIRTUAL TABLE memories_fts USING fts5(content, content='memories', content_rowid='rowid');
CREATE TRIGGER memories_fts_ai AFTER INSERT ON memories BEGIN
  INSERT INTO memories_fts(rowid, content) VALUES (new.rowid, new.content);
END;
CREATE TRIGGER memories_fts_ad AFTER DELETE ON memories BEGIN
  INSERT INTO memories_fts(memories_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
END;
CREATE TRIGGER memories_fts_au AFTER UPDATE OF content ON memories BEGIN
  INSERT INTO memories_fts(memories_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
  INSERT INTO memories_fts(rowid, content) VALUES (new.rowid, new.content);
END;

CREATE VIRTUAL TABLE agent_memory_fts USING fts5(content, content='agent_memory', content_rowid='rowid');
CREATE TRIGGER agent_memory_fts_ai AFTER INSERT ON agent_memory BEGIN
  INSERT INTO agent_memory_fts(rowid, content) VALUES (new.rowid, new.content);
END;
CREATE TRIGGER agent_memory_fts_ad AFTER DELETE ON agent_memory BEGIN
  INSERT INTO agent_memory_fts(agent_memory_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
END;
CREATE TRIGGER agent_memory_fts_au AFTER UPDATE OF content ON agent_memory BEGIN
  INSERT INTO agent_memory_fts(agent_memory_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
  INSERT INTO agent_memory_fts(rowid, content) VALUES (new.rowid, new.content);
END;
