# Home Assistant card

Install, configure, secure, and test `custom:keeppeek-card`, the direct browser-to-KeepPeek Lovelace live-video card (`ui/home-assistant/`). Home Assistant serves the card module and dashboard config while the browser connects directly to KeepPeek over HTTPS and WebRTC. You need no Home Assistant backend integration, media proxy, or iframe.

```mermaid
flowchart LR
    H[Home Assistant] -->|Card module and configuration| B[Browser]
    B -->|Authenticated session requests| K[KeepPeek]
    K -->|Direct WebRTC video| B
```

![KeepPeek direct WebRTC Lovelace card in Home Assistant](./images/screens/09-home-assistant-and-integrations.png)

| Scope                | Details                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Supported**        | Direct WebRTC live video (`grid`, `single`, and `hero` layouts). Kiosk mode, adaptive focus quality, H.265 preference, single-camera fullscreen, PiP, and snapshots. Live audio (RTP and AAC), two-way talkback, doorbell quick replies, and chimes. Hardware PTZ, presets, and digital pan/zoom. Live event strip and timeline scrubbing (`0.5×`–`8×`). Home Assistant triggers, privacy, badges, and actions. Sectioned visual editor (**Load sources**, **Add all cameras**). Optional MQTT Auto-Discovery. |
| **Not in this card** | Home Assistant backend media proxy and server-side video transcoding.                                                                                                                                                                                                                                                                                                                                                                                                                                          |

## Prepare KeepPeek

1. Verify that the target cameras play in KeepPeek.
2. Create a dedicated **User** credential with the required camera grants in **Settings → Access** ([Authentication and access control](./authentication.md)).
3. Make the KeepPeek HTTP endpoint and its advertised WebRTC addresses reachable from the dashboard browser. Home Assistant Cloud does not relay card media, so prefer a private VPN over public exposure.
4. Add each exact Home Assistant browser origin (`scheme://host[:port]`, no path or trailing slash) to `[direct_card]` in `config.toml`. KeepPeek reloads this allowlist automatically within about 1 second with no restart:

```toml
[direct_card]
allowed_origins = [
  "https://home.example.net",
  "https://homeassistant.local:8123",
]
```

Use browser-trusted HTTPS in normal deployments. KeepPeek allows HTTP only for `localhost`, `127.0.0.1`, or `[::1]` development. Keep credentials out of endpoint URLs. KeepPeek enables credentialless CORS (`POST`, `OPTIONS`, `Authorization`, `Content-Type`, `Content-Encoding`, no cookies, never wildcard `*`) on `/create` and `/delete` for configured origins only. See [Configuration reference](./configuration-reference.md).

## Install, upgrade, and roll back

Each release ships `keeppeek.js` (a self-contained ES module bundling Svelte, protobuf runtime, icons, and CSS with zero third-party runtime fetches) and `keeppeek-card.json` (version, SHA-256, and byte counts).

### Marketplace / HACS installation

1. In Home Assistant **Settings → Marketplace** (2026.11+) or **HACS**, add `https://github.com/xnorpx/keeppeek-card` as a custom **Dashboard** repository (until accepted into the default catalog).
2. Download the latest release of **KeepPeek Card** (`keeppeek-card.js`). If Home Assistant does not auto-register it, add `/local/community/keeppeek-card/keeppeek-card.js` (or `/hacsfiles/keeppeek-card/keeppeek-card.js` on older HACS) as a **JavaScript module** dashboard resource.
3. Reload the dashboard and pick **KeepPeek** in the card picker.

Releases on [xnorpx/keeppeek-card](https://github.com/xnorpx/keeppeek-card/releases) are built directly from `xnorpx/keeppeek` and verified against emulated cameras and Home Assistant in CI.

### Manual installation

1. Download `keeppeek-card.js` (or `keeppeek.js`) and `keeppeek-card.json` from a release, or build locally from the repo root with `bun run --cwd ui build:home-assistant` (writes to `target/home-assistant-card/dist/`).
2. Verify the bundle SHA-256 against `keeppeek-card.json`.
3. Copy the module into Home Assistant's `www/` folder. Restart Home Assistant if you created `www/` for the first time.
4. Register `/local/keeppeek-card.js?v=VERSION` (or `/local/keeppeek.js?v=VERSION`) as a **JavaScript module** resource and reload.

### Upgrade, versioning, and rollback

The card negotiates compatibility over `POST /create` using `X-KeepPeek-Protocol-Version` and `X-KeepPeek-Card-Version`, reading KeepPeek's `X-KeepPeek-Server-Version` and protocol version response headers. Incompatible wire protocols fail cleanly with HTTP `426 Upgrade Required` instead of looping retries; pre-1.0 minor version drift displays a dismissible notice without blocking live video, and optional features stay gated on `ServerCapabilities.capability_ids`.

Switch versions in Marketplace/HACS, or replace the manual file in `www/` and update the `?v=` query suffix. Reload all open dashboard tabs to release old sessions, and never register two resource versions together.

## Configure the card

In YAML-mode dashboards, store the dedicated key in Home Assistant's `secrets.yaml` (distinct from KeepPeek's `secrets.toml`) and reference it with `!secret`:

