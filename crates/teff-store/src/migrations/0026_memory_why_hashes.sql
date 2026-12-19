-- Why, content hash and cited-file hash of a memory; the recall body of a memory is its why.
ALTER TABLE memories ADD COLUMN why TEXT CHECK (why IS NULL OR length(why) <= 200);
ALTER TABLE memories ADD COLUMN norm_sha TEXT;
ALTER TABLE memories ADD COLUMN file_sha TEXT;
CREATE INDEX memories_norm_sha ON memories(norm_sha) WHERE deleted_at IS NULL;

DROP TRIGGER recall_memories_ai;
DROP TRIGGER recall_memories_au;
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
    coalesce(NEW.why, ''),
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
    coalesce(NEW.why, ''),
    coalesce((SELECT group_concat(f, ' ') FROM (SELECT DISTINCT s.file AS f FROM json_each(CASE WHEN json_valid(NEW.symbols) THEN NEW.symbols ELSE '[]' END) j JOIN cited_symbols s ON s.symbol_id = j.value ORDER BY f)), ''),
    coalesce((SELECT group_concat(n, ' ') FROM (SELECT DISTINCT s.name || ' ' || s.qualified AS n FROM json_each(CASE WHEN json_valid(NEW.symbols) THEN NEW.symbols ELSE '[]' END) j JOIN cited_symbols s ON s.symbol_id = j.value ORDER BY n)), ''),
    coalesce((SELECT group_concat(value, ' ') FROM json_each(CASE WHEN json_valid(NEW.sot_tags) THEN NEW.sot_tags ELSE '[]' END) WHERE typeof(value) = 'text'), ''),
    strftime('%Y-%m-%d %Y-%m', NEW.created_at / 1000, 'unixepoch') || ' memory ' || NEW.type || ' status:' || NEW.staleness)
  ON CONFLICT(id) DO UPDATE SET kind = excluded.kind, at = excluded.at, valid_from = excluded.valid_from, valid_to = excluded.valid_to, trust = excluded.trust, verify = excluded.verify, source_ref = excluded.source_ref, line = excluded.line, body = excluded.body, keys_path = excluded.keys_path, keys_symbol = excluded.keys_symbol, keys_tag = excluded.keys_tag, keys_meta = excluded.keys_meta;
END;
