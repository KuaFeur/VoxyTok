-- RC2 removes TikTok OAuth completely. Preserve fields still used by public
-- profile monitoring, then remove OAuth-only tables and credential columns.
ALTER TABLE creators
    ADD COLUMN IF NOT EXISTS last_polled_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS last_error TEXT;

-- Enabled RC1 OAuth creators may have no public polling schedule yet.
-- Queue them for public-profile discovery before removing their OAuth identity.
-- Disabled creators remain disabled and can be re-enabled by posting the
-- username to POST /api/v1/creators.
UPDATE creators
SET next_poll_at = NOW()
WHERE enabled = TRUE AND next_poll_at IS NULL;
DROP TABLE IF EXISTS oauth_states;
ALTER TABLE creators
    DROP COLUMN IF EXISTS tiktok_open_id,
    DROP COLUMN IF EXISTS access_token_enc,
    DROP COLUMN IF EXISTS refresh_token_enc,
    DROP COLUMN IF EXISTS access_expires_at,
    DROP COLUMN IF EXISTS refresh_expires_at;
