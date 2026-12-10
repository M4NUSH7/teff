-- 0025_evidence: what the harness itself ran and saw, append-only. Times are Unix milliseconds.
CREATE TABLE evidence (id TEXT PRIMARY KEY, session_id TEXT NOT NULL REFERENCES sessions(id), turn INTEGER NOT NULL, milestone TEXT, command TEXT NOT NULL, exit_code INTEGER, output_sha256 TEXT NOT NULL CHECK (length(output_sha256) = 64), output_blob BLOB NOT NULL, commit_sha TEXT, started_ms INTEGER NOT NULL, finished_ms INTEGER NOT NULL CHECK (finished_ms >= started_ms));
CREATE INDEX evidence_session ON evidence(session_id, milestone, started_ms);
CREATE TRIGGER evidence_no_update BEFORE UPDATE ON evidence BEGIN SELECT RAISE(ABORT, 'evidence rows are append-only'); END;
CREATE TRIGGER evidence_no_delete BEFORE DELETE ON evidence BEGIN SELECT RAISE(ABORT, 'evidence rows are append-only'); END;
