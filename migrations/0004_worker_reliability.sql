ALTER TABLE creators
    ADD COLUMN IF NOT EXISTS next_poll_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS poll_failures INTEGER NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS last_polled_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS last_error TEXT;
ALTER TABLE deliveries
    ADD COLUMN IF NOT EXISTS processing_started_at TIMESTAMPTZ;
-- Public polling indexes are created by migration 0006. Avoid dropping and
-- rebuilding indexes on every application startup.
CREATE INDEX IF NOT EXISTS deliveries_stale_processing_idx
    ON deliveries (processing_started_at)
    WHERE status = 'processing';
