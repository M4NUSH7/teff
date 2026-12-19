-- 0032_links: one row per relation between two typed ids. Times are Unix milliseconds.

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
