-- 0014_orchestrators: a session started by /handoff-next names its predecessor and the handoff document (05-workflow/04).
ALTER TABLE sessions ADD COLUMN handoff_from TEXT REFERENCES sessions(id);
ALTER TABLE sessions ADD COLUMN handoff_doc TEXT;
