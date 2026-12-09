-- RC2 removes TikTok OAuth completely. Preserve fields still used by public
-- profile monitoring, then remove OAuth-only tables and credential columns.
ALTER TABLE creators
    ADD COLUMN IF NOT EXISTS last_polled_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS last_error TEXT;

-- The OAuth columns exist on RC1 databases, but not on fresh RC2 databases.
-- Use a catalog check so the same migration supports both upgrade paths.
DO $$
BEGIN
    IF EXISTS (
        SELECT 1 FROM information_schema.columns
        WHERE table_schema = current_schema()
          AND table_name = 'creators'
          AND column_name = 'tiktok_open_id'
    ) THEN
        -- RC1 stored a synthetic tt_<open_id> username, not the public handle.
        -- The real handle was never persisted, so retain these rows as disabled
        -- history and require explicit registration with the actual public name.
        UPDATE creators
        SET enabled = FALSE,
            next_poll_at = NULL,
            poll_lease_until = NULL,
            last_error = 'Legacy TikTok OAuth was removed; add the public TikTok username to resume monitoring.'
        WHERE tiktok_open_id IS NOT NULL;

        -- Queue only rows that were not OAuth-linked.
        UPDATE creators
        SET next_poll_at = NOW()
        WHERE enabled = TRUE
          AND next_poll_at IS NULL
          AND tiktok_open_id IS NULL;
    ELSE
        -- Fresh RC2 schema: all creators are public-profile registrations.
        UPDATE creators
        SET next_poll_at = NOW()
        WHERE enabled = TRUE
          AND next_poll_at IS NULL;
    END IF;
END
$$;

DROP TABLE IF EXISTS oauth_states;
ALTER TABLE creators
    DROP COLUMN IF EXISTS tiktok_open_id,
    DROP COLUMN IF EXISTS access_token_enc,
    DROP COLUMN IF EXISTS refresh_token_enc,
    DROP COLUMN IF EXISTS access_expires_at,
    DROP COLUMN IF EXISTS refresh_expires_at;
