-- library/0002_permissions: per-project permission mode and allow-always rules.
-- Times are Unix milliseconds.

CREATE TABLE project_modes (
  project_id TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
  mode TEXT NOT NULL CHECK (mode IN ('manual', 'auto', 'yolo')),
  yolo_confirmed_at INTEGER,
  updated_at INTEGER NOT NULL
);

CREATE TABLE permission_rules (
  project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  rule TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  PRIMARY KEY (project_id, rule)
);
