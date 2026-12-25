# Notifications and integrations

Route camera detections and recorder health outages to your browser, Pushover, webhooks, bounded mobile push signaling, or an MQTT 5 broker. Administrators configure rules and brokers in **Settings** (`/settings#notifications` and `/settings#integrations`).

Camera and storage workers emit transitions only after committing state and never perform provider or broker I/O. A slow or unreachable integration cannot disrupt camera ingest, recording, event storage, health projection, or other channels.

## Channels and runtimes at a glance

| Channel / runtime           | UI location                                                                             | Capability gate                   | Status                                  | Key boundary                                                                                                                                 |
| --------------------------- | --------------------------------------------------------------------------------------- | --------------------------------- | --------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| **Browser alerts & inbox**  | **Settings → Notifications**                                                            | `keeppeek.rules.v1`               | Available                               | Process-local per-principal inbox. Desktop popups require browser permission and an open frontend.                                           |
| **Push (Pushover)**         | **Settings → Notifications** (**Push**)                                                 | `keeppeek.rules.v1`               | Available                               | HTTPS Pushover Messages API, write-only secrets in `secrets.toml`, JPEG `<= 4 MiB`, priority `-2..2`.                                        |
| **Keeppeek Service**        | **Settings → Notifications** (**Keeppeek Service** + **Bounded mobile push signaling**) | `keeppeek.cloud-notifications.v1` | Optional (off by default)               | Ed25519 exact 109-byte binary or bearer relay `<= 256`-byte JSON wake signal. Zero metadata or media sent. Durable `cloud-notifications.db`. |
| **Webhook**                 | **Settings → Notifications** (**Webhook**)                                              | `keeppeek.rules.v1`               | Available                               | 5 s timeout, zero redirects, no custom headers, no URL credentials. Enriched follow-up POST is opt-in.                                       |
| **Forwarder (rule action)** | **Settings → Notifications** (**Forwarder**)                                            | `keeppeek.rules.v1`               | **Unavailable (`channel_unavailable`)** | Visible in the rule editor, but fails as `channel_unavailable`. **Not** the MQTT forwarder.                                                  |
| **MQTT 5 event forwarder**  | **Settings → Integrations**                                                             | `keeppeek.mqtt-forwarder.v1`      | Available                               | Separate MQTT 5 runtime (no 3.1/3.1.1 fallback). JSON snapshots (`schema_version = 1`), metadata only.                                       |
| **Apple HomeKit export**    | **Settings → Integrations**                                                             | `keeppeek.homekit.v1`             | Available                               | Pure-Rust local HAP IP camera accessories on macOS, Linux, and Windows. Zero FFmpeg, explicit opt-in.                                        |

## Video walkthrough

Watch configuring notification rules, Pushover, bounded Keeppeek Service mobile push signaling, and MQTT 5 forwarder health in **Settings**:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.notifications-mqtt.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.notifications-mqtt.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.notifications-mqtt.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.notifications-mqtt.mp4">Download the notifications and MQTT setup demo</a>.
</video>

## Build and activate notification rules

Notification rule controls appear in **Settings → Notifications** only when the server advertises `keeppeek.rules.v1`.

1. Select **Add rule** and pick triggers: **Event starts**, **Event enriched**, **Event ends**, **Camera recovery**, **Storage health**, **Recording health**, or **Camera outage**. Outage triggers cover `camera_offline`, `stream_stale`, `decode_unavailable`, and `recording_interrupted`.
2. Narrow matching with filters for camera or source IDs, groups, event kinds, zones, minimum confidence, and minimum duration. Also filter by image predicate (**Any**, **Image required**, **No image**), severity, review state, and bookmark state.
3. Configure an IANA timezone, active windows, DST-aware **Quiet hours**, cooldowns, fixed-window rate limits, and optional **Bounded critical bypass**.
4. Add up to 8 ordered actions (**Browser**, **Push**, **Keeppeek Service**, or **Webhook**). Avoid **Forwarder**, which returns `channel_unavailable`.
5. Select **Save draft** to store edits without activating, or **Save & activate** to promote the draft atomically. Expected-revision guards reject stale edits without changing the active revision.
6. Run the rule's test action, then confirm one real matching event in **Events** (`/events`). A test send uses separate rate accounting and tests credentials and transport, not camera filters or schedules.

