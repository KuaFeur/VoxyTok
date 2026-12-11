# VoxyTok V1 — test plan

This checklist is intended for the first real-world validation of a fresh, non-production VoxyTok instance. It does not require TikTok developer credentials.

## 1. Prepare a disposable Pelican instance

- Import `deploy/pelican/egg-voxytok.json`.
- Verify that `ghcr.io/kuafeur/voxytok:latest` can be pulled from the Wings host. GHCR packages are private by default when first published: if the pull returns `unauthorized`, either make the `voxytok` package public in GitHub → Packages → Package settings → Change visibility, or configure authenticated GHCR pulls on Wings.
- Create a new Pelican server; do not reinstall or modify an existing production instance.
- Allocate one TCP port and set `PORT` to the same port inside the container.
- Set a unique `API_TOKEN` (32+ random characters).
- Set a unique `POSTGRES_PASSWORD` (24–128 characters, letters/digits/underscore/hyphen).
- Set `WEBHOOK_URL` to the receiver's HTTPS endpoint and `WEBHOOK_SECRET` to the same 32+ character secret configured in the receiver.
- Persist `/home/container/data`. If `POSTGRES_DATA_DIR` is set, persist that actual database directory as well.
- Do not allocate or expose PostgreSQL port 5432.

For a fresh deployment, confirm the startup log reports `Using embedded PostgreSQL 19`. The first run must initialize a new PostgreSQL 19 cluster.

For an existing PostgreSQL 15 deployment, do not switch versions without a complete, stopped-cluster backup. The V1 entrypoint detects PostgreSQL 15 automatically and runs `pg_upgrade --check` followed by a copy-mode migration; no Egg variable or manual upgrade switch is required. Verify the logs show a successful migration and that the original cluster is retained as `postgres.pg15-backup` (or the matching sibling path when `POSTGRES_DATA_DIR` is customized). The migration needs free disk space for a second copy and is currently supported only from PostgreSQL 15.

Start the server and wait for readiness:

```bash
curl --fail --show-error https://YOUR-TEST-HOST/readyz
```

Expected: HTTP 200 and `"status":"ready"`.

## 2. Verify API authentication and creator management

Set the test instance URL and token in a protected shell:

```bash
export VOXYTOK_URL='https://YOUR-TEST-HOST'
read -rsp 'VoxyTok API token: ' VOXYTOK_API_TOKEN; echo
```

Unauthenticated access must fail:

```bash
curl -sS -o /dev/null -w '%{http_code}
' "$VOXYTOK_URL/api/v1/creators"
```

Expected: `401`.

Create a creator (replace the username with a public profile you are allowed to monitor):

```bash
curl --fail --show-error \
  -H "Authorization: Bearer $VOXYTOK_API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d '{"username":"@creator"}' \
  "$VOXYTOK_URL/api/v1/creators"
```

Expected: HTTP 201, normalized username without `@`, a UUID and a scheduled `next_poll_at`. Repeating the request for the same username must return the same creator ID rather than creating a duplicate.

List creators and copy the returned `id`:

```bash
curl --fail --show-error \
  -H "Authorization: Bearer $VOXYTOK_API_TOKEN" \
  "$VOXYTOK_URL/api/v1/creators"
```

Inspect per-source monitoring state:

```bash
export CREATOR_ID='UUID-FROM-THE-RESPONSE'
curl --fail --show-error \
  -H "Authorization: Bearer $VOXYTOK_API_TOKEN" \
  "$VOXYTOK_URL/api/v1/creators/$CREATOR_ID/sources"
```

An empty list means no source has attempted this creator yet. After the next polling cycle, expect source entries with attempt/success timestamps or a classified error and retry time. A source error is not by itself a service failure if another adapter succeeds or a retry is scheduled.

## 3. Verify webhook signature and durable delivery without waiting for TikTok

This authenticated test event exercises the outbox, HTTP delivery, HMAC signature and receiver. It does not prove that TikTok retrieval works. Generate the test identifiers once and reuse them unchanged when repeating the request to verify deduplication.