```yaml
type: custom:keeppeek-card
endpoint: https://keeppeek.example.net
token: !secret keeppeek_lovelace_token
title: Entrances
sources:
  - source_id: "192.168.1.20"
    title: Front door
    quality: auto
  - source_id: "192.168.1.21"
    title: Driveway
    quality: low
layout: grid
columns: 2
aspect_ratio: "16:9"
show_name: true
```

In the visual editor, enter the endpoint and key, then select **Load sources** to list visible cameras without subscribing to video. For storage-mode dashboards, enter the key directly in the editor. The editor never reads the existing key back. Leaving the placeholder field blank keeps it, while entering a new key or clearing updates it. Always use KeepPeek's stable `source_id`, not camera titles or Home Assistant entity IDs.

| Option                | Default           | Limits & behavior                                                                                               |
| --------------------- | ----------------- | --------------------------------------------------------------------------------------------------------------- |
| `endpoint`            | Required          | HTTPS base URL (`<= 2,048` chars, no userinfo/query/fragment). HTTP works only on loopback dev hosts.           |
| `token`               | Required          | Resolved KeepPeek access key. Home Assistant resolves `!secret`, not the card.                                  |
| `sources`             | Required          | 1 to 16 unique source objects. Start with 1 camera, since 16 valid entries do not guarantee 16-stream decode.   |
| `sources[].source_id` | Required          | Nonblank stable source ID (`<= 160` chars).                                                                     |
| `sources[].title`     | Camera name or ID | Optional nonblank label below video (`<= 160` chars).                                                           |
| `sources[].quality`   | `auto`            | `auto`, `low`, or `high` from server-advertised variants.                                                       |
| `title`               | `KeepPeek`        | Optional card heading (`<= 160` chars).                                                                         |
| `layout`              | `grid`            | `grid`, `single`, or `hero` (one large primary camera plus a clickable strip).                                  |
| `columns`             | `2`               | Integer `1..4`, capped at visible camera count. Stacks to 1 column below `440 px`.                              |
| `aspect_ratio`        | `16:9`            | `16:9`, `4:3`, `1:1`, or `auto`.                                                                                |
| `fit`                 | `contain`         | `contain` or `cover`.                                                                                           |
| `hide_header`         | `false`           | Hides the card heading for edge-to-edge kiosk walls.                                                            |
| `controls_mode`       | `auto`            | `auto` (hover/tap), `always`, or `never`.                                                                       |
| `show_name`           | `true`            | Renders camera names below video.                                                                               |
| `show_status`         | `true`            | Shows live/offline status text.                                                                                 |
| `show_stats`          | `false`           | Shows resolution, frame rate, codec, and bitrate while playing.                                                 |
| `focus_quality`       | Same as source    | Optional `auto`, `low`, or `high` upgrade for the focused camera.                                               |
| `cycle_seconds`       | `0`               | `0` (off) or integer `5..300` for kiosk rotation in `single` or `hero` mode.                                    |
| `keeppeek_link`       | `false`           | Adds an **Open KeepPeek** link in the card header.                                                              |
| `features`            | All `true`        | Toggles `audio`, `talkback`, `doorbell`, `ptz`, `digital_zoom`, `snapshot`, `fullscreen`, `events`, `timeline`. |
| `view`                | `live`            | `live`, `timeline`, or `events`.                                                                                |

The editor preserves source titles, quality choices, and unrelated Home Assistant layout metadata (such as `grid_options`). Ready-to-adapt Lovelace card and MQTT 5 automation examples (`examples/integrations/home-assistant/lovelace-card.yaml` and `examples/integrations/home-assistant/mqtt-porch-light-automation.yaml`) live in the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples).

## MQTT Auto-Discovery (optional)

KeepPeek can register binary sensors in Home Assistant over your existing MQTT 5 broker connection. Add the `[event_forwarder.mqtt.home_assistant]` section to `config.toml`:

```toml
[event_forwarder.mqtt]
enabled = true
broker_url = "mqtt://127.0.0.1:1883"

[event_forwarder.mqtt.home_assistant]
enabled = true
discovery_prefix = "homeassistant"
event_expiry_secs = 30
```

KeepPeek publishes retained discovery payloads on connect and republishes them after each reconnect. It clears retained payloads when you remove a camera or when discovery disables live. If you disable discovery by editing `config.toml` and restarting, clear old retained discovery topics in your MQTT broker.

