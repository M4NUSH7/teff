-- library/0001_index: the project registry and trust pins of library/index.db.
-- Times are Unix milliseconds.

CREATE TABLE projects (
  id TEXT PRIMARY KEY,
  name TEXT NOT NULL,
  path TEXT NOT NULL UNIQUE,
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