```bash
export TEST_VIDEO_ID="voxytok-v1-test-$(date +%s)"
export TEST_PUBLISHED_AT="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

curl --fail --show-error -X POST \
  -H "Authorization: Bearer $VOXYTOK_API_TOKEN" \
  -H 'Content-Type: application/json' \
  -d "{
    \"creator_id\": \"$CREATOR_ID\",
    \"platform_video_id\": \"$TEST_VIDEO_ID\",
    \"published_at\": \"$TEST_PUBLISHED_AT\",
    \"payload\": {
      \"event\": \"tiktok.video.published\",
      \"provider\": \"manual_test\",
      \"creator\": {\"username\": \"test_creator\", \"display_name\": \"VoxyTok test\"},
      \"video\": {
        \"id\": \"manual-test\",
        \"title\": \"VoxyTok V1 webhook test\",
        \"description\": \"Synthetic event to validate delivery and signature\",
        \"url\": \"https://www.tiktok.com/\"
      }
    }
  }" \
  "$VOXYTOK_URL/api/v1/events"
```

Expected: HTTP 202 and `duplicate:false`. The configured receiver should accept the signed request and show the test notification. Repeat the exact same curl command without regenerating `TEST_VIDEO_ID` or `TEST_PUBLISHED_AT`: expect HTTP 200 and `duplicate:true`, with no second delivery.

Inspect delivery state:

```bash
curl --fail --show-error \
  -H "Authorization: Bearer $VOXYTOK_API_TOKEN" \
  "$VOXYTOK_URL/api/v1/events"
```

A delivered event should show `delivery.status = "delivered"`. If the receiver is temporarily unavailable, expect retries and an inspectable error; after the retry limit, the delivery can be manually rescheduled with `POST /api/v1/events/{delivery_id}/retry`.

## 4. Verify real TikTok monitoring

1. Add a real public profile and wait for at least one polling cycle.
2. Confirm its first successful fetch establishes a baseline without sending old videos.
3. Publish a new public video on a test creator account you control, or wait for a new publication from the selected profile.
4. Record publication time, detection time, selected source and webhook receipt time.
5. Check `GET /api/v1/creators/{id}/sources` and `GET /api/v1/events`.
6. Repeat over a sustained window and note source outages, rate limits, missed publications and detection latency.

Do not treat the initial baseline as a new-video notification. TikTok's public embed path exposes only a limited recent-video window; a burst of more than ten videos between successful observations can be missed. RSSHub instances are intermediaries over public TikTok pages, not independent official TikTok APIs. Monitoring is best-effort, not guaranteed real-time or complete archival.

## 5. Verify LIVE-start monitoring

Use a public test creator account that you control and can start a LIVE on.