Active rules and drafts persist under `[notifications]` in `config.toml` across restarts. Pending deliveries, retries, deduplication keys, cooldowns, rate windows, inbox receipts, and history stay in memory and reset on restart.

## Deduplication, inbox, webhooks, and retries

- **Stable collapse identity:** Each logical notification derives a `SHA-256` identity from rule ID, source ID, event or outage ID, and lifecycle. Revisions, retries, enrichment, and recovery share one collapse key while running. Identical text never merges unrelated cameras or events.
- **Cooldowns and rate limits:** Cooldowns support **Event family**, **Camera + event kind**, **Group**, **Whole rule**, and **Outage interval**, starting at logical notification creation. Rate limits apply per rule, channel, principal, or server. Both reset on restart.
- **Preliminary vs. enriched delivery:** A canonical image or end revision arriving before the enrichment deadline can replace a preliminary alert. Missing imagery never blocks metadata alerts unless the action sets **Attachment** to **Required**. Late enrichment logs without waking the user unless permitted.
- **Inbox and History:** **Settings → Notifications** provides **Rules**, **Inbox**, and **History** tabs (refreshed every 5 seconds). Inbox actions (mark seen, acknowledge, clear, **Clear all** → **Confirm clear all**) apply per principal. They stay separate from event review, camera health, and Pushover emergency acknowledgements.
- **Browser alerts:** Add a **Browser** action and select **Enable browser alerts** to grant OS/browser permission. Browser notifications require an active frontend and do not push to a closed browser.
- **Webhooks:** Enforce a 5-second timeout, zero redirects, no custom headers, and no credentials in the URL. Enable **Allow second delivery without replacement** only when the receiver expects an enriched follow-up POST.
- **Outbox and retry bounds:** The in-memory notification outbox holds at most **10,000** pending or retrying actions, marking overflow `expired` (`outbox_full`).
  - Timeouts, connection failures, and HTTP `408`, `425`, `429`, and `5xx` responses use bounded exponential backoff (clamping `Retry-After` to rule bounds).
  - Invalid credentials and other `4xx` responses fail permanently without infinite retries.
  - Disabling a rule or action expires its pending work immediately, and restarting KeepPeek discards queued work.

## Pushover delivery

Pushover is the supported third-party push channel:

1. Register an application at <https://pushover.net/apps/build>. Copy the 30-character application token and your user or delivery-group key.
2. In **Settings → Notifications**, add a **Push** action to a rule and enter both credentials.
3. Set optional fields: comma-separated **Devices**, **Sound**, **Priority** (`-2` through `2`), public **Deep-link base URL**, and JPEG **Attachment**. Emergency priority `2` requires retry (`>= 30 s`), expiry (`1..10,800 s`), and receipt polling at `>= 5 s` intervals.
4. Select **Save & activate**, run the test action, and inspect **History** for the provider request ID.

Pushover credentials are write-only. KeepPeek stores values in `secrets.toml` and references in `config.toml`, never returning them to browsers, health snapshots, logs, or delivery reasons. Editing non-secret fields preserves stored credentials, while replacing credentials requires entering both values again.

