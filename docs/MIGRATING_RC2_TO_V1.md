# Migrate a bot from VoxyTok RC2 to V1.0.1

V1.0.0 introduced the `tiktok.live.started` event while preserving existing video notifications. V1.0.1 keeps that same API and webhook contract and improves public LIVE/video source reliability. It adds no API key, Egg variable, or database migration. The PostgreSQL and bot-integration procedure below remains the same for V1.0.1.

## Database and embedded PostgreSQL upgrade

V1.0.0 uses PostgreSQL 19 for fresh installations. RC2 instances that currently use PostgreSQL 15.20 must not start the PostgreSQL 19 binary against the old data directory directly.

For an existing PostgreSQL 15 instance:

1. Stop VoxyTok and take a complete, consistent backup of the application data directory and the actual PostgreSQL data directory.
2. Update the container image to the V1.0.1 image and preserve all volume mounts and secrets.
3. Start the V1 image. The entrypoint detects the PostgreSQL 15 cluster automatically; no Egg variable or manual upgrade switch is required.
4. The entrypoint runs `pg_upgrade --check`, then performs a copy-mode upgrade from PostgreSQL 15 to 19. It never uses hard links.
5. The original cluster is retained beside the new cluster as `postgres.pg15-backup` (or the matching sibling path when `POSTGRES_DATA_DIR` is customized).
6. Verify `/readyz`, API access, logs and webhook delivery.

The migration requires free disk space for a second copy of the database. The automated path currently supports PostgreSQL 15 only; other source major versions must not be forced through this migration. Keep both the external backup and retained old cluster until the upgrade is accepted.

## What changes in the consuming bot?

A bot that already receives `tiktok.video.published` does not need a new VoxyTok instance, a new API token, a new webhook URL, or a new creator registration.

It only needs to recognize the additional event type. If the existing receiver assumes every webhook contains a `video` object, update its event dispatch before accessing event-specific fields.

## Event contract

### Existing video event

The `tiktok.video.published` event and its payload are unchanged.

### New LIVE start event

VoxyTok emits one event when it detects that a monitored creator has entered a new LIVE room:

```json
{
  "event": "tiktok.live.started",
  "provider": "tiktok_live_public_status",
  "creator": {
    "id": "CREATOR_UUID",
    "username": "creator"
  },
  "live": {
    "id": "LIVE_ROOM_ID",
    "url": "https://www.tiktok.com/@creator/live",
    "started_at": "2026-12-11T14:30:00Z"
  }
}
```

`live.started_at` may be `null` when TikTok does not expose a start timestamp. The room ID is the stable session identifier used for deduplication.

There are deliberately no `tiktok.live.ended`, chat, gift, like or viewer-count events in V1.0.0.

## Minimal JavaScript migration

Before V1.0.0, many receivers only handled video events:

```js
if (event.event === "tiktok.video.published") {
  await notifyVideo(event.video, event.creator);
}
```

Add a separate branch for LIVE starts:

```js
switch (event.event) {
  case "tiktok.video.published":
    await notifyVideo(event.video, event.creator);
    break;

  case "tiktok.live.started":
    await notifyLiveStarted(event.live, event.creator);
    break;

  default:
    // Ignore event types this bot does not support yet.
    break;
}
```

Example Discord notification:

```js
async function notifyLiveStarted(live, creator) {
  const username = creator.username;
  const embed = new EmbedBuilder()
    .setTitle(`🔴 @${username} is LIVE`)
    .setDescription("This creator just started a TikTok LIVE.")
    .setURL(live.url);

  if (live.started_at) {
    embed.setTimestamp(new Date(live.started_at));
  }

  await notificationChannel.send({ embeds: [embed] });
}
```

The repository's `examples/discord.js/index.js` contains a complete receiver example with both event branches.

## Signature, retries and idempotency

No webhook transport changes are required:

- Keep the same `WEBHOOK_URL` and `WEBHOOK_SECRET`.
- Verify `X-VoxyTok-Signature` against the exact raw request body.
- Keep using `Idempotency-Key` as the durable receipt key.
- Continue returning a 2xx response only after the event has been accepted.
- Keep deduplicating webhook receipts before performing Discord side effects.

Video and LIVE events share the same durable outbox, signing, retry and delivery behavior. A LIVE room generates one stable idempotency key.

## Deployment and compatibility

1. Deploy VoxyTok V1.0.0. Its startup migration adds the LIVE state and event tables and extends the existing delivery outbox.
2. Keep the existing bot API token and webhook configuration.
3. Add the `tiktok.live.started` handler to the consuming bot.
4. Restart the bot and VoxyTok service.
5. Verify that video events still work and that a public test creator's next LIVE start produces one notification.

The existing creator subscriptions and video history are preserved by the migration. Do not delete and re-add creators just to enable LIVE monitoring.

A bot that does not implement the new event may ignore it and continue processing video notifications. However, a receiver that rejects unknown event types with a non-2xx response will cause VoxyTok to retry the LIVE event until it reaches its delivery retry limit; update such receivers to acknowledge unsupported event types after safely validating the webhook.

## Detection expectations

LIVE status monitoring is independent from video polling. Both monitors target a 15-second polling cadence, with up to 32 concurrent lookups per monitor. LIVE cadence and concurrency are internal defaults; no new Egg variables are required. Both polling cadences are internal defaults; no polling Egg variables are required or read. This is an upstream check interval, not an end-to-end latency guarantee.

The monitor uses TikTok's public LIVE status endpoint and falls back to the public LIVE page when the API lookup fails for a retryable/non-rate-limit reason. TikTok rate limits and access challenges trigger a shared host cooldown; unknown or malformed statuses are never interpreted as offline.

The status endpoints are unofficial public web surfaces and can change. TikTok does not provide a public, universal webhook for arbitrary creators starting a LIVE, so missed or delayed detection remains possible during upstream outages or between polling checks.


### Rollback using the retained PostgreSQL 15 cluster

After the migration, the original PostgreSQL 15 data directory is kept as a sibling `*.pg15-backup`. If V1.0.0 must be rolled back, stop the server, preserve the PostgreSQL 19 directory for diagnosis, move it aside, rename the retained PostgreSQL 15 backup to the original `PGDATA` path, restore the previous RC2 image digest. This restores the exact pre-upgrade database state and loses database changes made after the migration; reconcile them from the preserved PostgreSQL 19 copy before finalizing rollback. The backup path is a sibling of the configured `POSTGRES_DATA_DIR`.
