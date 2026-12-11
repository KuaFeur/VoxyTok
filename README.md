# VoxyTok

**TikTok public profile monitoring for bots and applications.**

VoxyTok is a self-hosted Rust service that monitors public TikTok profiles and forwards newly detected videos and LIVE-start events to one configured webhook. A creator is added by username only: no TikTok OAuth, account linking, cookie, manual video submission or user-side source setup.

## Design

**One VoxyTok instance = one bot/application.**

- Generic HTTP API and webhook; no Discord dependency.
- PostgreSQL 19 is the default durable source of truth; Redis is not required. Existing PostgreSQL 15 clusters are detected and migrated automatically in copy mode; the original cluster is retained for rollback.
- One configured webhook destination per instance.
- RSS/Atom is an internal acquisition mechanism only; consuming bots never need to read RSS.
- Video and LIVE monitoring run independently and share the durable webhook outbox.
- PostgreSQL deduplication prevents duplicate video and LIVE-room notifications.

## How it works

```mermaid
flowchart TD
    A[Public TikTok username] --> B[Video monitor]
    A --> C[LIVE status monitor]
    B --> D[Video event]
    C --> E[LIVE start event]
    D --> F[PostgreSQL deduplication and outbox]
    E --> F
    F --> G[Signed webhook]
    G --> H[One attached bot or application]
```

1. Your bot calls `POST /api/v1/creators` with `{"username":"@creator"}`.
2. VoxyTok schedules a first public-profile lookup.
3. The first successful video lookup establishes a baseline; historical videos are not replayed. On the first LIVE check, an already-live creator remains silent, while a LIVE whose TikTok start timestamp is at or after monitoring activation can still produce its start event.
4. Later video discoveries and observed LIVE starts are normalized, deduplicated and queued.
5. VoxyTok sends signed webhook events to the one destination configured for this instance. Video and LIVE-start events have separate monitors and event types.

## Acquisition and rate limits

The initial retrieval paths are two direct TikTok parsers (the embed page and the server-rendered profile page) plus a built-in pool of 20 public RSSHub-compatible RSS/Atom instances, with any existing `RSSHUB_BASE_URLS` entries added automatically. The two direct parsers use distinct public page renderings but share TikTok's upstream and host-wide cooldown. RSSHub's TikTok route also reads TikTok's public embed page, so RSSHub instances are separate intermediaries/caches rather than independent underlying TikTok data providers. RSSHub's default route-cache expiry is five minutes, so the RSSHub pool is a resilience fallback, not the low-latency path; direct TikTok retrieval remains first. Per creator, at most one RSSHub instance is queried per polling cycle; an instance is not reused for five minutes. Each source has independent health state, cooldown, retry schedule and error classification. The scheduler respects `Retry-After`, applies backoff, rotates away from failed hosts and avoids hammering recently used instances.

No public TikTok source is unlimited or guaranteed. TikTok can change page structures, rate-limit automated requests, challenge traffic or make a profile unavailable. VoxyTok reports degraded acquisition and retries later; it does not rotate identities, evade CAPTCHAs or bypass access controls.

Video and LIVE monitoring both use an internal 15-second polling target, with up to 32 concurrent lookups per monitor. Polling cadence and concurrency are built into the application; RC2 users do not need to add or edit any Egg variable. LIVE cadence and concurrency are built into the application. VoxyTok emits only `tiktok.live.started` for LIVE activity; it does not emit LIVE-ended, chat, gift, like or viewer-count events. These are best-effort public web checks, not an official real-time push subscription or latency guarantee. Actual latency depends on creator count, source response times and TikTok rate limits.

## Features

- Username-only public creator onboarding.
- Multiple acquisition adapters behind one normalized interface.
- Direct TikTok embed and server-rendered profile-page parsers, plus 20 built-in public RSSHub-compatible fallback instances with automatic per-creator five-minute source rotation.
- Per-source health counters, latency, cooldown and failure backoff.
- Initial synchronization baseline with no historical replay.
- PostgreSQL video and LIVE-room deduplication with a shared durable webhook outbox.
- Separate LIVE-start monitor with shared TikTok-host cooldowns and per-creator retry backoff.
- `tiktok.live.started` webhook; no LIVE-ended or chat activity events.
- HMAC-SHA256 webhook signatures, stable idempotency keys and retry recovery.
- Rust API, Docker image and Pelican/Pterodactyl Egg with embedded PostgreSQL.

## Container image

`ghcr.io/kuafeur/voxytok:latest`

Persist `VOXYTOK_DATA_DIR` across restarts and upgrades. It contains application data and, by default, the embedded PostgreSQL cluster. If `POSTGRES_DATA_DIR` is set, persist that actual PostgreSQL path separately as well.

The main-branch workflow publishes `:latest` only after Rust checks, the container build and embedded-PostgreSQL/API smoke tests pass. A version tag is published only when the exact commit already has a successful main-branch CI run. Prerelease tags such as `v1.0.0-rc.2` never replace stable `:latest`. For production, verify the source commit and successful CI run, then pin the corresponding immutable image digest. See the [Pelican deployment and rollback runbook](docs/DEPLOYMENT.md).

## Quick start

1. Deploy the container and persist `VOXYTOK_DATA_DIR` and the actual PostgreSQL data directory if `POSTGRES_DATA_DIR` is configured.
2. Configure `API_TOKEN`, `POSTGRES_PASSWORD`, `WEBHOOK_URL` and `WEBHOOK_SECRET`.
3. Start adding creators with `POST /api/v1/creators` and a username.
4. Receive `tiktok.video.published` and `tiktok.live.started` events at the configured webhook.

TikTok OAuth has been removed completely: no developer credentials, account linking, callback routes or stored OAuth tokens. Video monitoring uses public-profile acquisition; LIVE starts use a separate public LIVE-status monitor.

## API overview

All `/api/v1/*` routes require `Authorization: Bearer <API_TOKEN>`.

| Method | Endpoint | Purpose |
| --- | --- | --- |
| `POST` | `/api/v1/creators` | Add a public TikTok username |
| `GET` | `/api/v1/creators` | List monitored creators |
| `GET` | `/api/v1/creators/{id}/sources` | Inspect source health, cooldowns and retry state |
| `DELETE` | `/api/v1/creators/{id}` | Stop monitoring and delete creator data |
| `GET` | `/api/v1/events` | Inspect events and delivery states |
| `POST` | `/api/v1/events` | Internal normalized event ingestion |
| `POST` | `/api/v1/events/{id}/retry` | Retry a webhook delivery |
| `GET` | `/healthz` | Liveness |
| `GET` | `/readyz` | PostgreSQL readiness |

See [API reference](docs/API.md), [OpenAPI specification](docs/openapi.yaml), [integration guide](docs/INTEGRATION.md), [V1 test plan](docs/TESTING_V1.md) and [deployment runbook](docs/DEPLOYMENT.md).

## Development status

The VoxyTok `V1.0.0` branch is under development; `main` remains the RC2 release line. The main-branch CI validates Rust formatting, compilation, unit tests and Clippy, builds the container, smoke-tests embedded PostgreSQL and the HTTP API, then publishes `ghcr.io/kuafeur/voxytok:latest` to GHCR. A version tag is published only when that exact commit already has a successful main-branch CI run. Prerelease tags such as `v1.0.0-rc.1` do not replace stable `:latest`.

## License

Apache-2.0. See [LICENSE](LICENSE).