Titles cap at 250 characters, bodies at 1,024, deep links at 512, and JPEG attachments at **4 MiB** (below Pushover's 5 MiB limit). Templates support `{{source.name}}` and `{{source.id}}`. Requests use TLS-trusted HTTPS, a 5-second timeout, zero redirects, and at least 5 seconds between retries.

## Bounded Keeppeek Service mobile push signaling

When the server advertises `keeppeek.cloud-notifications.v1`, Administrators can enable the optional `keeppeek_service` rule action (**Keeppeek Service** in the UI) for compact mobile push signaling. Both signaling and direct still-image previews default to off (`enabled = false`, `image_previews_enabled = false`) under `[cloud_notifications]` in `config.toml`.

Production builds always send outbound signals to the hardcoded HTTPS origin `https://keeppeek.app`. The configuration rejects `service_origin`. Pairing requires a 16-byte `nvr_id` and **either** Ed25519 mode (`signing_key_version >= 1` plus `signing_key = "{secret:KEY}"`) **or** bearer relay mode (`relay_token = "{secret:KEY}"`, with optional `relay_token_expires_at`). Both modes are mutually exclusive, and secret values live only in `secrets.toml`.

Authenticated users (User or Administrator role) can also manage bearer pairing over HTTP (`Cache-Control: no-store`, CSRF-protected for cookie sessions):

- `GET /cloud-notifications/status`: returns pairing status, lazily generated stable `nvr_id`, token expiry metadata, and rolling counters.
- `PUT /cloud-notifications/pairing`: checks a compact ES256 Relay JWT (`iss`, `aud`, `scope`, `nvr_id`, `exp`), writes it to `secrets.toml` as `KEEPPEEK_PUSH_RELAY_TOKEN`, and updates `config.toml` atomically with `expected_revision`.
- `DELETE /cloud-notifications/pairing`: clears pairing, disables signaling, and deletes `KEEPPEEK_PUSH_RELAY_TOKEN` from `secrets.toml`.
- `POST /cloud-notifications/test`: sends one media-free test signal (separate `3`/hour cap) and returns the generated `cloud_event_id`.

Manage the runtime in **Settings → Notifications** under **Bounded mobile push signaling**:

- Toggle **Enable Keeppeek Service signaling** and optionally **Allow private direct still-image previews** (requires active signaling and pairing), then select **Save cloud settings**.
- Use **Send test signal (3/hr limit)** and **Refresh cloud status** to confirm admission, inspect state (`DISABLED`, `UNPAIRED`, `READY`, `THROTTLED`, `BACKING OFF`, `UNAVAILABLE`), and view rolling `1h / 24h` counters.
- Add a **Keeppeek Service** action to matching rules. This channel does not allow setting **Attachment** to **Required**.

### Privacy boundary and non-configurable limits

Outbound signals hit `POST /api/v1/nvr/events` over TLS-trusted HTTPS (5 s timeout, 0 redirects, 4 KiB discarded response cap) in one of two modes:

- **Ed25519 mode** (`application/octet-stream`): sends an **exact 109-byte binary payload**. It holds protocol version (`1`), 16-byte opaque `nvr_id`, a random 128-bit `cloud_event_id` alias (persisted once per logical event), issued-at Unix seconds, `signing_key_version`, and a 64-byte Ed25519 signature.
- **Bearer relay mode** (`application/json` + `Authorization: Bearer <token>`): sends a bounded (`<= 256`-byte) JSON wake signal containing only `v`, `nvr_id`, `cloud_event_id`, and `issued_at`.

In both modes, Keeppeek Service **never** receives local event IDs, camera names, camera IDs, or event kinds. It also never receives detection payloads, free text, media URLs, attachment descriptors, or image bytes.

When you enable **Allow private direct still-image previews**, an authorized paired mobile credential bound to `nvr_id` can resolve `cloud_event_id` directly against your private NVR. It downloads static still images (`image/jpeg` or `image/png`) through normal event media delivery. KeepPeek does not support video, animated image, or audio previews on this path.

| Safety boundary          | Hard local limit (non-configurable)                                                                                           |
| ------------------------ | ----------------------------------------------------------------------------------------------------------------------------- |
| Pending signal queue     | 1 claimed/in-flight + 1 newest-only pending intent                                                                            |
| Production event spacing | 30 seconds between distinct event intents                                                                                     |
| Attempt pacing (GCRA)    | 2 attempts/second, burst 4                                                                                                    |
| Production rolling cap   | Exact rolling 120/hour and 500/day                                                                                            |
| Test-signal cap          | Exact rolling 3/hour (separate accounting)                                                                                    |
| Retry envelope           | Max 3 attempts or 5-minute TTL (whichever first), exact payload byte reuse, bounded `Retry-After` + jitter                    |
| Durable local state      | `cloud-notifications.db` under long-term storage (preserves aliases, pending intent, budgets, and clock floor across restart) |

Signal acceptance confirms **Keeppeek Service admission only**, not APNs/FCM delivery or mobile rendering. Disabling the channel cancels pending work while preserving spent budgets and accepted-ID deduplication.

## MQTT 5 event forwarder

Configure, test, and monitor MQTT forwarding in **Settings → Integrations** (**Edit broker** → **Save MQTT settings** / **Test connection** / **Refresh status**) or under `[event_forwarder.mqtt]` in `config.toml`. This requires the Administrator role, `keeppeek.mqtt-forwarder.v1`, and an **MQTT 5** broker. KeepPeek rejects MQTT 3.1 and 3.1.1 with no fallback.

- **Security:** Use `mqtts://` with system trust or a PEM `tls_ca_path` outside trusted local dev networks. KeepPeek rejects credentials inside `broker_url`. Broker passwords stay write-only in `secrets.toml` (`{secret:MQTT_PASSWORD}`, overridable via `KEEPPEEK_SECRET_MQTT_PASSWORD`). **Test connection** uses a temporary client ID and non-retained status so it never evicts the live client.
- **Default topics** (KeepPeek percent-encodes dynamic segments to prevent `/`, `+`, `#` injection):
  - Events: `keeppeek/{instance_id}/sources/{source_id}/events/{event_type}` (unretained by default)
  - Status: `keeppeek/{instance_id}/forwarders/{forwarder_id}/status` (retained by default, Last Will sets `disconnected`)
- **Payload & properties:** Each message carries a complete JSON snapshot (`schema_version = 1`) and MQTT 5 properties (`application/json`, UTF-8 indicator, Correlation Data = event or forwarder ID, User Property `schema-version=1`). Deduplicate consumers on `(instance_id, event_id, revision)`. Operational outage and recovery records (`camera_offline`, `stream_stale`, `decode_unavailable`, `recording_interrupted`) use the same envelope. KeepPeek publishes attachment metadata only, never image bytes.
- **Delivery & bounds:** Defaults to QoS `1` (`0`, `1`, and `2` supported, though QoS `2` does not survive restart) and `clean_start = false` with 24-hour session expiry. KeepPeek bounds delivery to 1 in-flight publish, a 256-command queue, and a 100,000-key process-local deduplication set. The default **64 MiB** in-memory outbox fails visibly as `outbox_full` while recording continues, and reconnect backoff runs `250 ms` → `30 s`. Restarting KeepPeek discards queued publications and deduplication history without replaying `recordings.db`.
- **Observability:** Settings and Prometheus (`/metrics` `keeppeek_mqtt_forwarder_*`) expose state, redacted errors, pending items/bytes, retries, duplicates, last received/delivered times, and oldest unacknowledged work.

For Home Assistant, use the [direct camera card](./home-assistant.md) for live video, audio, talkback, PTZ, events, and timeline scrubbing. Enable `[event_forwarder.mqtt.home_assistant]` to register NVR and camera binary sensors automatically in Home Assistant over MQTT 5, or configure custom automations manually (see `examples/integrations/home-assistant/mqtt-porch-light-automation.yaml` in the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples)).

