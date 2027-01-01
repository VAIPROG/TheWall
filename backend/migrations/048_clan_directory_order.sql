-- no-transaction
-- Default directory order for both public and staff views, including tied dates.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_clans_directory_order
    ON clans (created_at DESC, id ASC);
