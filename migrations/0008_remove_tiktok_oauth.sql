-- RC2 removes TikTok OAuth completely. Preserve fields still used by public
-- profile monitoring, then remove OAuth-only tables and credential columns.
ALTER TABLE creators
    ADD COLUMN IF NOT EXISTS last_polled_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS last_error TEXT;

-- RC1 OAuth onboarding stored a synthetic username derived from open_id
-- (tt_<open_id without hyphens>), not the creator's public TikTok handle.
-- The OAuth response only stored open_id and display_name, so the real handle
-- cannot be reconstructed safely. Preserve these rows as disabled history and
-- require the operator to add each real public username explicitly.
UPDATE creators
SET enabled = FALSE,
    next_poll_at = NULL,
    poll_lease_until = NULL,
    last_error = 'Legacy TikTok OAuth was removed; add the public TikTok username to resume monitoring.'
WHERE tiktok_open_id IS NOT NULL;

-- Queue enabled public-profile creators that do not yet have a schedule.
UPDATE creators
SET next_poll_at = NOW()
WHERE enabled = TRUE
  AND next_poll_at IS NULL
  AND tiktok_open_id IS NULL;
DROP TABLE IF EXISTS oauth_states;
ALTER TABLE creators
    DROP COLUMN IF EXISTS tiktok_open_id,
    DROP COLUMN IF EXISTS access_token_enc,
    DROP COLUMN IF EXISTS refresh_token_enc,
    DROP COLUMN IF EXISTS access_expires_at,
    DROP COLUMN IF EXISTS refresh_expires_at;
