-- LIVE monitoring is independent from video publication monitoring.
-- Reuse the durable webhook outbox while allowing non-video event payloads.
ALTER TABLE deliveries
    ALTER COLUMN video_id DROP NOT NULL;

ALTER TABLE deliveries
    DROP CONSTRAINT IF EXISTS deliveries_video_id_key;

CREATE UNIQUE INDEX IF NOT EXISTS deliveries_video_id_unique_idx
    ON deliveries (video_id)
    WHERE video_id IS NOT NULL;

ALTER TABLE deliveries
    ADD COLUMN IF NOT EXISTS event_payload JSONB;

DO $$
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'deliveries_exactly_one_payload_check'
          AND conrelid = 'deliveries'::regclass
    ) THEN
        ALTER TABLE deliveries
            ADD CONSTRAINT deliveries_exactly_one_payload_check
            CHECK (num_nonnulls(video_id, event_payload) = 1);
    END IF;
END
$$;

CREATE TABLE IF NOT EXISTS creator_live_states (
    creator_id UUID PRIMARY KEY REFERENCES creators(id) ON DELETE CASCADE,
    is_live BOOLEAN,
    room_id TEXT,
    last_checked_at TIMESTAMPTZ,
    next_check_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    lease_until TIMESTAMPTZ,
    consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    last_error TEXT,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

ALTER TABLE creator_live_states
    ADD COLUMN IF NOT EXISTS lease_until TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS creator_live_states_due_idx
    ON creator_live_states (next_check_at, updated_at);

CREATE TABLE IF NOT EXISTS live_events (
    id UUID PRIMARY KEY,
    creator_id UUID NOT NULL REFERENCES creators(id) ON DELETE CASCADE,
    platform_room_id TEXT NOT NULL,
    payload JSONB NOT NULL,
    detected_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (creator_id, platform_room_id)
);

CREATE INDEX IF NOT EXISTS live_events_detected_idx
    ON live_events (detected_at DESC);

ALTER TABLE deliveries
    ADD COLUMN IF NOT EXISTS live_event_id UUID;

DO $
BEGIN
    IF NOT EXISTS (
        SELECT 1 FROM pg_constraint
        WHERE conname = 'deliveries_live_event_id_fkey'
          AND conrelid = 'deliveries'::regclass
    ) THEN
        ALTER TABLE deliveries
            ADD CONSTRAINT deliveries_live_event_id_fkey
            FOREIGN KEY (live_event_id) REFERENCES live_events(id) ON DELETE CASCADE;
    END IF;
END
$;

CREATE UNIQUE INDEX IF NOT EXISTS deliveries_live_event_id_unique_idx
    ON deliveries (live_event_id)
    WHERE live_event_id IS NOT NULL;

