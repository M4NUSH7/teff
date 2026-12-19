-- library/0001_index: the registry of library/index.db, keyed by the id in each project's state folder.
-- Times are Unix milliseconds. A moved folder keeps its id, so a path is not unique.

CREATE TABLE projects (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  path TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  last_opened INTEGER NOT NULL
);

CREATE TABLE trust_pins (
  project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  file TEXT NOT NULL,
  sha256 TEXT NOT NULL,
  approved_at INTEGER NOT NULL,
  PRIMARY KEY (project_id, file)
);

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

CREATE TABLE project_settings (
  project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  key TEXT NOT NULL,
  value TEXT NOT NULL,
  updated_at INTEGER NOT NULL,
  PRIMARY KEY (project_id, key)
);
