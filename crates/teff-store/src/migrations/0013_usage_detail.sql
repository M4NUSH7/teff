-- 0013_usage_detail: per-call detail for /stats (03-tui/05-stats). Rows before it read with these defaults.
ALTER TABLE usage_log ADD COLUMN agent_type TEXT;
ALTER TABLE usage_log ADD COLUMN outcome TEXT NOT NULL DEFAULT 'ok' CHECK (outcome IN ('ok','failed','cancelled'));
ALTER TABLE usage_log ADD COLUMN error_kind TEXT;
ALTER TABLE usage_log ADD COLUMN retries INTEGER NOT NULL DEFAULT 0;
ALTER TABLE usage_log ADD COLUMN ttft_ms INTEGER;
ALTER TABLE usage_log ADD COLUMN fallback INTEGER NOT NULL DEFAULT 0;
ALTER TABLE usage_log ADD COLUMN cost_uncached_usd REAL;
CREATE INDEX usage_log_created ON usage_log(created_at);
