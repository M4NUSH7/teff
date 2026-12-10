-- 24/03: trust, verify state and validity of memories (S2). Times are Unix milliseconds.
ALTER TABLE memories ADD COLUMN trust TEXT NOT NULL DEFAULT 'model' CHECK (trust IN ('user','harness','model','imported'));
ALTER TABLE memories ADD COLUMN verify TEXT NOT NULL DEFAULT 'unchecked' CHECK (verify IN ('verified','unverified','stale','unchecked'));
ALTER TABLE memories ADD COLUMN valid_from INTEGER;
ALTER TABLE memories ADD COLUMN valid_to INTEGER;

-- Backfill: an ALTER default cannot be the created time, so valid_from comes from created_at.
UPDATE memories SET valid_from = created_at WHERE valid_from IS NULL;
-- Init rows (sources hold 'init') and compiled rows are the model's.
UPDATE memories SET trust = 'model', verify = 'unchecked'
  WHERE EXISTS (SELECT 1 FROM json_each(memories.sources) WHERE value = 'init');
-- Rows with no sources and no origin were written by a user edit.
UPDATE memories SET trust = 'user'
  WHERE sources = '[]' AND origin IS NULL;
-- Rows another project exported (origin set; the store writes origin only on import) wait for /memory accept.
UPDATE memories SET trust = 'imported'
  WHERE origin IS NOT NULL AND origin <> ''
    AND NOT EXISTS (SELECT 1 FROM json_each(memories.sources) WHERE value = 'init');
