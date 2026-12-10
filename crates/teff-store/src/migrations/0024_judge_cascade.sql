-- 24/01: what the reviewer cascade did with an answer (W32 05). All nullable; no CHECK change.
-- first_probabilities: the judge's own probabilities (JSON) for an answer served by the remote tier.
-- cascade: 'reviewer' when the reviewer resolved it, 'unresolved' when it was sent and not resolved.
-- reviewer_model: the reviewer's model when it was asked.
ALTER TABLE laya_answers ADD COLUMN first_probabilities TEXT;
ALTER TABLE laya_answers ADD COLUMN cascade TEXT;
ALTER TABLE laya_answers ADD COLUMN reviewer_model TEXT;
