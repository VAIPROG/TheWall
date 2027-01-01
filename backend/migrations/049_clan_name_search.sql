-- no-transaction
-- Substring ILIKE cannot use the existing name btree. pg_trgm is installed by 045.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_clans_name_trgm
    ON clans USING gin (name gin_trgm_ops);
