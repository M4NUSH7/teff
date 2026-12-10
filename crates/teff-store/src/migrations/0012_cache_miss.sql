-- 0012_cache_miss: why a call with caching on read nothing from the cache (01-providers/05-cache-config).
ALTER TABLE usage_log ADD COLUMN cache_miss TEXT
  CHECK (cache_miss IN ('tools_changed','system_changed','expired','too_short','not_cached','compacted','other'));
