# Integration guide

VoxyTok is a webhook service, not a Discord plugin. One VoxyTok instance belongs to one consuming bot or application and sends events to that instance's single configured webhook destination.

## Add a TikTok profile

Your backend only needs the creator's public TikTok username. There is no creator OAuth, account linking, cookie collection, video submission or per-source setup.

```js
const response = await fetch(
  `${process.env.VOXYTOK_URL}/api/v1/creators`,
  {
    method: "POST",
    headers: {
      Authorization: `Bearer ${process.env.VOXYTOK_API_TOKEN}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify({ username: "@creator" }),
  },
);

if (!response.ok) {
  throw new Error(`VoxyTok returned ${response.status}`);
}

const creator = await response.json();
// Persist creator.id in your own database if you need to manage this subscription.
```

The first successful video lookup creates a baseline without replaying the creator's existing catalogue. For LIVE monitoring, an already-live creator is not replayed; however, if the first successful check observes a room whose TikTok start timestamp is at or after `monitoring_started_at`, its `tiktok.live.started` event is still emitted. If TikTok omits the room start timestamp, the first LIVE observation remains a silent baseline. Later detected LIVE starts are sent to your webhook.

## Inspect monitoring health

Your bot can display source-level health to its administrators:

```http
GET /api/v1/creators/CREATOR_UUID/sources
Authorization: Bearer YOUR_API_TOKEN
```

The response reports each configured adapter's state, last success/attempt, next retry, failure counters, latency and last error. An empty array means the monitor has not attempted that creator yet. This is useful for diagnosing rate limits and source outages without reading the VoxyTok container logs.

## Remove a profile

```http
DELETE /api/v1/creators/CREATOR_UUID
Authorization: Bearer YOUR_API_TOKEN
```

This removes monitoring state and associated event history.

## Verify webhook signatures

Use the raw request bytes. Parsing and re-serializing JSON before verification changes the bytes and invalidates the signature.

```js
import crypto from "node:crypto";

export function verifyVoxyTokSignature(rawBody, header, secret) {
  if (!header?.startsWith("sha256=")) return false;

  const received = Buffer.from(header.slice("sha256=".length), "hex");
  const expected = crypto
    .createHmac("sha256", secret)
    .update(rawBody)
    .digest();

  return received.length === expected.length
    && crypto.timingSafeEqual(received, expected);
}
```

For production, configure `WEBHOOK_SECRET` and reject unsigned requests.

## Delivery and idempotency

Webhook delivery is at-least-once. Persist each `Idempotency-Key` in your application's database. Check it before performing the side effect, and record successful processing. Return a successful 2xx response only after your application has accepted the event. Return a non-2xx response for transient failures so VoxyTok can retry. Both video and LIVE-start events use this same delivery contract. Safely acknowledge unsupported event types with 2xx after validating the webhook; otherwise VoxyTok will retry them.

## Discord.js example

See [examples/discord.js](../examples/discord.js/) for a minimal Discord.js v14 receiver example. The consuming bot owns its commands, permissions and channel presentation. The example handles both `tiktok.video.published` and `tiktok.live.started`. VoxyTok remains platform-agnostic.

## Detection expectations

V1.0.0 targets a 15-second polling cadence for both video publications and LIVE starts, with up to 32 concurrent creator checks per monitor. Both schedulers revisit their due queues every second. These are internal defaults; RC2 users do not need to add or edit Egg variables. LIVE checks use TikTok's public LIVE status endpoint and fall back to the public LIVE page when appropriate. Only `tiktok.live.started` is emitted: there are no LIVE-ended, chat, gift or viewer-count events. Shared host cooldowns and per-creator backoff reduce pressure after rate limits or access challenges. These are unofficial public web surfaces, not an official TikTok event API; upstream changes, queue backlog or outages can delay notifications, so 15 seconds is not a guaranteed end-to-end latency.
