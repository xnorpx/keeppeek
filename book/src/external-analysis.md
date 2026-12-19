# External analysis

Connect your Python or custom AI detection service to KeepPeek's live WebRTC streams. Publish bounding-box detections, snapshots, and stories into KeepPeek's timelines, search, and alert rules.

Model execution, decoding, sampling, deployment, and licensing stay outside the recorder over the MIT-licensed public API (`keeppeek.event-publication.v1`). For camera-native detections, see [Native camera events](./native-camera-events.md).

## Video walkthrough

Watch the Python reference object-detection service subscribe to live WebRTC video, publish bounding-box detections to KeepPeek, and show them in **Events** (`/events`):

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.python-ai-detection.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.python-ai-detection.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.python-ai-detection.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.python-ai-detection.mp4">Download the Python external AI detection walkthrough</a>.
</video>

## Latency impact, RTT, and fault isolation

External AI runs outside KeepPeek's recording and live-view path. It adds **`0 ms`** to recording or live WebRTC delivery even when inference runs on a slow CPU or restarts.

![Zero recording impact: how external AI stays isolated from KeepPeek](./images/external-analysis/01-recording-vs-ai-isolation.png)

Six hops separate physical motion from a live alert in KeepPeek. Subscribing to `--stream sub` and setting a 1-second camera keyframe interval cut detection latency across those hops:

![Python AI detection latency and RTT waterfall](./images/external-analysis/02-ai-latency-waterfall.png)

When an inference host falls behind camera FPS, the reference Python service drops the oldest queued frame instead of building a backlog. Detection latency stays flat and memory stays bounded:

![Why latency never snowballs: bounded queues and stale-frame shedding](./images/external-analysis/03-bounded-queue-backpressure.png)

## System boundary

| Responsibility | KeepPeek owns                                                                                | External service owns                                                                           |
| -------------- | -------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------- |
| **Media**      | Camera ingest, recording, WebRTC stream routing (`RTP` preferred, data-channel fallback).    | Frame decoding (`ffmpeg` or native decoder), sampling rate, keyframe gating, bounded queues.    |
| **Analysis**   | Source authorization, advertised event-type catalog, attachment limits.                      | Model weights, licensing, inference runtime, tracking, event lifecycle formation, JPEG encode.  |
| **Events**     | Atomic catalog + attachment commit, revision conflict guards, live/notification/MQTT fanout. | Globally unique `event_id` generation, strictly increasing revisions, idempotent commit retry.  |
| **Config**     | Named Administrator credentials and advertised `ServerCapabilities`.                         | Service-specific config files, env vars, and deployment lifecycle (no KeepPeek browser wizard). |

External services must publish only through the public API. Never write directly to KeepPeek's catalog database or attachment directories, and do not add undocumented sections to `config.toml`.

## Prepare an external integration

1. Verify that the camera is online in KeepPeek and that your service can decode its `H.264` or `H.265` stream. Select the lower-resolution `sub` stream for continuous inference instead of decoding `main`.
2. Copy the camera's stable `source_id` from camera details (`/camera`). Do not substitute labels, transient `source_session_id` values, or Home Assistant entity IDs.
3. Create a dedicated named **Administrator** credential in **Settings → Access** ([Authentication and access control](./authentication.md)). Event publication requires Administrator authority because **User** keys can read media only and per-source or per-event-type scopes do not exist yet. Create one credential per service so you can revoke each independently.
4. Verify that `ServerCapabilities` advertises `keeppeek.event-publication.v1`, the target `source_id` and active `source_session_id`, a supported media variant, and every event type your service emits. KeepPeek rejects unadvertised event types.
5. Start the service and verify one committed event in **Events** (`/events`) before attaching alert rules or automations.

## Publication contract and limits

| Aspect                   | Contract behavior                                                                                                                                                                              |
| ------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Metadata-only events** | Send envelope-only `PublishEvent` when an event has no attachments.                                                                                                                            |
| **Attachment events**    | Run the two-phase transaction (`StartEventPublication` → `EventAttachmentChunk` over `RELIABLE_DATA` → `CommitEventPublication`). Files appear only after `COMMITTED`.                         |
| **Failure & reaping**    | Abort unfinished work with `AbortEventPublication`. On process crash, KeepPeek expires and deletes staged bytes at `expires_at_ms` with no partial event visible.                              |
| **Idempotency**          | Reuse the same `publication_id`, `event_id`, and `revision` on retry. Identical metadata and bytes return `COMMITTED` without duplicate fanout. Differing content returns a revision conflict. |
| **Session quotas**       | Atomic publications cap at **4 active** and **64 distinct IDs** per API session (**64 active** / **256 retained** server-wide). Reconnect after exhausting per-session IDs.                    |
| **Source restarts**      | Restarts change `source_session_id`. Rediscover the active session and resubscribe while keeping the stable `source_id` for event history.                                                     |
| **Observability**        | Prometheus `/metrics` exports fixed-cardinality `keeppeek_external_analysis_*` gauges, counters, and bounded 256-sample `p50`/`p95` durable publication latency (ms).                          |

