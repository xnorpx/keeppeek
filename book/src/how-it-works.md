# How KeepPeek works

This page explains KeepPeek's runtime architecture, media and event pipelines, persistent state boundaries, and protocol surfaces. Use [Users and design choices](./users-and-design-choices.md) for product rationale and [Feature guide and navigation](./feature-guide.md) for UI navigation.

KeepPeek runs recording, live media routing, event storage, and investigation in one local Rust service. Browsers and `keeppeek-desktop` are clients of that service: closing a tab or desktop window ends viewing work without stopping the server's configured recording policy (except when you explicitly opt into `keeppeek-desktop --manage-local-server`, which stops only its own supervised child on quit).

## Media and event paths

```mermaid
flowchart TB
    Camera[IP camera] -->|Encoded media| Core[KeepPeek]
    Core -->|Record| MP4[MP4 and catalog]
    Core -->|Live WebRTC| Browser[Client]
    MP4 -->|Playback via KeepPeek| Browser
```

Cameras supply encoded video (H.264 or H.265) and supported audio (AAC-LC, G.711 μ-law/A-law, or PCM). KeepPeek parses codecs and timing to route, index, and write fragmented ISO MP4 segments without decoding or re-encoding video in the core ingest path; browsers and external services perform their own video decoding.

**Transcoding boundaries:**

