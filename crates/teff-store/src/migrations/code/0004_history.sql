-- code/0004_history: what happened to every file in every commit; rebuilt from git. Times are Unix milliseconds.

CREATE TABLE h_commits (
  sha TEXT PRIMARY KEY,
  parents TEXT NOT NULL DEFAULT '',   -- full ids, separated by one space
  at INTEGER NOT NULL,
  subject TEXT NOT NULL,
  files INTEGER NOT NULL DEFAULT 0    -- files the commit touched
) WITHOUT ROWID;
CREATE INDEX h_commits_at ON h_commits(at);

CREATE TABLE h_files (
  sha TEXT NOT NULL REFERENCES h_commits(sha) ON DELETE CASCADE,
  path TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('added','modified','deleted','renamed')),
  old_path TEXT,                      -- set for a rename only
  old_blob TEXT,                      -- NULL for an added file
  new_blob TEXT,                      -- NULL for a deleted file
  added INTEGER NOT NULL DEFAULT 0,   -- lines; 0 for a binary file
  removed INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (sha, path)
) WITHOUT ROWID;
CREATE INDEX h_files_path ON h_files(path, sha);
CREATE INDEX h_files_old_path ON h_files(old_path) WHERE old_path IS NOT NULL;
CREATE INDEX h_files_old_blob ON h_files(old_blob);
CREATE INDEX h_files_new_blob ON h_files(new_blob);

CREATE TABLE h_symbols (
  sha TEXT NOT NULL REFERENCES h_commits(sha) ON DELETE CASCADE,
  path TEXT NOT NULL,
  qualified TEXT NOT NULL,
  kind TEXT NOT NULL,
  change TEXT NOT NULL CHECK (change IN ('added','removed','changed')),
  PRIMARY KEY (sha, path, qualified, kind)
) WITHOUT ROWID;
CREATE INDEX h_symbols_name ON h_symbols(qualified, kind);

-- Watermarks of the scan; the key `complete` holds '1' once the first full pass reached the root.
CREATE TABLE h_state (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;

-- The hunks of one file in one commit, kept after the first read.
CREATE TABLE h_hunks (
  sha TEXT NOT NULL,
  path TEXT NOT NULL,
  text TEXT NOT NULL,
  at INTEGER NOT NULL,
  PRIMARY KEY (sha, path)
) WITHOUT ROWID;
