-- 0028_judge_source: source and question_sha columns on laya_answers, its cache index, and the judge_requests table (filled by 44-06a)
ALTER TABLE laya_answers ADD COLUMN source TEXT;
ALTER TABLE laya_answers ADD COLUMN question_sha TEXT;
CREATE INDEX laya_answers_cache ON laya_answers(source, judge_model, question_sha, card_sha);
CREATE TABLE judge_requests (id TEXT PRIMARY KEY, source TEXT NOT NULL CHECK (source IN ('google','jev')), status TEXT NOT NULL CHECK (status IN ('ok','rate_limited','error')), questions INTEGER NOT NULL, created_at INTEGER NOT NULL);
CREATE INDEX judge_requests_at ON judge_requests(source, created_at);
