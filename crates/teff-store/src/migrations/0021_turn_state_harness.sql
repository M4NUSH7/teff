-- 0021_turn_state_harness: harness controls that differed from default for each turn, as JSON (ADR 0030).
ALTER TABLE turn_state ADD COLUMN harness TEXT NOT NULL DEFAULT '{}';
