-- A project's memory store: every table, index, trigger and view of a new `memory.teffdb`.

CREATE TABLE sessions (
  id TEXT PRIMARY KEY,
  parent_id TEXT REFERENCES sessions(id),
  role TEXT NOT NULL,
  agent_name TEXT,
  provider TEXT,
  model TEXT,
  title TEXT,
  mode TEXT NOT NULL,
  output_style TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  ended_at INTEGER
, handoff_from TEXT REFERENCES sessions(id), handoff_doc TEXT);

CREATE INDEX sessions_created_at ON sessions(created_at);

CREATE TABLE messages (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  role TEXT NOT NULL CHECK (role IN ('system', 'user', 'assistant', 'tool')),
  content TEXT,
  blocks TEXT,
  tokens INTEGER,
  created_at INTEGER NOT NULL,
  origin TEXT NOT NULL DEFAULT 'user' CHECK (origin IN ('user', 'harness')),
  UNIQUE (session_id, turn, seq)
);

CREATE INDEX messages_session_turn_seq ON messages(session_id, turn, seq);

CREATE VIRTUAL TABLE messages_fts USING fts5(content, content='messages', content_rowid='rowid');

CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
  INSERT INTO messages_fts(rowid, content) VALUES (new.rowid, new.content);
END;

CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
END;

CREATE TRIGGER messages_fts_au AFTER UPDATE ON messages BEGIN
  INSERT INTO messages_fts(messages_fts, rowid, content) VALUES ('delete', old.rowid, old.content);
  INSERT INTO messages_fts(rowid, content) VALUES (new.rowid, new.content);
END;

CREATE TABLE blobs (
  sha256 TEXT PRIMARY KEY,
  bytes INTEGER NOT NULL,
  created_at INTEGER NOT NULL
);

CREATE TABLE tool_calls (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  message_id TEXT REFERENCES messages(id),
  turn INTEGER NOT NULL,
  tool TEXT NOT NULL,
  server TEXT,
  input TEXT NOT NULL,
  output TEXT,
  blob TEXT REFERENCES blobs(sha256),
  status TEXT NOT NULL,
  approval TEXT CHECK (approval IS NULL OR approval IN ('allow_once', 'allow_always', 'deny', 'rule', 'mode')),
  exit_code INTEGER,
  duration_ms INTEGER,
  created_at INTEGER NOT NULL
);

CREATE INDEX tool_calls_session_turn ON tool_calls(session_id, turn);

CREATE TABLE usage_log (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  provider TEXT NOT NULL,
  model_requested TEXT NOT NULL,
  model_served TEXT,
  input INTEGER NOT NULL DEFAULT 0,
  output INTEGER NOT NULL DEFAULT 0,
  cache_read INTEGER NOT NULL DEFAULT 0,
  cache_write INTEGER NOT NULL DEFAULT 0,
  reasoning INTEGER NOT NULL DEFAULT 0,
  cost_usd REAL,
  latency_ms INTEGER,
  created_at INTEGER NOT NULL
, cache_miss TEXT
  CHECK (cache_miss IN ('tools_changed','system_changed','expired','too_short','not_cached','compacted','other')), role TEXT, outcome TEXT NOT NULL DEFAULT 'ok' CHECK (outcome IN ('ok','failed','cancelled')), error_kind TEXT, retries INTEGER NOT NULL DEFAULT 0, ttft_ms INTEGER, fallback INTEGER NOT NULL DEFAULT 0, cost_uncached_usd REAL, response_id TEXT, cache_write_known INTEGER NOT NULL DEFAULT 1);

CREATE INDEX usage_log_session ON usage_log(session_id);

CREATE TABLE errors (
  id TEXT PRIMARY KEY,
  session_id TEXT REFERENCES sessions(id),
  kind TEXT NOT NULL CHECK (kind IN ('provider', 'tool', 'hook', 'store', 'internal')),
  code TEXT,
  message TEXT NOT NULL,
  context TEXT,
  created_at INTEGER NOT NULL
);