## Reference Python example

[`examples/object_detection_service/`](https://github.com/xnorpx/keeppeek/tree/main/examples/object_detection_service) is a minimal Python reference service for interoperability demos and CI. It is **not** a production detector product. To forward sampled FFmpeg JPEGs to CodeProject.AI Server or Blue Onyx instead of local Ultralytics weights, see [CodeProject.AI and Blue Onyx adapter](./cpai-blue-onyx-adapter.md).

- **Prerequisites:** Python `3.12+` installed directly into the interpreter (do not use virtual environments), `ffmpeg` on `PATH`, an active H.264 or H.265 source, and a server advertising `keeppeek.event-publication.v1`.
- **Bindings:** Run `generate_protos.py` to generate MIT-licensed bindings from `api/webrtc.proto`. Never copy wire types by hand.
- **Authentication:** Supply the key via `KEEPPEEK_ACCESS_KEY_FILE` (owner-only file) or `KEEPPEEK_ACCESS_KEY` (takes precedence). Never pass keys in command arguments, URLs, or committed files.
- **Settings:** Set non-secret inputs via `KEEPPEEK_URL`, `KEEPPEEK_SOURCE_ID`, `KEEPPEEK_STREAM`, `KEEPPEEK_MODEL`, `KEEPPEEK_CONFIDENCE`, `KEEPPEEK_COOLDOWN_SECONDS` (5 s default per class), and `KEEPPEEK_INFERENCE_FPS`.
- **Bounded queues:** Caps memory by dropping the oldest queued work first:
  - Encoded queue: 4 frames / 8 MiB
  - Decoded queue: 1 frame / 24 MiB
  - Publication queue: 16 events / 16 KiB
  - Single frame: `<= 8 MiB` and 256 fragments
- **Model weights:** Loads Ultralytics `yolo11n.pt` only after auth and media subscription succeed. Ultralytics may download missing weights under its own AGPL-3.0 or enterprise license (KeepPeek distributes no weights). Pass `--detector fake` for weight-free CI or local runs.
- **Opt-in PTZ over WebRTC:** Defaults to `--ptz-mode off`. Pass `--ptz-mode mimic` to log deadzone-clamped pan/tilt tracking vectors without moving hardware. Pass `--ptz-mode live` on continuous-PTZ cameras to send bounded `PtzCommand` pulses with mandatory `PtzStop` cleanup.
- **Licensing:** The handwritten Python service is reference example code under `AGPL-3.0-only`, and Ultralytics YOLO carries upstream AGPL-3.0 / Enterprise terms. KeepPeek's public API under [`api/`](https://github.com/xnorpx/keeppeek/tree/main/api) and generated bindings use the MIT license.

## Verify results in KeepPeek

1. Open **Events** (`/events`) and select the source and UTC date.
2. Inspect event kind, confidence, text, revision, and canonical image. Higher revisions enrich or close the same logical event instead of creating a new detection.
3. Select **Open at this moment** to compare the event against recorded footage in **Keep** (`/keep`), and **Back to event** to return.

Review state and shared bookmarks work identically for external and native events. An attached JPEG, story, or description is event evidence only and does not prove continuous video retention ([Recording and evidence](./recording-and-evidence.md), [Events and activity analytics](./events-and-activity.md)).

## Troubleshooting

| Symptom                                   | What to inspect                                                                                                                 |
| ----------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| Subscription rejected                     | Source visibility, active `source_session_id`, advertised `main`/`sub` H.264/H.265 variant, and client media capabilities.      |
| Publication denied                        | Administrator credential role, enabled and unexpired key, current source session, and advertised event type.                    |
| Processing falls behind                   | Decode/inference rate and bounded queues. Lower `KEEPPEEK_INFERENCE_FPS` or subscribe to `sub` instead of queuing stale frames. |
| Events appear without images              | Two-phase upload/commit completion, descriptor count/byte limits, and explicit attachment availability state.                   |
| Recording continues while detections stop | External process and WebRTC session state. Inference failure never interrupts camera ingest or recording.                       |
| Reconnect produces duplicates             | Preserve logical `event_id`, increment `revision` strictly, and retry with the original `publication_id` on ambiguous commits.  |

Start client development with the MIT-licensed [public API](https://github.com/xnorpx/keeppeek/tree/main/api) and the [computer-vision scenario](https://github.com/xnorpx/keeppeek/blob/main/docs/computer-vision.md). Verify live `ServerCapabilities` before assuming a build enables a given scenario workload.