1. Use the built-in 15-second LIVE polling cadence and 32 concurrent checks; no LIVE Egg variables should be configured.
2. Start a TikTok LIVE on the test account, then add that creator through the normal `POST /api/v1/creators` flow. No additional LIVE subscription or bot-side setting is required.
3. Confirm the first successful LIVE check records the active room silently and sends no start notification when the room began before monitoring was enabled.
4. In a separate run, register an offline creator immediately before its scheduled first check, start a LIVE before that check completes, and confirm the first observation emits one start event when TikTok provides a start timestamp at or after monitoring activation.
5. End that LIVE; confirm no webhook is emitted for the end.
6. Start a new TikTok LIVE and record the actual start time.
7. Confirm exactly one `tiktok.live.started` webhook is received with the expected creator username, room ID and public LIVE URL.
8. Keep the same LIVE running through several status checks. Confirm no duplicate start notification is sent for that room ID.
9. Restart VoxyTok while that same LIVE is still active. Confirm the persisted room state prevents a second notification.
10. End the test LIVE and start a later session. Confirm the new room ID produces one new start notification. VoxyTok does not send an event when the previous LIVE ends.
11. Record the LIVE start time, detection time, webhook receipt time and observed latency. Repeat with multiple creators and over a sustained test window.
12. During a controlled test, inspect logs and verify that a `www.tiktok.com` rate limit pauses primary LIVE checks, while a `webcast.tiktok.com` rate limit pauses only secondary room confirmation and does not stop primary status checks.
13. Keep the same LIVE room running through repeated checks. Confirm the primary status endpoint is queried each cycle but the secondary room-alive endpoint is called only for a newly observed or changed room, and is skipped while its host cooldown is active.
14. Simulate a stalled upstream on a disposable test instance. Confirm the primary status request and public-page fallback each time out after five seconds rather than occupying a worker for the full HTTP client timeout.
15. Run a synthetic scheduler/load test with 100, 500 and 1,000 monitored creators. Record completed checks per second, oldest due-creator queue age, P50/P95 check-start delay, request failures and 429 frequency. Do not use production TikTok endpoints for an artificial high-volume load test.
16. On a disposable instance, block or simulate failure of the primary `/api-live/user/room/` request and the `/@username/live` page separately. Confirm the public-profile fallback parses `__DEFAULT_SCOPE__/webapp.user-detail/userInfo/user.roomId`, then the final embed fallback parses `__FRONTITY_CONNECT_STATE__` / `userInfo.user.roomId`. Both candidates must be verified with `webcast.tiktok.com/webcast/room/check_alive/`; never treat a stale/non-zero room ID as LIVE without a positive room-alive response. For a first observation, confirm that a positive room-alive check is followed by `/webcast/room/info` and that its `create_time`/`createTime` is parsed before the start event is evaluated against `monitoring_started_at`. If room info is unavailable, the check must fail and retry rather than silently marking an un-timestamped active room as already live.

A LIVE that starts and ends entirely between polling checks may be missed. Do not claim real-time guarantees from the configured interval alone.

## 6. Verify persistence and recovery

1. Add a creator and deliver at least one synthetic webhook event.
2. Stop and start the Pelican server without reinstalling it.
3. Confirm the creator, source state and delivery history remain present.
4. Take a consistent backup while PostgreSQL is stopped.
5. Restore that backup into a separate disposable test instance with the same database configuration.
6. Confirm `/readyz`, authenticated creator listing and event history work after restore.

Never test restore by overwriting the production data directory.

## 7. Acceptance record

- [ ] Fresh Pelican Egg import succeeds.
- [ ] Fresh runtime reports PostgreSQL 19.
- [ ] PostgreSQL 15 to 19 copy-mode upgrade passes on a disposable cluster, retains the original cluster and preserves application data.
- [ ] Container starts and `/readyz` returns HTTP 200.
- [ ] Unauthenticated API returns 401.
- [ ] Creator add is idempotent.
- [ ] Source status is visible and retry state is coherent.
- [ ] Synthetic webhook is received with valid HMAC.
- [ ] Duplicate event does not create a second outbox delivery.
- [ ] Webhook retry succeeds after a temporary receiver failure.
- [ ] Real public TikTok profile baseline succeeds.
- [ ] A later real publication reaches the webhook.
- [ ] A creator already live on first registration is recorded silently, without a false start notification.
- [ ] A real LIVE start reaches the webhook as `tiktok.live.started`.
- [ ] The same LIVE room produces no duplicate notification after repeated checks or service restart.
- [ ] A later LIVE session produces one new start notification.
- [ ] LIVE detection latency is measured across multiple test sessions.
- [ ] Scheduler throughput and queue delay are measured at 100, 500 and 1,000 creators.
- [ ] Rate-limit cooldown is scoped to the blocked TikTok host; a blocked secondary room-check host does not suspend primary LIVE status checks.
- [ ] An unchanged LIVE room does not trigger a secondary room-alive request on every poll.
- [ ] Stalled primary and fallback requests are bounded by the five-second timeout.
- [ ] Restart preserves creators and delivery history.
- [ ] Backup restore succeeds on a separate disposable instance.

V1 should be called production-validated only after the real-profile, webhook, Pelican persistence and restore checks above have been completed.