- **Video:** No in-process video transcoding and zero FFmpeg dependency in live viewing, HomeKit, or recording. Use an H.264 stream (or `Auto` stream selection) for clients that require H.264, or run an external transcoding service ([`docs/transcoding.md`](https://github.com/xnorpx/keeppeek/blob/main/docs/transcoding.md)) over the WebRTC API. (Optional silent MP4 timelapse export is the only feature that can invoke a user-installed external `ffmpeg` binary, outside the recording and live paths.)
- **Audio:** Recordings keep original camera audio untouched. WebRTC browsers receive G.711 (PCMU/PCMA) directly over RTP with zero transcoding. When a consumer requires **Opus** (such as Apple HomeKit HAP RTP), KeepPeek runs its pure-Rust, zero-FFmpeg pipeline (`crates/audio-transcode`, backed by `crates/aac-lc`, `crates/g711`, and `crates/opus-rs`), skipping resampling when the camera's sample rate already matches the target Opus rate (`8`, `12`, `16`, `24`, or `48` kHz) and resampling non-Opus rates (`11.025`, `22.05`, `32`, `44.1` kHz) with `rubato`.

Camera control, native events, and media can use separate protocol connections, so health on one path does not prove the others are working. Native adapters (Reolink Baichuan, Hikvision/Annke ISAPI, Dahua/EmpireTech HTTP CGI, TP-Link Tapo, ONVIF PullPoint, and RTSP metadata) and optional external WebRTC analysis services publish events into a separate pipeline:

```mermaid
flowchart TB
    Source[Camera or analysis service] --> Events[Validate and store event]
    Events --> Review[Review, search, and analytics]
    Events --> Delivery[Rules, push signaling, and MQTT]
```

The server isolates camera ingest, storage writes, WebRTC sessions, and outbound notification or MQTT delivery. Bounded queues and explicit health states keep stalls visible; optional analysis, notifications, and MQTT never become prerequisites for ordinary recording.

## Persistent state vs. runtime memory

KeepPeek keeps configuration in `config.toml` and reusable private strings in the companion `secrets.toml` using `{secret:KEY}` and `{secret:KEY|url}` references; do not create separate settings files for layouts, permissions, or desktop targets. See [Configuration reference](./configuration-reference.md) for exact schemas and [Backup and restore](./backup-and-restore.md#what-survives-a-restart) for restart guarantees.

| Store or state                                     | Owner and persistence                                                                                                                                                                                                                                      | Operational consequence                                                                                                                         |
| -------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| **Application configuration** (`config.toml`)      | Persisted settings, cameras, storage policies, runtime profiles, saved layouts, saved event searches (`[saved_event_searches]`), access policy, notification rules, Apple HomeKit opt-in settings, usage-reporting consent, and optional `[desktop]` keys. | Edit through validated saves or configuration ZIP apply; preserve across upgrades.                                                              |
| **Reusable secrets** (`secrets.toml`)              | Companion store for named and URL-encoded secret references.                                                                                                                                                                                               | KeepPeek preserves references instead of writing resolved secrets into `config.toml`; protect ZIP exports and backups.                          |
| **Encoded recordings** (`.mp4`, `.mp4.active`)     | Fragmented ISO MP4 files across configured storage paths and named storage volumes.                                                                                                                                                                        | Retention, recording policy, buffering profile ([Storage](./storage.md)), storage pressure, and file integrity determine what remains playable. |
| **Fourth-tier local archive**                      | Verified replica MP4s on an optional confined local destination.                                                                                                                                                                                           | Extends retention independently of ingest; recover catalog manifests and archive root together.                                                 |
| **Recording and event catalog** (`recordings.db`)  | Indexed recording identity, playable coverage, events, bookmarks, activity rollups, and maintenance intent (`catalog-<uuid>.db` on named metadata volumes).                                                                                                | Back up and recover consistently with media files; see [Recording archive recovery](./recording-archive-recovery.md).                           |
| **Export history and event images**                | Metadata volume export history (`exports-<uuid>.json`), clip exports, timelapse MP4/manifest artifacts, and feature-owned event thumbnails under configured paths.                                                                                         | Playable recordings do not guarantee that thumbnails or expired export artifacts remain.                                                        |
| **Guest review grants** (`guest-review/grants.db`) | Private SQLite grant store on the metadata volume holding hashed guest link verifiers, revocations, and view/download counters.                                                                                                                            | Survives restart (active guest sessions end); neutralize historical backups before exposing restored hosts.                                     |
| **Auxiliary durable state**                        | Long-term storage SQLite databases (`state-store.db` runtime leases/docs, `cloud-notifications.db` Keeppeek Service signaling state, `0600` `homekit.db` HAP keys/pairings) plus `.keeppeek-usage-reporting-state.json` beside `config.toml`.              | Excluded from configuration ZIPs; back up as stopped families alongside media and catalog files when preserving pairings or signaling budgets.  |
| **Notification, MQTT, and access runtime state**   | Bounded process memory for notification inbox/history/retries, MQTT pending outbox/deduplication, active sessions, and access audit/last-use activity.                                                                                                     | **Resets on restart** without replaying pending deliveries; persisted rules, credentials, and `cloud-notifications.db` budgets remain durable.  |
| **Active connections and subscriptions**           | Ephemeral server and client session state (WebRTC peers, camera workers, subscriptions).                                                                                                                                                                   | Reconnect resolves current capabilities; a stored preference never proves a stream is live.                                                     |

## Control, media, and access plane

| Surface              | Transport and contract                                                                                             | Responsibilities                                                                                                                                                                                                                                                                                                                                                                                                  |
| -------------------- | ------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **WebRTC sessions**  | RTP/UDP + SCTP data channels ([`api/webrtc.proto`](https://github.com/xnorpx/keeppeek/blob/main/api/webrtc.proto)) | Live video/audio, stored playback, typed protobuf control, capability negotiation, event search/analytics, and external media/event subscriptions.                                                                                                                                                                                                                                                                |
| **HTTP routes**      | Dedicated REST endpoints ([`api/openapi.yaml`](https://github.com/xnorpx/keeppeek/blob/main/api/openapi.yaml))     | Session and OIDC auth (`/auth/session`, `/auth/login`, `/auth/callback`, `/auth/logout`), WebRTC signaling (`/create`, `/delete`), config ZIP export/apply (`/config/export`, `/config/apply`), guest review (`/share`), embedded MCP (`/mcp`, `/mcp/secret-entry`), and Prometheus (`GET /metrics`). Live logs, log snapshots, recording coverage, and bug reporting live on the WebRTC control channel and MCP. |
| **Operator clients** | Browser UI, `keeppeek-desktop`, foreground TUI                                                                     | Static Svelte 5 app served by KeepPeek, optional Tauri v2 desktop window on Windows/macOS, and terminal health dashboard on interactive TTY runs.                                                                                                                                                                                                                                                                 |

HTTP routes complement WebRTC rather than replacing the WebRTC control protocol. Clients must negotiate capabilities and source identities at runtime instead of assuming identical streams, codecs, controls, or events across cameras. The API is pre-1.0 and does not yet promise cross-version stability; start with the [API overview](https://github.com/xnorpx/keeppeek/blob/main/api/README.md).

Authentication identifies the caller (local trusted network, named credential, or external OIDC provider); authorization enforces Administrator vs. User roles and per-camera/group grants uniformly across dashboards, deep links, WebRTC commands, and HTTP routes. A hidden UI control is never the security boundary ([Authentication](./authentication.md)).

## Recording truth and diagnostics

Keep these four diagnostic layers separate so a browser playback issue does not trigger unnecessary storage repair:

1. **Live stream health:** Confirms camera transport and incoming frames, not disk writes.
2. **Recorded coverage:** Confirms cataloged MP4 intervals and gaps for a camera and UTC day.
3. **Events and analytics:** Confirms validated event metadata; a retained event can outlive its thumbnail or underlying video.
4. **Stored integrity and exports:** Confirms persisted MP4 containers, catalog alignment, and independently verifiable export bytes.

Start troubleshooting in [Camera and stream health](./camera-health.md), [Recording and evidence](./recording-and-evidence.md), and [Events and activity analytics](./events-and-activity.md); run [Recording maintenance](./recording-maintenance.md) only when stored-data evidence warrants it.

## Extension boundaries and codebase map

External analysis services subscribe to WebRTC media and publish normalized events without receiving camera credentials or direct access to SQLite or recording directories. The Home Assistant card connects the browser directly to KeepPeek instead of proxying video through Home Assistant. Declared protocol types without server handlers—such as live [participant groups](./groups.md)—are unavailable until their runtime contract ships.

| Entry point                                                                                       | Responsibility                                                                                                    |
| ------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------- |
| [`src/app.rs`](https://github.com/xnorpx/keeppeek/blob/main/src/app.rs)                           | Application startup, subsystem wiring, and lifecycle orchestration.                                               |
| [`src/server.rs`](https://github.com/xnorpx/keeppeek/blob/main/src/server.rs)                     | HTTP routing, auth, config export/apply, backups, diagnostics, and `/metrics`.                                    |
| [`src/webrtc.rs`](https://github.com/xnorpx/keeppeek/blob/main/src/webrtc.rs)                     | WebRTC peer management, media forwarding, and protobuf control dispatch.                                          |
| [`src/storage`](https://github.com/xnorpx/keeppeek/tree/main/src/storage)                         | Fragmented MP4 recording, SQLite catalog, volumes, archive, timelapse, and exports.                               |
| [`src/tui`](https://github.com/xnorpx/keeppeek/tree/main/src/tui)                                 | Foreground terminal health dashboard.                                                                             |
| [`src/homekit`](https://github.com/xnorpx/keeppeek/tree/main/src/homekit)                         | Opt-in Apple HomeKit HAP IP camera export, mDNS advertisement, and `homekit.db` pairing store.                    |
| [`crates/audio-transcode`](https://github.com/xnorpx/keeppeek/tree/main/crates/audio-transcode)   | Pure-Rust, zero-FFmpeg audio transcoding pipeline (`aac-lc`, `g711`, `opus-rs`, and `rubato` for non-Opus rates). |
| [`crates/keeppeek-desktop`](https://github.com/xnorpx/keeppeek/tree/main/crates/keeppeek-desktop) | Optional Windows and macOS Tauri desktop client.                                                                  |

For build, test, and contribution rules, see [Contributing](./contributing.md).