CREATE TABLE "prompts" (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  input TEXT NOT NULL,
  understanding TEXT CHECK (understanding IS NULL OR length(understanding) <= 200),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL
, sot_tags TEXT NOT NULL DEFAULT '[]');

CREATE TABLE turn_facts (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('tool', 'model', 'hook', 'turn')),
  tool TEXT,
  call_id TEXT,
  paths TEXT NOT NULL DEFAULT '[]',
  exit_code INTEGER,
  error TEXT,
  tokens_in INTEGER,
  tokens_out INTEGER,
  bytes_before INTEGER,
  bytes_after INTEGER,
  compression TEXT,
  detail TEXT,
  created_at INTEGER NOT NULL,
  UNIQUE (session_id, turn, seq)
);

CREATE TABLE turn_summaries (
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('INFO', 'SUCCESS', 'FAILURE', 'PARTIAL')),
  summary TEXT NOT NULL CHECK (length(summary) <= 200),
  sot_tags TEXT NOT NULL DEFAULT '[]',
  model TEXT,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (session_id, turn)
);

CREATE INDEX turn_facts_session ON turn_facts(session_id, turn);

CREATE TABLE sot_untagged (
  kind TEXT NOT NULL CHECK (kind IN ('file','decision','memory')),
  ref TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (kind, ref)
);

CREATE TABLE mcp_pins (
  server TEXT NOT NULL,
  tool TEXT NOT NULL,
  sha256 TEXT NOT NULL,
  description TEXT NOT NULL,
  approved_at INTEGER NOT NULL,
  PRIMARY KEY (server, tool)
);

CREATE TABLE gate_decisions (
  id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id), turn INTEGER NOT NULL,
  task_id TEXT, phase TEXT NOT NULL CHECK (phase IN ('plan','action','review')),
  attempt INTEGER NOT NULL, verdict TEXT NOT NULL CHECK (verdict IN ('yes','no')),
  weight REAL NOT NULL, behaviour TEXT NOT NULL CHECK (behaviour IN ('proceed','fill_gaps','replan','escalate')),
  hard TEXT NOT NULL, soft TEXT NOT NULL, missing TEXT NOT NULL, conflicts TEXT NOT NULL,
  evidence_refs TEXT NOT NULL, evidence TEXT, latency_ms INTEGER,
  outcome TEXT CHECK (outcome IN ('success','failure','partial','aborted')), outcome_notes TEXT,
  created_at INTEGER NOT NULL, outcome_at INTEGER);

CREATE INDEX gate_decisions_task ON gate_decisions(task_id);

CREATE INDEX gate_decisions_session ON gate_decisions(session_id, turn);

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
, trust TEXT NOT NULL DEFAULT 'model' CHECK (trust IN ('user','harness','model','imported')), verify TEXT NOT NULL DEFAULT 'unchecked' CHECK (verify IN ('verified','unverified','stale','unchecked')), valid_from INTEGER, valid_to INTEGER, why TEXT CHECK (why IS NULL OR length(why) <= 200), norm_sha TEXT, file_sha TEXT);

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

CREATE TABLE budget_ledger (
  id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id),
  kind TEXT NOT NULL CHECK (kind IN ('limit','extend','pause','resume')),
  amount_usd REAL NOT NULL, spent_usd REAL NOT NULL, created_at INTEGER NOT NULL);

CREATE TABLE routing_outcomes (
  id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id), turn INTEGER NOT NULL,
  task_id TEXT NOT NULL, role TEXT NOT NULL, attempt INTEGER NOT NULL,
  difficulty REAL NOT NULL, static_difficulty REAL NOT NULL, judge_difficulty REAL,
  confidence REAL NOT NULL, outcome TEXT CHECK (outcome IN ('success','failure','aborted')),
  created_at INTEGER NOT NULL, model TEXT, tokens INTEGER, cost_usd REAL);

CREATE INDEX routing_outcomes_role ON routing_outcomes(role, difficulty);

CREATE INDEX usage_log_created ON usage_log(created_at);