## Troubleshooting

| Symptom                                          | What to inspect                                                                                                                      |
| ------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------ |
| No event appears in **Events**                   | Inspect [Native camera events](./native-camera-events.md) or [External analysis](./external-analysis.md), camera scope, and UTC day. |
| Rule saved but never fires                       | Select **Save & activate** and resolve any draft revision conflict.                                                                  |
| `suppressed`, `collapsed`, or `rate_limited`     | Inspect active filters, **Quiet hours**, cooldown scope, and next eligible time in **History**.                                      |
| **Forwarder** action fails                       | Returns `channel_unavailable` by design. Configure MQTT under **Settings → Integrations** instead.                                   |
| Pushover fails permanently                       | Confirm both write-only credentials and destination with a test send. Invalid credentials do not retry indefinitely.                 |
| Keeppeek Service shows `THROTTLED` or `UNPAIRED` | Inspect `[cloud_notifications]` pairing fields, `{secret:KEY}`, and the hard 30 s / 120-per-hour / 500-per-day pacing counters.      |
| MQTT pending bytes grow continuously             | Confirm MQTT 5 broker reachability, TLS trust, credentials, and acknowledgements before the bounded outbox fills.                    |
| Inbox or queued work gone after restart          | Notification outbox, inbox, cooldowns, and MQTT outbox stay process-local. Only `[cloud_notifications]` persists in SQLite.          |

See the detailed references for [notification rules](https://github.com/xnorpx/keeppeek/blob/main/docs/notifications.md), [Pushover](https://github.com/xnorpx/keeppeek/blob/main/docs/pushover.md), [Keeppeek Service signaling](https://github.com/xnorpx/keeppeek/blob/main/docs/cloud-notifications.md), [MQTT 5 forwarding](https://github.com/xnorpx/keeppeek/blob/main/docs/event-forwarder.md), and [Camera and stream health](./camera-health.md).
