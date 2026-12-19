-- 0034_changes: one row per recorded file change.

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
