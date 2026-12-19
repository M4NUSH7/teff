-- 24/02: recall_rows and recall_fts, written by triggers (D2); never INSERT OR REPLACE into recall_rows, it skips the FTS delete.
-- A snapshot of each symbol a memory cites, so a citation stays readable after the code changes.
CREATE TABLE cited_symbols (
  symbol_id TEXT PRIMARY KEY,
  file TEXT NOT NULL,
  name TEXT NOT NULL,
  qualified TEXT NOT NULL
);

CREATE TABLE recall_meta (
  source TEXT PRIMARY KEY,
  watermark INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE recall_rows (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  at INTEGER NOT NULL,
  valid_from INTEGER,
  valid_to INTEGER,
  trust TEXT NOT NULL DEFAULT 'harness' CHECK (trust IN ('user','harness','model','imported')),
  verify TEXT NOT NULL DEFAULT 'unchecked' CHECK (verify IN ('verified','unverified','stale','unchecked')),
  source_ref TEXT NOT NULL,
  line TEXT NOT NULL,
  body TEXT NOT NULL DEFAULT '',
  keys_path TEXT NOT NULL DEFAULT '',
  keys_symbol TEXT NOT NULL DEFAULT '',
  keys_tag TEXT NOT NULL DEFAULT '',
  keys_meta TEXT NOT NULL DEFAULT ''
);
CREATE INDEX recall_rows_kind_at ON recall_rows(kind, at);

CREATE VIRTUAL TABLE recall_fts USING fts5(
  line, body, keys_path, keys_symbol, keys_tag, keys_meta,
  content='recall_rows', content_rowid='rowid', tokenize='unicode61'
);
CREATE TRIGGER recall_rows_fts_ai AFTER INSERT ON recall_rows BEGIN
  INSERT INTO recall_fts(rowid, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
    VALUES (new.rowid, new.line, new.body, new.keys_path, new.keys_symbol, new.keys_tag, new.keys_meta);
END;
CREATE TRIGGER recall_rows_fts_ad AFTER DELETE ON recall_rows BEGIN
  INSERT INTO recall_fts(recall_fts, rowid, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
    VALUES ('delete', old.rowid, old.line, old.body, old.keys_path, old.keys_symbol, old.keys_tag, old.keys_meta);
END;
CREATE TRIGGER recall_rows_fts_au AFTER UPDATE ON recall_rows BEGIN
  INSERT INTO recall_fts(recall_fts, rowid, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
    VALUES ('delete', old.rowid, old.line, old.body, old.keys_path, old.keys_symbol, old.keys_tag, old.keys_meta);
  INSERT INTO recall_fts(rowid, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
    VALUES (new.rowid, new.line, new.body, new.keys_path, new.keys_symbol, new.keys_tag, new.keys_meta);
END;


-- decisions
CREATE TRIGGER recall_decisions_ai AFTER INSERT ON decisions BEGIN
  INSERT INTO recall_rows (id, kind, at, valid_from, valid_to, trust, verify, source_ref, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
  VALUES (
    'dec:' || NEW.id,
    'decision',
    NEW.created_at,
    NEW.created_at,
    NULL,
    'harness',
    'unchecked',
    'dec:' || NEW.id,
    substr(replace(replace(coalesce(nullif(NEW.understanding, ''), NEW.input), char(10), ' '), char(13), ' '), 1, 200),
    NEW.input,
    '',
    '',
    coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(NEW.sot_tags) THEN NEW.sot_tags ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
    strftime('%Y-%m-%d %Y-%m', NEW.created_at / 1000, 'unixepoch') || ' decision' || coalesce((SELECT ' role:' || role FROM sessions WHERE id = NEW.session_id), ''))
  ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, at = excluded.at, valid_from = excluded.valid_from, valid_to = excluded.valid_to, trust = excluded.trust, verify = excluded.verify, source_ref = excluded.source_ref, line = excluded.line, body = excluded.body, keys_path = excluded.keys_path, keys_symbol = excluded.keys_symbol, keys_tag = excluded.keys_tag, keys_meta = excluded.keys_meta;
END;
CREATE TRIGGER recall_decisions_au AFTER UPDATE ON decisions BEGIN
  INSERT INTO recall_rows (id, kind, at, valid_from, valid_to, trust, verify, source_ref, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
  VALUES (
    'dec:' || NEW.id,
    'decision',
    NEW.created_at,
    NEW.created_at,
    NULL,
    'harness',
    'unchecked',
    'dec:' || NEW.id,
    substr(replace(replace(coalesce(nullif(NEW.understanding, ''), NEW.input), char(10), ' '), char(13), ' '), 1, 200),
    NEW.input,
    '',
    '',
    coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(NEW.sot_tags) THEN NEW.sot_tags ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
    strftime('%Y-%m-%d %Y-%m', NEW.created_at / 1000, 'unixepoch') || ' decision' || coalesce((SELECT ' role:' || role FROM sessions WHERE id = NEW.session_id), ''))
  ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, at = excluded.at, valid_from = excluded.valid_from, valid_to = excluded.valid_to, trust = excluded.trust, verify = excluded.verify, source_ref = excluded.source_ref, line = excluded.line, body = excluded.body, keys_path = excluded.keys_path, keys_symbol = excluded.keys_symbol, keys_tag = excluded.keys_tag, keys_meta = excluded.keys_meta;
END;
CREATE TRIGGER recall_decisions_ad AFTER DELETE ON decisions BEGIN
  DELETE FROM recall_rows WHERE id = 'dec:' || OLD.id;
END;

-- turn_summaries
CREATE TRIGGER recall_turn_summaries_ai AFTER INSERT ON turn_summaries BEGIN
  INSERT INTO recall_rows (id, kind, at, valid_from, valid_to, trust, verify, source_ref, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
  VALUES (
    'turn:' || NEW.session_id || ':' || NEW.turn,
    'turn',
    NEW.created_at,
    NEW.created_at,
    NULL,
    'harness',
    'unchecked',
    'turn:' || NEW.session_id || ':' || NEW.turn,
    substr(replace(replace(NEW.summary, char(10), ' '), char(13), ' '), 1, 200),
    '',
    coalesce((SELECT group_concat(p, ' ') FROM (SELECT DISTINCT j.value AS p FROM turn_facts f, json_each(CASE WHEN json_valid(f.paths) THEN f.paths ELSE '[]' END) j WHERE f.session_id = NEW.session_id AND f.turn = NEW.turn AND typeof(j.value) = 'text' ORDER BY p)), ''),
    '',
    coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(NEW.sot_tags) THEN NEW.sot_tags ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
    strftime('%Y-%m-%d %Y-%m', NEW.created_at / 1000, 'unixepoch') || ' turn status:' || NEW.status || coalesce((SELECT ' role:' || role FROM sessions WHERE id = NEW.session_id), ''))
  ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, at = excluded.at, valid_from = excluded.valid_from, valid_to = excluded.valid_to, trust = excluded.trust, verify = excluded.verify, source_ref = excluded.source_ref, line = excluded.line, body = excluded.body, keys_path = excluded.keys_path, keys_symbol = excluded.keys_symbol, keys_tag = excluded.keys_tag, keys_meta = excluded.keys_meta;
END;
CREATE TRIGGER recall_turn_summaries_au AFTER UPDATE ON turn_summaries BEGIN
  INSERT INTO recall_rows (id, kind, at, valid_from, valid_to, trust, verify, source_ref, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
  VALUES (
    'turn:' || NEW.session_id || ':' || NEW.turn,
    'turn',
    NEW.created_at,
    NEW.created_at,
    NULL,
    'harness',
    'unchecked',
    'turn:' || NEW.session_id || ':' || NEW.turn,
    substr(replace(replace(NEW.summary, char(10), ' '), char(13), ' '), 1, 200),
    '',
    coalesce((SELECT group_concat(p, ' ') FROM (SELECT DISTINCT j.value AS p FROM turn_facts f, json_each(CASE WHEN json_valid(f.paths) THEN f.paths ELSE '[]' END) j WHERE f.session_id = NEW.session_id AND f.turn = NEW.turn AND typeof(j.value) = 'text' ORDER BY p)), ''),
    '',
    coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(NEW.sot_tags) THEN NEW.sot_tags ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
    strftime('%Y-%m-%d %Y-%m', NEW.created_at / 1000, 'unixepoch') || ' turn status:' || NEW.status || coalesce((SELECT ' role:' || role FROM sessions WHERE id = NEW.session_id), ''))
  ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, at = excluded.at, valid_from = excluded.valid_from, valid_to = excluded.valid_to, trust = excluded.trust, verify = excluded.verify, source_ref = excluded.source_ref, line = excluded.line, body = excluded.body, keys_path = excluded.keys_path, keys_symbol = excluded.keys_symbol, keys_tag = excluded.keys_tag, keys_meta = excluded.keys_meta;
END;
CREATE TRIGGER recall_turn_summaries_ad AFTER DELETE ON turn_summaries BEGIN
  DELETE FROM recall_rows WHERE id = 'turn:' || OLD.session_id || ':' || OLD.turn;
END;

-- memories
CREATE TRIGGER recall_memories_ai AFTER INSERT ON memories WHEN NEW.deleted_at IS NULL BEGIN
  INSERT INTO recall_rows (id, kind, at, valid_from, valid_to, trust, verify, source_ref, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
  VALUES (
    'mem:' || NEW.id,
    'memory',
    NEW.created_at,
    coalesce(NEW.valid_from, NEW.created_at),
    NEW.valid_to,
    NEW.trust,
    NEW.verify,
    'mem:' || NEW.id,
    substr(replace(replace(NEW.content, char(10), ' '), char(13), ' '), 1, 200),
    '',
    coalesce((SELECT group_concat(f, ' ') FROM (SELECT DISTINCT s.file AS f FROM json_each(CASE WHEN json_valid(NEW.symbols) THEN NEW.symbols ELSE '[]' END) j JOIN cited_symbols s ON s.symbol_id = j.value ORDER BY f)), ''),
    coalesce((SELECT group_concat(n, ' ') FROM (SELECT DISTINCT s.name || ' ' || s.qualified AS n FROM json_each(CASE WHEN json_valid(NEW.symbols) THEN NEW.symbols ELSE '[]' END) j JOIN cited_symbols s ON s.symbol_id = j.value ORDER BY n)), ''),
    coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(NEW.sot_tags) THEN NEW.sot_tags ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
    strftime('%Y-%m-%d %Y-%m', NEW.created_at / 1000, 'unixepoch') || ' memory ' || NEW.type || ' status:' || NEW.staleness)
  ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, at = excluded.at, valid_from = excluded.valid_from, valid_to = excluded.valid_to, trust = excluded.trust, verify = excluded.verify, source_ref = excluded.source_ref, line = excluded.line, body = excluded.body, keys_path = excluded.keys_path, keys_symbol = excluded.keys_symbol, keys_tag = excluded.keys_tag, keys_meta = excluded.keys_meta;
END;
CREATE TRIGGER recall_memories_au AFTER UPDATE ON memories WHEN NEW.deleted_at IS NULL BEGIN
  INSERT INTO recall_rows (id, kind, at, valid_from, valid_to, trust, verify, source_ref, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
  VALUES (
    'mem:' || NEW.id,
    'memory',
    NEW.created_at,
    coalesce(NEW.valid_from, NEW.created_at),
    NEW.valid_to,
    NEW.trust,
    NEW.verify,
    'mem:' || NEW.id,
    substr(replace(replace(NEW.content, char(10), ' '), char(13), ' '), 1, 200),
    '',
    coalesce((SELECT group_concat(f, ' ') FROM (SELECT DISTINCT s.file AS f FROM json_each(CASE WHEN json_valid(NEW.symbols) THEN NEW.symbols ELSE '[]' END) j JOIN cited_symbols s ON s.symbol_id = j.value ORDER BY f)), ''),
    coalesce((SELECT group_concat(n, ' ') FROM (SELECT DISTINCT s.name || ' ' || s.qualified AS n FROM json_each(CASE WHEN json_valid(NEW.symbols) THEN NEW.symbols ELSE '[]' END) j JOIN cited_symbols s ON s.symbol_id = j.value ORDER BY n)), ''),
    coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(NEW.sot_tags) THEN NEW.sot_tags ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
    strftime('%Y-%m-%d %Y-%m', NEW.created_at / 1000, 'unixepoch') || ' memory ' || NEW.type || ' status:' || NEW.staleness)
  ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, at = excluded.at, valid_from = excluded.valid_from, valid_to = excluded.valid_to, trust = excluded.trust, verify = excluded.verify, source_ref = excluded.source_ref, line = excluded.line, body = excluded.body, keys_path = excluded.keys_path, keys_symbol = excluded.keys_symbol, keys_tag = excluded.keys_tag, keys_meta = excluded.keys_meta;
END;
CREATE TRIGGER recall_memories_ad AFTER DELETE ON memories BEGIN
  DELETE FROM recall_rows WHERE id = 'mem:' || OLD.id;
END;

-- commits
CREATE TRIGGER recall_commits_ai AFTER INSERT ON commits BEGIN
  INSERT INTO recall_rows (id, kind, at, valid_from, valid_to, trust, verify, source_ref, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
  VALUES (
    'commit:' || substr(NEW.sha, 1, 8),
    'commit',
    NEW.at,
    NEW.at,
    NULL,
    'harness',
    'unchecked',
    'commit:' || substr(NEW.sha, 1, 8),
    substr(replace(replace(NEW.subject, char(10), ' '), char(13), ' '), 1, 200),
    '',
    coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(NEW.paths) THEN NEW.paths ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
    '',
    '',
    strftime('%Y-%m-%d %Y-%m', NEW.at / 1000, 'unixepoch') || ' commit ' || substr(NEW.sha, 1, 8) || coalesce(' branch:' || NEW.branch, '') || coalesce(' run:' || NEW.run_id, '') || coalesce((SELECT ' role:' || role FROM sessions WHERE id = NEW.session_id), ''))
  ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, at = excluded.at, valid_from = excluded.valid_from, valid_to = excluded.valid_to, trust = excluded.trust, verify = excluded.verify, source_ref = excluded.source_ref, line = excluded.line, body = excluded.body, keys_path = excluded.keys_path, keys_symbol = excluded.keys_symbol, keys_tag = excluded.keys_tag, keys_meta = excluded.keys_meta;
END;
CREATE TRIGGER recall_commits_au AFTER UPDATE ON commits BEGIN
  INSERT INTO recall_rows (id, kind, at, valid_from, valid_to, trust, verify, source_ref, line, body, keys_path, keys_symbol, keys_tag, keys_meta)
  VALUES (
    'commit:' || substr(NEW.sha, 1, 8),
    'commit',
    NEW.at,
    NEW.at,
    NULL,
    'harness',
    'unchecked',
    'commit:' || substr(NEW.sha, 1, 8),
    substr(replace(replace(NEW.subject, char(10), ' '), char(13), ' '), 1, 200),
    '',
    coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(NEW.paths) THEN NEW.paths ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
    '',
    '',
    strftime('%Y-%m-%d %Y-%m', NEW.at / 1000, 'unixepoch') || ' commit ' || substr(NEW.sha, 1, 8) || coalesce(' branch:' || NEW.branch, '') || coalesce(' run:' || NEW.run_id, '') || coalesce((SELECT ' role:' || role FROM sessions WHERE id = NEW.session_id), ''))
  ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, at = excluded.at, valid_from = excluded.valid_from, valid_to = excluded.valid_to, trust = excluded.trust, verify = excluded.verify, source_ref = excluded.source_ref, line = excluded.line, body = excluded.body, keys_path = excluded.keys_path, keys_symbol = excluded.keys_symbol, keys_tag = excluded.keys_tag, keys_meta = excluded.keys_meta;
END;
CREATE TRIGGER recall_commits_ad AFTER DELETE ON commits BEGIN
  DELETE FROM recall_rows WHERE id = 'commit:' || substr(OLD.sha, 1, 8);
END;
CREATE TRIGGER recall_memories_hide AFTER UPDATE OF deleted_at ON memories WHEN NEW.deleted_at IS NOT NULL BEGIN
  DELETE FROM recall_rows WHERE id = 'mem:' || NEW.id;
END;

-- facts that land after their turn's summary refresh its paths
CREATE TRIGGER recall_turn_facts_ai AFTER INSERT ON turn_facts WHEN NEW.paths <> '[]' BEGIN
  UPDATE recall_rows SET keys_path = coalesce((SELECT group_concat(p, ' ') FROM (SELECT DISTINCT j.value AS p FROM turn_facts f, json_each(CASE WHEN json_valid(f.paths) THEN f.paths ELSE '[]' END) j WHERE f.session_id = NEW.session_id AND f.turn = NEW.turn AND typeof(j.value) = 'text' ORDER BY p)), '')
  WHERE id = 'turn:' || NEW.session_id || ':' || NEW.turn;
END;
