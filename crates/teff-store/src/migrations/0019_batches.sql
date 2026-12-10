-- 0019_batches: jobs and items of /batch (ADR 0017). Times are Unix milliseconds; task and result texts live in blobs.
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
