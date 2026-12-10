ALTER TABLE laya_answers ADD COLUMN judge TEXT NOT NULL DEFAULT 'laya' CHECK (judge IN ('remote','laya','fallback'));
ALTER TABLE laya_answers ADD COLUMN judge_model TEXT;
ALTER TABLE laya_answers ADD COLUMN context_sha TEXT;
ALTER TABLE laya_answers ADD COLUMN latency_ms INTEGER;
UPDATE laya_answers SET judge='fallback' WHERE checkpoint='none';
