-- 0035_reasons: the reason stored for a commit teff did not make. Times are Unix milliseconds.

CREATE TABLE reasons (
  commit_sha TEXT PRIMARY KEY,
  reason TEXT NOT NULL CHECK (length(reason) <= 200),
  cites TEXT NOT NULL DEFAULT '[]',  -- typed ids
  origin TEXT NOT NULL CHECK (origin = 'recorded' OR origin LIKE 'inferred:%'),
  created_at INTEGER NOT NULL
) WITHOUT ROWID;

-- Kept with the memory line: `since` is the commit time asking starts at, `backfill_tokens` what backfill spent.
CREATE TABLE reason_state (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
