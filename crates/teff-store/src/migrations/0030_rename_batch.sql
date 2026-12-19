-- [SOT:store:rename-batch] 0030_rename_batch: the renames of the answer, routing, prompt and usage names.

-- A CHECK cannot be altered, so the answer table is rebuilt; rowid is copied to keep row order.
CREATE TABLE judge_answers (
  id TEXT PRIMARY KEY, session_id TEXT, use_no INTEGER NOT NULL, card_sha TEXT NOT NULL,
  card TEXT NOT NULL, question TEXT NOT NULL, kind TEXT NOT NULL, options TEXT NOT NULL,
  probabilities TEXT NOT NULL, decoded TEXT NOT NULL, checkpoint TEXT NOT NULL, cached INTEGER NOT NULL,
  gate_decision_id TEXT REFERENCES gate_decisions(id), created_at INTEGER NOT NULL,
  judge TEXT NOT NULL DEFAULT 'scripted' CHECK (judge IN ('remote', 'scripted', 'fallback')),
  judge_model TEXT, context_sha TEXT, latency_ms INTEGER,
  first_probabilities TEXT, "cascade" TEXT, reviewer_model TEXT,
  source TEXT, question_sha TEXT,
  origin TEXT, template TEXT, records TEXT);
INSERT INTO judge_answers (rowid, id, session_id, use_no, card_sha, card, question, kind, options, probabilities, decoded, checkpoint, cached, gate_decision_id, created_at, judge, judge_model, context_sha, latency_ms, first_probabilities, "cascade", reviewer_model, source, question_sha)
  SELECT rowid, id, session_id, use_no, card_sha, card, question, kind, options, probabilities, decoded, checkpoint, cached, gate_decision_id, created_at, CASE judge WHEN 'laya' THEN 'scripted' ELSE judge END, judge_model, context_sha, latency_ms, first_probabilities, "cascade", reviewer_model, source, question_sha
  FROM laya_answers;
DROP TABLE laya_answers;
CREATE INDEX judge_answers_use ON judge_answers(use_no);
CREATE INDEX judge_answers_cache ON judge_answers(source, judge_model, question_sha, card_sha);

ALTER TABLE routing_outcomes RENAME COLUMN laya_difficulty TO judge_difficulty;

DROP TRIGGER decisions_fts_ai;
DROP TRIGGER decisions_fts_ad;
DROP TRIGGER decisions_fts_au;
DROP TRIGGER recall_decisions_ai;
DROP TRIGGER recall_decisions_au;
DROP TRIGGER recall_decisions_ad;
DROP TABLE decisions_fts;
DROP INDEX decisions_session_turn;
ALTER TABLE decisions RENAME TO prompts;
CREATE INDEX prompts_session_turn ON prompts(session_id, turn);

CREATE VIRTUAL TABLE prompts_fts USING fts5(input, understanding, content='prompts', content_rowid='rowid');
CREATE TRIGGER prompts_fts_ai AFTER INSERT ON prompts BEGIN
  INSERT INTO prompts_fts(rowid, input, understanding) VALUES (new.rowid, new.input, new.understanding);
END;
CREATE TRIGGER prompts_fts_ad AFTER DELETE ON prompts BEGIN
  INSERT INTO prompts_fts(prompts_fts, rowid, input, understanding)
    VALUES ('delete', old.rowid, old.input, old.understanding);
END;
CREATE TRIGGER prompts_fts_au AFTER UPDATE ON prompts BEGIN
  INSERT INTO prompts_fts(prompts_fts, rowid, input, understanding)
    VALUES ('delete', old.rowid, old.input, old.understanding);
  INSERT INTO prompts_fts(rowid, input, understanding) VALUES (new.rowid, new.input, new.understanding);
END;
INSERT INTO prompts_fts(prompts_fts) VALUES('rebuild');

CREATE TRIGGER recall_prompts_ai AFTER INSERT ON prompts BEGIN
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
CREATE TRIGGER recall_prompts_au AFTER UPDATE ON prompts BEGIN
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
CREATE TRIGGER recall_prompts_ad AFTER DELETE ON prompts BEGIN
  DELETE FROM recall_rows WHERE id = 'dec:' || OLD.id;
END;

ALTER TABLE usage_log RENAME COLUMN agent_type TO role;
