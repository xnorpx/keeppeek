# Native camera events

KeepPeek ingests detections and alarm transitions directly from cameras without an external inference service. Supported transports include Reolink Baichuan, Hikvision/Annke/HiWatch ISAPI, Dahua/EmpireTech HTTP CGI, TP-Link Tapo, generic ONVIF PullPoint, and RTSP ONVIF metadata tracks.

Native event processing runs independently of media ingest. An event failure never restarts healthy video or audio, and KeepPeek never changes camera detection rules, regions, or schedules automatically.

Supported detections enter the same catalog as external events and flow to **Events** (`/events`), **Activity** (`/activity`), **Keep** (`/keep`), notification rules, and MQTT. See [Events and activity analytics](./events-and-activity.md) for search and triage. Inspect native event status separately from [Camera and stream health](./camera-health.md).

## Supported adapters and capabilities

| Adapter                                 | Transport & auth                                                                                                                                                                                                    | Recognized event kinds                                                                                                                                                                                                                                                                                                                                      | Images & channel scope                                                                                                                                                     |
| --------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Reolink (Baichuan / `reo-proto`)**    | Native Baichuan alarm push (`StartMotionAlarm` / `AlarmEventList`) over the camera session.                                                                                                                         | `person`, `vehicle`, `animal`, `package`, `doorbell_press` (5 s-deduplicated point event from `visitor` with serialized JPEG thumbnail), and `motion` when `record_generic_motion_events = true`.                                                                                                                                                           | Scoped to the camera's configured Baichuan channel. No automatic failover from a failing Baichuan media session.                                                           |
| **Hikvision / Annke / HiWatch (ISAPI)** | Persistent `GET /ISAPI/Event/notification/alertStream` (multipart XML/JSON, HTTP Digest, no Basic downgrade) or opt-in `[isapi_callbacks]` HTTP push.                                                               | `person`, `vehicle`, `line_crossing`, `intrusion`, `region_entry`, `region_exit`, `tamper`, `alarm`, ANPR, named target collections, and opt-in `motion` (VMD).                                                                                                                                                                                             | Up to 16 explicitly matched JPEGs per event. Channel derives from matching `101/102` (ch 1) or `201/202` (ch 2) URLs. Conflicting URLs fail.                               |
| **Dahua / EmpireTech (HTTP CGI)**       | Persistent `GET /cgi-bin/eventManager.cgi?action=attach&codes=[All]` (multipart `Code=...` / `data={...}`, HTTP Digest, Basic off by default).                                                                      | `person` (`SmartMotionHuman`), `vehicle` (`SmartMotionVehicle`), `line_crossing`, `intrusion`, `face`, `tamper` (`VideoBlind`), `video_loss`, `audio_detected` (`AudioMutation`), `alarm` (`AlarmLocal`), VTO call/access (`Invite`, `CallNoAnswered`, `Hangup`, `BackKeyLight`, `AccessControl`), and opt-in `motion` (`VideoMotion` / `VideoMotionInfo`). | Serialized `snapshot.cgi?channel=<n>` JPEG read (`<= 1 MiB`). Maps 1-based `/cam/realmonitor?channel=<n>` to 0-based event `index=0`.                                      |
| **TP-Link Tapo**                        | ONVIF PullPoint (`2020`, Camera Account), optional `searchDetectionList` polling (`event_poll_interval_secs` over HTTPS/KLAP with Cloud Account), and opt-in UDP `20005` doorbell listener (`doorbell_listen_udp`). | `person`, `vehicle`, `pet`, `package`, `line_crossing`, `tamper`, audio events (`baby_cry`, `bark`, `meow`, `glass_break`), `doorbell_press`, `video_loss`, and opt-in `motion` (`record_generic_motion_events = true`).                                                                                                                                    | Single device or H200 hub child (`child_device_id`). Deduplicates PullPoint and `searchDetectionList` polling by `(device_id, child_id, channel, kind, start_ms, end_ms)`. |
| **Generic ONVIF PullPoint**             | ONVIF Event Service subscription using WS-Security UsernameToken and HTTP Digest (no Basic or token-free downgrade). Uses a 90 s lease and 1–30 s backoff.                                                          | 18 namespace-aware kinds: `motion`, `tamper`, `digital_input`, `audio_detected`, `video_loss`, `line_crossing`, `intrusion`, `region_entry`, `region_exit`, `loitering`, `person`, `vehicle`, `animal`, `face`, `license_plate`, `package`, `object_count`, `doorbell_press`.                                                                               | 0–1 optional JPEG snapshot (`<= 1 MiB`, 2 s budget). Uses one subscription per device IP. Narrow multi-channel devices with opaque `source_tokens`.                        |
| **RTSP metadata (`rtsp-metadata`)**     | ONVIF metadata tracks on existing RTSP workers (supports `vnd.onvif.metadata+gzip`, not EXI). Never contacts an ONVIF Event Service.                                                                                | Same namespace-aware ONVIF event and Profile T/M object mapping as PullPoint.                                                                                                                                                                                                                                                                               | Uses one active main/sub metadata consumer with a 5-second inactivity handoff.                                                                                             |