CREATE TABLE subagent_runs (
  agent_id TEXT NOT NULL, session_id TEXT NOT NULL REFERENCES sessions(id),
  parent_session TEXT NOT NULL REFERENCES sessions(id), turn INTEGER NOT NULL, role TEXT NOT NULL,
  task_id TEXT, brief TEXT NOT NULL, brief_sha TEXT, brief_tokens INTEGER NOT NULL, ret TEXT, ret_tokens INTEGER,
  ok INTEGER, verified INTEGER, queued_ms INTEGER, started_at INTEGER, ended_at INTEGER, contract TEXT, audit TEXT, tool_call_id TEXT, inputs_hash TEXT, attempt INTEGER NOT NULL DEFAULT 1,
  PRIMARY KEY (parent_session, agent_id));

CREATE TABLE skill_invocations (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  skill TEXT NOT NULL,
  hash TEXT NOT NULL,
  how TEXT NOT NULL CHECK (how IN ('auto','model','user')),
  outcome TEXT,
  created_at INTEGER NOT NULL
);

CREATE INDEX skill_invocations_skill ON skill_invocations(skill);

CREATE TABLE overrides (
  id TEXT PRIMARY KEY, session_id TEXT, rule TEXT NOT NULL, action_hash TEXT NOT NULL, action TEXT NOT NULL,
  path TEXT NOT NULL CHECK (path IN ('A','B','command')), user_text TEXT,
  judge_answer TEXT CHECK (judge_answer IS NULL OR judge_answer IN ('yes','no','unknown','skipped')),
  outcome TEXT NOT NULL CHECK (outcome IN ('granted','asked','refused','used','expired')),
  created_at INTEGER NOT NULL, expires_at INTEGER, used_at INTEGER);

CREATE INDEX overrides_session ON overrides(session_id, created_at);

CREATE TABLE agent_messages (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  from_agent TEXT NOT NULL, to_agent TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('question','deviation','progress','needs_override','redirect','stop')),
  task_id TEXT, subject TEXT NOT NULL, body TEXT NOT NULL DEFAULT '', detail TEXT,
  blocking INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open','answered','expired','cancelled')),
  decision TEXT CHECK (decision IS NULL OR decision IN ('answer','approve','deny','adjust')),
  answer TEXT, decided_by TEXT CHECK (decided_by IS NULL OR decided_by IN ('judge','orchestrator','user','default')),
  default_applied INTEGER NOT NULL DEFAULT 0,
  created_ms INTEGER NOT NULL, due_ms INTEGER, answered_ms INTEGER);

CREATE INDEX agent_messages_open ON agent_messages(session_id, status);

CREATE TABLE turn_state (
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  created_ms INTEGER NOT NULL,
  role TEXT NOT NULL,
  mode TEXT NOT NULL,
  model TEXT,
  effort TEXT,
  output_style TEXT NOT NULL,
  plan_enforce INTEGER NOT NULL,
  git_push TEXT,
  branch TEXT,
  context_used REAL,
  prefix_sha TEXT NOT NULL,
  tools_sha TEXT NOT NULL,
  prefix_tokens INTEGER NOT NULL,
  settings_sha TEXT NOT NULL, harness TEXT NOT NULL DEFAULT '{}',
  PRIMARY KEY (session_id, turn));

CREATE TABLE batch_jobs (
  id TEXT PRIMARY KEY, session_id TEXT REFERENCES sessions(id),
  created_ms INTEGER NOT NULL, finished_ms INTEGER,
  mode TEXT NOT NULL CHECK (mode IN ('remote','sequential')),
  provider TEXT NOT NULL, model TEXT NOT NULL, remote_id TEXT, shape TEXT,
  state TEXT NOT NULL CHECK (state IN ('submitted','running','ended','failed','cancelled','expired')),
  total INTEGER NOT NULL, done INTEGER NOT NULL DEFAULT 0, failed INTEGER NOT NULL DEFAULT 0,
  discount REAL NOT NULL DEFAULT 0, cost_usd REAL, saved_usd REAL,
  source TEXT NOT NULL, report_path TEXT, error TEXT);

