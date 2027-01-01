-- no-transaction
-- Only pending templates participate in the oldest-first moderation queue.
CREATE INDEX CONCURRENTLY IF NOT EXISTS idx_templates_pending_review
    ON templates (created_at ASC, id ASC) WHERE status = 'pending';
