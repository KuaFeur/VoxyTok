# VoxyTok V1 release readiness

V1 means a self-hosted service that can monitor public TikTok profiles by username, detect newly published videos on a best-effort basis, deduplicate them durably, and deliver signed/retryable webhooks to one configured bot/application.

A successful CI run is necessary but does not prove that TikTok's public pages or third-party RSSHub instances are currently reachable, nor does it validate a real Pelican host. Keep those checks separate.

## Automated release gates

- [ ] Rust sources format successfully with rustfmt; compilation, unit tests, PostgreSQL 19 integration tests and strict Clippy pass on the exact release commit.
- [ ] Docker image builds from the committed `Cargo.lock`.
- [ ] Container smoke test starts embedded PostgreSQL 19, asserts the server major version, applies migrations, reaches `/readyz`, rejects unauthenticated API calls and accepts authenticated API calls. The same image's PostgreSQL 15→19 `pg_upgrade` copy path is tested with a disposable cluster.
- [ ] Release tags use semantic versioning (`v1.0.0`, `v1.0.0-rc.1`).
- [ ] The release workflow refuses to publish unless the exact commit has a successful CI run on `main`.
- [ ] Prerelease tags publish only their version tag and never overwrite stable `:latest`.
- [ ] The published image digest is recorded with the source commit and CI run.

## Public-profile monitoring acceptance

- [ ] Adding a username with or without `@` creates one monitored creator.
- [ ] Invalid handles are rejected; duplicate adds do not create duplicate creator rows.
- [ ] The first successful fetch establishes a baseline and never replays historical videos.
- [ ] A later publication is normalized and enters the durable outbox once.
- [ ] Repeated observations across direct TikTok and RSSHub adapters produce one event per creator/video ID.
- [ ] Undated feed entries are stored but never emitted as new publications.
- [ ] A delayed source result is evaluated against the subscription start time, not merely the last poll time.
- [ ] A 429 response honors `Retry-After`; host-wide cooldown prevents parallel creators from hammering the same upstream.
- [ ] A failed source falls through to another configured adapter; all-source failure leaves the creator monitored and schedules retry.
- [ ] Direct TikTok embed and server-rendered profile-page parsers run before the built-in 20-instance RSSHub fallback pool; at most one RSSHub instance is queried per creator poll and a host is not reused within five minutes.
- [ ] RSSHub is treated as a resilience fallback, not the low-latency path, because public RSSHub route caches may be several minutes old; direct TikTok retrieval remains first.
- [ ] Source and host cooldowns/rotation eligibility are loaded in batched database lookups rather than one query per RSSHub instance.
- [ ] Private, missing, challenge and malformed profiles do not silently become successful empty baselines.
- [ ] Poll leases recover after process termination and do not permanently strand creators.
- [ ] Real-profile testing records the ten-video embed window limitation, any missed publications, detection latency and source failure rates over a sustained window.

## LIVE-start monitoring acceptance

- [ ] A first observation of an already-active room that started before `monitoring_started_at` is silent.
- [ ] A room that starts at or after monitoring activation is detected on the first observation when TikTok exposes its room start timestamp; if the timestamp is absent from the status response, the public room-info fallback resolves it or the check retries without silently baselining.
- [ ] A transition from offline to LIVE emits exactly one `tiktok.live.started` event; repeated checks and process restarts do not duplicate it.
- [ ] A new room ID while the creator was previously LIVE is treated as a new session.
- [ ] An unchanged LIVE room does not call the secondary room-alive endpoint on every poll.
- [ ] A `webcast.tiktok.com` 403/429 cooldown does not suspend the primary `www.tiktok.com` status endpoint; a primary-host cooldown remains shared across creators.
- [ ] First-observation room-check and room-info failures preserve nested upstream error details so the correct host cooldown is recorded.
- [ ] Record actual LIVE start, detection and webhook receipt times over multiple sessions; calculate P50/P95 end-to-end latency and check-start queue delay. The internal 15-second polling target is not a real-time guarantee.
- [ ] Verify on a real public creator that TikTok's current API and embedded page shapes still parse correctly; test primary API, public LIVE page, profile room state and embed-state fallbacks separately.
- [ ] Confirm no API key, signing service, cookie or additional Egg variable is required for the built-in public acquisition paths.

## API and webhook acceptance

- [ ] `POST /api/v1/creators`, `GET /api/v1/creators` and `DELETE /api/v1/creators/{id}` behave as documented.
- [ ] All management routes require the bearer token; comparisons are constant-time after length validation.
- [ ] Duplicate event ingestion is idempotent at the database constraint.
- [ ] Webhooks include a stable `Idempotency-Key` and HMAC-SHA256 signature when a secret is configured.
- [ ] The receiver verifies HMAC against the raw request body and deduplicates the idempotency key.
- [ ] Non-2xx webhook responses retry with bounded backoff and eventually become inspectable terminal failures.
- [ ] A process restart recovers stale `processing` deliveries without losing pending events.
- [ ] A webhook timeout, invalid destination or DNS failure does not strand a delivery.
- [ ] Manual retry resets the delivery attempt budget and schedules immediate redelivery.

## Deployment and operations acceptance

- [ ] GHCR package is confirmed public for anonymous pulls, or authenticated registry pulls are configured on Wings.
- [ ] The Pelican Egg imports successfully and a fresh non-production instance starts with PostgreSQL 19.
- [ ] An existing PostgreSQL 15 cluster upgrades in copy mode, preserves application data and retains its original cluster for rollback.
- [ ] `PORT` matches the container listener and the host allocation/Nginx upstream.
- [ ] `VOXYTOK_DATA_DIR` and the actual PostgreSQL data directory (including a separate `POSTGRES_DATA_DIR`, if configured) persist across container replacement.
- [ ] A restart preserves creators, videos, delivery history and pending deliveries.
- [ ] A consistent PostgreSQL backup has been restored to a clean test instance and verified with `/readyz` and authenticated API calls.
- [ ] Logs expose enough context to diagnose polling, source cooldown, migration and webhook failures without leaking bearer tokens or webhook secrets.
- [ ] The Discord.js example can add a creator, receive a webhook and verify its signature.

## TikTok OAuth compatibility

Public username monitoring is the V1 product path and does not require TikTok developer credentials. TikTok OAuth routes, credentials and token storage are removed from V1.0.0. The database migration removes OAuth-only schema objects; legacy synthetic OAuth usernames are retained as disabled history and must be replaced with real public usernames before monitoring.

## Release decision

Do not describe V1 as production-validated until all automated gates and applicable deployment checks are green, plus a real public-profile monitoring test has completed. Do not claim guaranteed or real-time TikTok coverage: upstream public endpoints and RSSHub instances can rate-limit, change or become unavailable. This public-embed design is best-effort monitoring, not a complete archival feed.