CREATE TABLE batch_items (
  job_id TEXT NOT NULL REFERENCES batch_jobs(id) ON DELETE CASCADE,
  idx INTEGER NOT NULL, custom_id TEXT NOT NULL, title TEXT NOT NULL, prompt_sha TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('pending','ok','error','cancelled')),
  result_sha TEXT, error TEXT,
  input_tokens INTEGER, output_tokens INTEGER, cache_read INTEGER, cache_write INTEGER, reasoning INTEGER,
  PRIMARY KEY (job_id, idx));

CREATE INDEX batch_jobs_created ON batch_jobs(created_ms);

CREATE TABLE commits (
  sha TEXT PRIMARY KEY, parent_sha TEXT, branch TEXT, session_id TEXT REFERENCES sessions(id),
  turn INTEGER, run_id TEXT, decision_id TEXT, paths TEXT NOT NULL DEFAULT '', subject TEXT NOT NULL,
  made_by_teff INTEGER NOT NULL DEFAULT 1, at INTEGER NOT NULL);

CREATE INDEX commits_session ON commits(session_id);

CREATE INDEX commits_paths ON commits(paths);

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

CREATE TRIGGER recall_memories_ad AFTER DELETE ON memories BEGIN
  DELETE FROM recall_rows WHERE id = 'mem:' || OLD.id;
END;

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

CREATE TRIGGER recall_turn_facts_ai AFTER INSERT ON turn_facts WHEN NEW.paths <> '[]' BEGIN
  UPDATE recall_rows SET keys_path = coalesce((SELECT group_concat(p, ' ') FROM (SELECT DISTINCT j.value AS p FROM turn_facts f, json_each(CASE WHEN json_valid(f.paths) THEN f.paths ELSE '[]' END) j WHERE f.session_id = NEW.session_id AND f.turn = NEW.turn AND typeof(j.value) = 'text' ORDER BY p)), '')
  WHERE id = 'turn:' || NEW.session_id || ':' || NEW.turn;
END;

CREATE TABLE evidence (id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id), turn INTEGER NOT NULL, milestone TEXT, command TEXT NOT NULL, exit_code INTEGER, output_sha256 TEXT NOT NULL CHECK (length(output_sha256) = 64), output_blob BLOB NOT NULL, commit_sha TEXT, started_ms INTEGER NOT NULL, finished_ms INTEGER NOT NULL CHECK (finished_ms >= started_ms));

CREATE INDEX evidence_session ON evidence(session_id, milestone, started_ms);

CREATE TRIGGER evidence_no_update BEFORE UPDATE ON evidence BEGIN SELECT RAISE(ABORT, 'evidence rows are append-only'); END;

CREATE TRIGGER evidence_no_delete BEFORE DELETE ON evidence BEGIN SELECT RAISE(ABORT, 'evidence rows are append-only'); END;

CREATE INDEX memories_norm_sha ON memories(norm_sha) WHERE deleted_at IS NULL;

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

CREATE TABLE kernel_state (session_id TEXT PRIMARY KEY, size TEXT NOT NULL, stage TEXT NOT NULL, milestone INTEGER NOT NULL, milestones INTEGER NOT NULL, check_round INTEGER NOT NULL, verify_round INTEGER NOT NULL, budget_spent_usd REAL NOT NULL, lease TEXT, paused TEXT, plan_path TEXT, last_checkpoint TEXT, seq INTEGER NOT NULL, updated_at INTEGER NOT NULL);

CREATE TABLE judge_requests (id TEXT PRIMARY KEY, source TEXT NOT NULL CHECK (source IN ('google','jev')), status TEXT NOT NULL CHECK (status IN ('ok','rate_limited','error')), questions INTEGER NOT NULL, created_at INTEGER NOT NULL);

CREATE INDEX judge_requests_at ON judge_requests(source, created_at);

CREATE TABLE kernel_lease (session_id TEXT PRIMARY KEY, holder TEXT NOT NULL, started_ms INTEGER NOT NULL, pid INTEGER NOT NULL);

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

CREATE INDEX judge_answers_use ON judge_answers(use_no);

CREATE INDEX judge_answers_cache ON judge_answers(source, judge_model, question_sha, card_sha);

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

