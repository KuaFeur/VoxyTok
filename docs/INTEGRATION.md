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

The first successful video lookup creates a baseline without replaying the creator's existing catalogue. For LIVE monitoring, a room that started before `monitoring_started_at` is not replayed; however, if the first successful check observes a room whose TikTok start timestamp is at or after monitoring activation, its `tiktok.live.started` event is emitted. If the status response omits the start timestamp, VoxyTok tries TikTok's public room-info endpoint. If the timestamp still cannot be resolved, the check fails and retries rather than silently baselining an unknown start time. Later detected LIVE starts are sent to your webhook.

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

V1.0.1 retains a 15-second polling target for video publications and LIVE starts, with up to 32 concurrent creator checks per monitor. Both schedulers revisit their due queues every second. These are internal defaults; RC2 users do not need to add or edit Egg variables. Video discovery tries the direct TikTok embed and server-rendered profile page before a built-in pool of 20 public RSSHub-compatible instances; at most one RSSHub instance is queried per creator poll, and an instance is not reused for five minutes. RSSHub's public route cache can be several minutes old, so it is a resilience fallback rather than the low-latency path. LIVE checks use TikTok's public status endpoint, public LIVE page, profile room state and embed state as fallbacks. A new or changed room is confirmed through the public room-alive endpoint; an unchanged room skips that secondary request. Cooldowns are scoped independently to TikTok's main web and Webcast hosts. Only `tiktok.live.started` is emitted: there are no LIVE-ended, chat, gift or viewer-count events. These are unofficial public web surfaces, not an official TikTok event API; upstream changes, queue backlog or outages can delay notifications, so 15 seconds is not a guaranteed end-to-end latency.
