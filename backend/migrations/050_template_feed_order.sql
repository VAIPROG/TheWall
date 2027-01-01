-- no-transaction
-- V3 template browsing orders by creation time with a UUID tie-breaker.
-- Keep all scopes: visibility is computed per viewer, including co-editors.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_templates_feed_order
    ON templates (created_at DESC, id DESC);