CREATE TRIGGER memory_ledger_no_update BEFORE UPDATE ON memory_ledger BEGIN SELECT RAISE(ABORT, 'memory_ledger is append-only'); END;

CREATE TRIGGER memory_ledger_no_delete BEFORE DELETE ON memory_ledger BEGIN SELECT RAISE(ABORT, 'memory_ledger is append-only'); END;

CREATE TABLE links (
  from_id TEXT NOT NULL,
  rel TEXT NOT NULL CHECK (rel IN ('made-by','committed-in','decided-by','used-memory','read','cites','supersedes','tagged','renamed-from','explains','works-on','spawned-by')),
  to_id TEXT NOT NULL,
  origin TEXT NOT NULL CHECK (origin = 'recorded' OR origin LIKE 'inferred:%'),
  evidence TEXT,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (from_id, rel, to_id)
) WITHOUT ROWID;

CREATE INDEX links_to ON links(to_id, rel);

CREATE VIEW links_all AS
SELECT from_id, rel, to_id, origin, evidence, created_at FROM links
UNION ALL
SELECT 'mem:' || source_id, kind, 'mem:' || target_id, 'recorded', NULL, created_at FROM memory_links
UNION ALL
SELECT 'mem:' || id, 'supersedes', 'mem:' || supersedes, 'recorded', NULL, created_at
FROM memories WHERE supersedes IS NOT NULL
UNION ALL
SELECT 'mem:' || m.id, 'cites',
  CASE
    WHEN j.value LIKE 'b:%' OR j.value LIKE 'f:%' OR j.value LIKE 'src:%' OR j.value LIKE 'tag:%'
      OR j.value LIKE 'agent:%' OR j.value LIKE 'mem:%' OR j.value LIKE 'dec:%' OR j.value LIKE 'turn:%'
      OR j.value LIKE 'run:%' OR j.value LIKE 'msg:%' OR j.value LIKE 'learn:%' OR j.value LIKE 'adr:%'
      OR j.value LIKE 'md:%' OR j.value LIKE 'sym:%' OR j.value LIKE 'commit:%' OR j.value LIKE 'c:%'
      THEN j.value
    WHEN instr(j.value, ':') > 0 THEN 'turn:' || j.value
    ELSE 'dec:' || j.value
  END,
  'recorded', NULL, m.created_at
FROM memories m, json_each(CASE WHEN json_valid(m.sources) THEN m.sources ELSE '[]' END) j
WHERE typeof(j.value) = 'text' AND j.value <> ''
UNION ALL
SELECT 'mem:' || m.id, 'cites', 'sym:' || j.value, 'recorded', NULL, m.created_at
FROM memories m, json_each(CASE WHEN json_valid(m.symbols) THEN m.symbols ELSE '[]' END) j
WHERE typeof(j.value) = 'text' AND j.value <> ''
UNION ALL
SELECT 'commit:' || c.sha, 'committed-in', 'turn:' || c.session_id || ':' || c.turn, 'recorded', NULL, c.at
FROM commits c WHERE c.session_id IS NOT NULL AND c.turn IS NOT NULL
UNION ALL
SELECT 'commit:' || c.sha, 'decided-by', 'dec:' || c.decision_id, 'recorded', NULL, c.at
FROM commits c WHERE c.decision_id IS NOT NULL;

CREATE TABLE changes (
  id TEXT PRIMARY KEY,
  path TEXT NOT NULL,
  blob_before TEXT NOT NULL,
  blob_after TEXT NOT NULL,
  session_id TEXT NOT NULL REFERENCES sessions(id),
  turn INTEGER NOT NULL,
  call_id TEXT NOT NULL,
  at INTEGER NOT NULL
);

CREATE INDEX changes_path ON changes(path, at);

CREATE INDEX changes_after ON changes(blob_after);

CREATE TABLE reasons (
  commit_sha TEXT PRIMARY KEY,
  reason TEXT NOT NULL CHECK (length(reason) <= 200),
  cites TEXT NOT NULL DEFAULT '[]',  -- typed ids
  origin TEXT NOT NULL CHECK (origin = 'recorded' OR origin LIKE 'inferred:%'),
  created_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE reason_state (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