- **NVR hub device:** `forwarder_connected` (`connectivity`, diagnostic).
- **Per-camera device:** `motion`, `person`, `vehicle`, `animal`, `package`, and `doorbell_press` detection sensors (with `off_delay = event_expiry_secs`).
- **Per-camera health:** `camera_offline` and `recording_interrupted` (`problem`, diagnostic). These sensors clear on recovery events.

See [Configuration reference](./configuration-reference.md#home-assistant-mqtt-discovery) for all bounds and defaults.

## Video walkthrough

Watch the Lovelace visual editor and live `custom:keeppeek-card` `grid`, `single`, and focus controls:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/home-assistant.desktop.card.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/home-assistant.desktop.card.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/home-assistant.desktop.card.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/home-assistant.desktop.card.mp4">Download the Home Assistant card demo</a>.
</video>

## Security boundary

- **Browser trust boundary:** The resolved key reaches the browser. YAML `!secret` organizes config but does not hide the key from dashboard editors, third-party frontend modules, or browser DevTools headers. Use a dedicated **User** key, never an **Administrator** key, unless every viewer should hold admin rights.
- **Memory-only handling:** The card keeps the key and its `SHA-256` connection fingerprint in memory only. It never writes them to URLs, browser storage, rendered HTML, console logs, or diagnostics.
- **Authorization lives on KeepPeek:** `sources` filters visible cameras and never enforces access control. KeepPeek's trusted-local policy still grants **Administrator** access inside `access.local_networks` even with a User key. Narrow `access.local_networks` and test restrictive grants from a remote-classified browser. CORS is not authentication.
- **Revocation:** Rotating, disabling, revoking, or expiring the key invalidates active sessions per server policy. Auth failures stop automatic card retries until you update the key.

## Connection sharing, lifecycle, and troubleshooting

Cards in one browser document share one WebRTC session per normalized `(endpoint, SHA-256(token))` and one media subscription per `(source_id, quality)`. Different credentials never share media.

| Limit / lifecycle behavior | Bound / rule                                                                                                                              |
| -------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| Sharing bounds             | Up to **8** connection identities/dashboard, **64** consumers/identity, and **16** distinct source/quality subscriptions/connection.      |
| Operations & retries       | **10 s** timeout per HTTP/negotiation/RPC call, max **32** pending RPCs, backoff `1→2→4→8→16→30 s` (max **8** automatic attempts).        |
| Demand & cleanup           | Hidden tabs, offscreen or removed cards, and selection changes release demand. Removing the final consumer closes the peer via `/delete`. |
| Layout & theme updates     | Theme changes do not reconnect. Lovelace responsive column reflows can detach and reattach cards, triggering a clean reconnect.           |

| Symptom                  | What to inspect                                                                                                                                                             |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Card missing from picker | Module path and **JavaScript module** resource URL, then reload.                                                                                                            |
| Connection fails         | Endpoint, TLS cert, exact `allowed_origins`, and Chromium **Local Network Access** permission. Browsers report all four as one fetch error. Never disable browser security. |
| Access denied            | Verify that the dedicated key stays active and unexpired in KeepPeek.                                                                                                       |
| Unknown source ID        | Select **Load sources** in the visual editor and pick an ID visible to this credential.                                                                                     |
| One camera offline       | Inspect that camera in KeepPeek. Other sources keep playing independently.                                                                                                  |
| Video does not play      | Verify browser codec support and reachability of KeepPeek's advertised WebRTC addresses.                                                                                    |

## Test locally and in CI

| Suite                                    | Commands (from repository root)                                                 | Scope                                                                                                                                                                                                            |
| ---------------------------------------- | ------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Lightweight Lovelace harness preview** | `bun run --cwd ui test:e2e:prepare` then `bun run --cwd ui demo:home-assistant` | Real KeepPeek plus 2 synthetic RTSP cameras in an emulated dashboard shell with zero impact on operator config.                                                                                                  |
| **Real Home Assistant container suite**  | `bun run --cwd ui test:home-assistant-container` (or `:run` to reuse artifacts) | Docker plus Playwright Chromium against official HA `2026.9.1` (pinned multi-arch digest, 2 CPUs, 2 GiB, loopback-only, non-privileged, auto-cleanup). KeepPeek, cameras, and Chromium run on host to avoid NAT. |

The **Home Assistant Container** Ubuntu CI job is mandatory for the UI gate, while `./scripts/check.sh` stays Docker-free and typechecks the suite. macOS ARM64 Docker Desktop supports local dev testing only and is not a production Home Assistant target. Local container tests do not replace post-release HACS install, upgrade, and rollback verification. See the [detailed Home Assistant card reference](https://github.com/xnorpx/keeppeek/blob/main/docs/home-assistant.md) for transport and test details.
