-- 0004_sot: items no source-of-truth keyword could be assigned to (no path rule matched and the
-- keyword oracle had no answer). Listed in `/sot`. Times are Unix milliseconds.

CREATE TABLE sot_untagged (
  kind TEXT NOT NULL CHECK (kind IN ('file','decision','memory')),
  ref TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (kind, ref)
);