Unknown topics, arbitrary vendor namespaces, PTZ status, and heartbeats (`videoloss/inactive`, `heartBeat/active`) never become invented motion events. Hardware support across non-fixture ONVIF models and smart-rule firmware dialects depends on the model and firmware. Fixture tests are not firmware certification.

## Enable and verify events

1. Add the camera and verify live video and recording independently in [Camera and stream health](./camera-health.md).
2. Enable the detection rule, schedule, detection region, and notification linkage in the camera's own web or app UI. KeepPeek discovery never writes camera detector settings.
3. Keep the default `[cameras.<name>.events]` `mode = "auto"` unless you need a specific transport.
4. If the camera emits only unclassified motion/VMD, enable **Store generic motion events** (`record_generic_motion_events = true`, default `false`) in camera settings. Explicit `person` or `vehicle` classifications stay distinct.
5. Trigger one known event and open **Events** (`/events`). Select the camera and UTC date, then inspect kind, source, timestamp, and image.
6. Verify matching footage in **Keep** (`/keep`) before enabling alert rules.

A detector-enabled switch on the camera does not indicate active motion. A camera motion rule with a human-only filter does not guarantee an explicit `person` label in notifications. KeepPeek classifies strictly from explicit payload evidence.

## Video walkthrough

Watch camera-origin event triage in **Events** (`/events`) and **Activity** (`/activity`):

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.mp4">Download the Events and Activity review demo</a>.
</video>

## Transport modes and file-only configuration

Configure per-camera event overrides under `[cameras.<name>.events]` in `config.toml`. These fields are file-only, survive ordinary UI camera edits, and apply only after a restart. Replace `<name>` with the existing camera key, and never duplicate a camera entry just to change its event path.

```toml
[cameras.front.events]
mode = "onvif-pullpoint"
metadata_stream = "auto"
snapshots = true
```

| `mode`            | Behavior                                                                                                                                                                                                                                                                                            |
| ----------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `auto` (default)  | Prefer an eligible Reolink, ISAPI, or Dahua CGI adapter. Otherwise use generic ONVIF PullPoint (including Tapo port `2020`) and allow RTSP metadata. ISAPI or Dahua HTTP `404`/`405` hands off to ONVIF after cleanup. Tapo reconciliation and doorbell listeners run with PullPoint deduplication. |
| `vendor`          | Use only the eligible vendor adapter with no generic fallback.                                                                                                                                                                                                                                      |
| `onvif-pullpoint` | Force generic ONVIF PullPoint regardless of video backend. RTSP metadata stays allowed unless disabled.                                                                                                                                                                                             |
| `rtsp-metadata`   | Read metadata from existing RTSP workers without contacting an ONVIF Event Service.                                                                                                                                                                                                                 |
| `disabled`        | Stop native event workers and hide native event capabilities while camera media keeps running.                                                                                                                                                                                                      |

- `metadata_stream`: `auto` (default), `enabled`, or `disabled`. Does not override `vendor` or `disabled`.
- `event_service_url`: optional HTTP(S) URL restricted to the exact configured camera IP with no credentials, query, or fragment.
- `source_tokens`: up to 32 exact camera-supplied opaque identifiers (`<= 256` bytes each). Never guess profile indexes.
- `include_topics` / `exclude_topics`: up to 32 combined namespace-expanded XML topic paths (`<= 1,024` bytes each), such as `{http://www.onvif.org/ver10/topics}VideoSource/MotionAlarm`. Exclusions take precedence.
- `snapshots`: `true` by default. Controls optional ONVIF snapshot downloads.
- `[isapi_callbacks]`: optional camera-to-server HTTP Digest callback listener in `config.toml` for eligible non-Reolink cameras. Callbacks suppress that camera's pull worker to prevent duplicates. Store callback passwords in `secrets.toml` via `{secret:KEY}`.
- `[camera_ingest]`: optional local FTP and SMTP push ingest listener for battery or standalone IP cameras, supporting JPEG snapshots, MP4 clips, and `sleep_when_idle` ("Peek") mode. See [Battery cameras and push ingest](./battery-cameras-and-push-ingest.md).
- `[cameras.<name>.tapo]`: optional Tapo settings including `event_poll_interval_secs` (`searchDetectionList` reconciliation) and opt-in `doorbell_listen_udp` (unauthenticated UDP `20005` listener, keep `false` on untrusted LANs). See [TP-Link Tapo cameras](./tapo.md) and [Configuration reference](./configuration-reference.md#tapo-camera-settings).

KeepPeek reports authentication failures as terminal errors instead of downgrading or retrying across auth policies. See [Configuration reference](./configuration-reference.md#native-camera-events) for field limits and secret-reference rules.

## Event lifecycle, timestamps, and images

| Behavior                       | Rule                                                                                                                                                                               |
| ------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Coalescing**                 | Repeated active observations update one logical event, and an explicit clear closes it. Matching ONVIF PullPoint and RTSP metadata observations deduplicate into one event.        |
| **ONVIF baselines**            | `Initialized` notifications set a baseline without alerting. An already-active baseline must clear before opening a new interval.                                                  |
| **Timestamps (ONVIF)**         | Valid camera UTC from the prior 5 minutes supplies event time. Future, stale, missing, or invalid times fall back to receipt time with `timestamp_source` and `timestamp_reason`.  |
| **Timestamps (ISAPI / Dahua)** | Recording timelines use server receipt time. KeepPeek keeps the camera's original `dateTime` or event time as `camera_time` metadata. Sync device clocks when investigating drift. |
| **Inferred endings**           | ISAPI or Dahua disconnects or a 30-second timeout (ONVIF: 30 s properties, 5 s objects) close the span at its last evidence. This does not prove physical motion stopped.          |
| **Snapshots & boxes**          | Missing or failed snapshots never discard event metadata. Bounding boxes draw only on their matched image, and KeepPeek never substitutes unrelated footage.                       |
| **Observability**              | `/metrics` exports fixed-cardinality `keeppeek_camera_events_*` counters and gauges. Topics, URLs, tokens, and raw XML never appear as metric labels.                              |

## Troubleshooting

| Symptom                         | What to inspect                                                                                                                                            |
| ------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Video works, events do not      | Native event status, device event service, credentials, rule schedule, and channel selection (`101/102` vs. `201/202`, `channel=<n>`, or `source_tokens`). |
| Only heartbeats arrive          | Enable the camera's rule and notification linkage. Enable **Store generic motion events** for unclassified VMD.                                            |
| Generic service unsupported     | Verify the device exposes ONVIF Event Service or RTSP metadata. An ONVIF video profile alone is not enough.                                                |
| Repeated authentication failure | Fix saved credentials and device permissions. KeepPeek never downgrades Digest/WS-Security or guesses passwords.                                           |
| Events have no thumbnail        | Inspect snapshot support and attachment state. Metadata delivery succeeds independently of image capture.                                                  |
| Duplicate-looking cards         | Compare source, event ID, rule, object, and revision. Similar text can represent distinct observations.                                                    |

For wire-level protocol limits and hardware diagnostics, see [ONVIF events](https://github.com/xnorpx/keeppeek/blob/main/docs/onvif-events.md), [Hikvision ISAPI](https://github.com/xnorpx/keeppeek/blob/main/docs/hikvision-isapi.md), [Dahua HTTP CGI](https://github.com/xnorpx/keeppeek/blob/main/docs/dahua-cgi.md), and [TP-Link Tapo](https://github.com/xnorpx/keeppeek/blob/main/docs/tapo.md). For model-based detections, see [External analysis](./external-analysis.md). For alerting and MQTT, see [Notifications and integrations](./notifications-and-integrations.md).
