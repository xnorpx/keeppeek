# Camera and stream health

Spot offline cameras, stalled frames, missing keyframes, and storage pressure from one server-authoritative view. Inspect health in the web UI (`/system-health`), the foreground terminal dashboard (`--tui`), or Prometheus metrics (`GET /metrics`).

Open `/system-health/camera/[cameraId]` to test camera logins, switch UDP streams to TCP, and jump to redacted logs. For historical footage coverage, see [Recording and evidence](./recording-and-evidence.md). For alert delivery, see [Notifications and integrations](./notifications-and-integrations.md).

KeepPeek computes camera and stream health once on the server (contract version `1`). Peek, Cameras, Health, camera diagnosis, fleet counts, `--tui`, the control API, and `/metrics` all read that same state. Clients never infer health from UI text, local video decode, or alert severity. Clients must map unknown future states or reason codes to `unknown`, never `healthy`.

![KeepPeek Camera and stream health triage and per-camera diagnosis](./images/screens/08-system-health-diagnosis.png)

## Video walkthrough

Watch prioritized fleet triage on **Health** (`/system-health`), single-camera diagnosis (`/system-health/camera/[cameraId]`), and switching an affected camera to TCP transport:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/health.desktop.triage-diagnosis.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/health.desktop.triage-diagnosis.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/health.desktop.triage-diagnosis.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/health.desktop.triage-diagnosis.mp4">Download the camera health triage and diagnosis demo</a>.
</video>

## Investigate an unhealthy camera

1. Open **Cameras** (`/cameras`) and filter **Not healthy** (every state except `healthy`), or open **Health** (`/system-health`) for prioritized fleet findings.
2. On `/system-health`, inspect the **Server** tab for fleet counts, camera/stream dimensions, host CPU/memory/disks, and WebRTC sources including `live_audio`.
3. Switch to the **Client** tab to inspect this browser's WebRTC session, ICE state, inbound tracks, receive bitrate, packet loss, jitter, RTT, and decoder.
4. Select a camera finding to open **Camera diagnosis** (`/system-health/camera/[cameraId]`). Review **TRANSPORT**, **FRAMES**, **DECODABLE**, **RECORDING**, drop/error counters, and **Pre-recording** memory state, then follow the checklist:
   1. Select **Open the camera on this network** (`http://<ip>`) to check power and reachability.
   2. Select **Test login** (Administrator only) to test saved credentials on the server via `ProbeCameraLogin`. KeepPeek never accepts, returns, or logs plaintext credentials.
   3. Select **Test TCP** (when transport is UDP and the server advertises `keeppeek.runtime-config.v1`) to switch RTSP transport to TCP without editing other settings.
   4. Select **Open logs** (`/settings/logs`) for redacted server diagnostics.
5. Inspect transport, advancing frames, keyframes, and recording progress separately. A connected socket can carry stale or undecodable media, and a live browser picture never proves recording. Open **Recording integrity** (`/recordings`) to check retained coverage.
6. Inspect native camera events and external analysis services separately. Their failures never mark healthy camera media or recording offline.

Health findings reflect live snapshots and clear automatically when positive evidence recovers. They have no dismiss action (acknowledging alerts belongs to the notification inbox). Health views enforce role permissions: if a User can watch video but cannot load fleet health, check [Authentication and access control](./authentication.md). A failed refresh marks the view unavailable without replacing the last server state.

## Foreground terminal dashboard (`--tui`)

When KeepPeek runs in the foreground, `--tui` controls a read-only, non-blocking terminal dashboard:

| Mode           | Behavior                                                                                                                   |
| -------------- | -------------------------------------------------------------------------------------------------------------------------- |
| `--tui auto`   | Default. Starts the TUI when stdin, stdout, and stderr are interactive terminals with screen support. Otherwise logs text. |
| `--tui always` | Requests the TUI. Prints a notice and falls back to plain logs if no interactive terminal exists.                          |
| `--tui never`  | Runs with plain console logs only.                                                                                         |

- **Bounded collection:** Samples server health single-flight every `2 s` and derives warnings from live camera state instead of querying event history. If a sample reaches `>= 5 s` old or collection fails, the header keeps the last snapshot with a `STALE` badge and failure age.
- **Header summary:** Shows host process CPU %, RSS MiB, active viewers, connected and recording video counts, and KeepPeek storage usage and pressure.
- **Per-stream rows:** Shows camera name (plus source ID at `>= 115` columns or on name collisions), Main/Sub video or audio kind, and canonical state. Also shows decimal `kbit/s` bitrate (retaining stale values with a stale label) and report/frame age.
- **Row detail:** Selecting a row shows source ID, media type, recording progress age, counters, and health reason. `0` is a measured value. `—` means unavailable or not applicable.
- **Controls:** Press `Up` or `Down` to move selection, `PageUp` or `PageDown` to page rows, `q` to switch to plain logs while the server keeps running, and `Ctrl+C` to stop the server.

## Authoritative health model

### Evidence dimensions

| Dimension               | Server-observed evidence                                                                         |
| ----------------------- | ------------------------------------------------------------------------------------------------ |
| Configured and expected | Camera configuration, recording policy, and expected stream IDs                                  |
| Transport               | Router lifecycle plus expected vs. connected stream IDs                                          |
| Report freshness        | Monotonic age of the latest periodic ingress report                                              |
| Frame freshness         | Monotonic age of the latest advancing frame counter                                              |
| Decodability            | Monotonic age of the latest advancing video keyframe counter                                     |
| Ingress quality         | Measured FPS plus per-window reconnect, drop, and error deltas                                   |
| Recording               | Requested stream IDs, writer attempts, successful MP4 appends, and bounded writer errors         |
| Battery sleep           | Fresh registration heartbeat with no pending wake request from the optional battery wake service |

### Canonical states

| State          | Meaning                                                                                                   |
| -------------- | --------------------------------------------------------------------------------------------------------- |
| `starting`     | Inside the `20 s` process-startup grace or per-camera session grace on runtime starts and wakes.          |
| `healthy`      | Only healthy state. Required transport, report, frame, keyframe, FPS, and recording evidence is current.  |
| `degraded`     | Media is current, but partial transport, keyframes, recording, FPS, errors, drops, or reconnects failed.  |
| `stale`        | Stream report is missing or stale, or frame counters stopped advancing.                                   |
| `reconnecting` | Transport is reconnecting while recent media evidence stays within the offline threshold.                 |
| `offline`      | Transport lost connection or keeps reconnecting without recent media evidence.                            |
| `stopped`      | Media is not expected, shutting down, stopped, or a registered battery camera is sleeping.                |
| `unknown`      | Server or client lacks authoritative evidence (never counted as connected, fresh, decodable, or healthy). |

### Precedence order

The server evaluates rules in strict order. The first match sets canonical `state` and primary `reason`:

```mermaid
flowchart TD
    E["Evaluate stream evidence"] --> Q1{"Expected and running?"}
    Q1 -->|"No or battery sleeping"| ST["stopped"]
    Q1 -->|"Yes"| Q2{"Startup or session grace (< 20s) and incomplete?"}
    Q2 -->|"Yes"| SG["starting"]
    Q2 -->|"No"| Q3{"Transport reconnecting?"}
    Q3 -->|"Report <= 90s"| RC["reconnecting"]
    Q3 -->|"Report > 90s"| OF["offline"]
    Q3 -->|"Connected"| Q4{"Report or frames stale?"}
    Q4 -->|"Yes"| SL["stale"]
    Q4 -->|"No"| Q5{"Keyframes, recording, FPS, or errors degraded?"}
    Q5 -->|"Yes"| DG["degraded"]
    Q5 -->|"No (all current)"| HL["healthy"]
```

1. Not expected, shutting down, or stopped → `stopped` (`not_expected`).
2. Fresh battery registration with no connected transport and no pending wake → `stopped` (`battery_sleeping`). An accepted wake stays pending until connected media clears it, so wake failures become `reconnecting` or `offline`.
3. Process-startup grace (`< 20 s` uptime) or per-camera session grace (`< 20 s` after a runtime RTSP/Reolink start or battery wake) with incomplete or transiently unhealthy evidence → `starting` (`starting`). Starting a session also clears pre-sleep stream reports so waking cameras do not project `stale` before their first report. A complete healthy snapshot promotes to `healthy` immediately.
4. Reconnecting transport → `reconnecting` (`transport_reconnecting`) while report age is `<= 90 s`, else `offline` (`transport_disconnected`).
5. Missing lifecycle and report → `unknown` (`evidence_unavailable`). Missing report (`no_stream_report`), stale report (`stream_report_stale`), or non-advancing frames (`frames_not_arriving`) → `stale`.
6. Any degraded condition → `degraded`, selecting primary `reason` in order: `transport_partially_connected`, `keyframes_missing`, `recording_not_progressing`, `frames_below_expected`, `ingress_errors`, `ingress_drops`, `ingress_reconnects`. All matching codes appear in `reason_codes`.
7. Missing required evidence dimension → `unknown` (`evidence_unavailable`).
8. All required evidence current → `healthy` (`healthy`).

A connected socket never overrides stale frames, missing keyframes, or stalled recording. A decoded browser frame or fresh capability snapshot never promotes server health.

### Thresholds, jitter, and recovery

All evidence ages use **server monotonic clocks**. Wall timestamps exist for UI formatting only, so clock jumps never mark stale evidence fresh.

| Signal                     | Threshold / rule                                                                                                                                              |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Ingress report cadence     | Published every `10 s`. The first report sets the baseline for cumulative reconnect, drop, and error counters.                                                |
| Startup & session grace    | `20 s` (two ingress report intervals) after process start, or per camera after a runtime RTSP/Reolink start or battery wake.                                  |
| Stream report stale        | `> 30 s` (tolerates one missed `10 s` report without flapping).                                                                                               |
| Reconnecting → `offline`   | Latest stream report age `> 90 s`.                                                                                                                            |
| Frame freshness            | `max(20 s, 3 / expected_fps)`, capped at `120 s`. Also requires a fresh stream report.                                                                        |
| Keyframe freshness         | `3 × configured GOP` (or `3 × observed keyframe interval`), clamped to `30`–`120 s`.                                                                          |
| Recording progress fresh   | `short_term_buffer + flush_interval + 30 s`.                                                                                                                  |
| Minimum frame rate         | `>= 40%` of `expected_fps` (allows automatic half-rate night shutter).                                                                                        |
| Frame-arrival jitter (P99) | Absolute deviation from configured frame interval over a `10 s` window (not WebRTC jitter). Diagnostic only. Max observed frame gap `> 2 s` stays actionable. |

**Asymmetric recovery:** Failing states wait through the bounded debounce thresholds above, while positive evidence recovers immediately:

- An advancing frame or keyframe counter refreshes its age.
- A successful MP4 append clears a bounded writer error.
- Per-report deltas clear prior drop, error, and reconnect penalties.
- A fresh report clears `stale` state.

## Operational outage intervals

KeepPeek projects four independent durable event kinds from health dimensions:

| Event kind              | Scope         | Trigger evidence                                                     |
| ----------------------- | ------------- | -------------------------------------------------------------------- |
| `camera_offline`        | Camera        | No expected transport connected, or aggregate transport disconnected |
| `stream_stale`          | Camera stream | Stream report missing/stale, or frames stopped advancing             |
| `decode_unavailable`    | Camera stream | No recent decodable keyframe                                         |
| `recording_interrupted` | Camera stream | Recording requested by policy, but writer progress stopped           |

Candidate intervals start immediately on evidence loss and track hold-downs and recovery debounce with monotonic time. Under `[operational_events]`, defaults are `warning_hold_down_secs = 15`, `outage_hold_down_secs = 60`, `recovery_debounce_secs = 10`, and `record_short_flaps = false`. Per-camera overrides by ID or IP inherit omitted globals, with bounds `0 s`–`24 h` and `warning <= outage`. See [Operational events](./configuration-reference.md#operational-events).

- Recovery before the warning hold-down discards the candidate unless `record_short_flaps = true`.
- Visible intervals keep one stable event ID. Severity changes, cause changes, and stable recovery increment `revision` and record total duration from initial evidence loss.
- Open intervals restore from the recording catalog after restart, render alongside recording coverage on the timeline, and link from Health findings. KeepPeek persists to the catalog before sending alerts, so provider failures never change or close health intervals.

## Session durations, fleet counts, API, and `/metrics`

**Current-process session durations** reset on server restart or registry replacement and never claim retained archive coverage:

- `session_duration_ms`: longest observed ingress-worker duration across the camera's expected video streams.
- `recorded_main_duration_ms` / `recorded_sub_duration_ms`: video sample durations added only after successful MP4 appends during the current run.
- `recorded_total_duration_ms`: sum across requested streams (can exceed elapsed wall time when Main and Sub record concurrently).

**Fleet counts** aggregate expected video streams separately per dimension (`configured`, `connected`, `fresh`, `decodable`, `recording_requested`, `recording`, `unknown`). Audio freshness stays on each stream snapshot and never folds into video totals.

**Stable API fields:** Every camera and stream exposes `state`, primary `reason`, ordered `reason_codes`, bounded human-readable `detail`, and raw `dimensions`. Automate on `state`, `reason`, and `reason_codes`, not label text. `HealthCommand` (version `1`) returns the protobuf snapshot, including `WebRtcSourceHealthSnapshot.live_audio` timing occupancy and drop counters. See [Calibrating live audio](./recording-and-evidence.md#calibrating-live-audio).

**Prometheus `GET /metrics`** exposes the identical projection. KeepPeek exposes no legacy `online` or `degraded` gauge. Use `camera_info` state labels and explicit dimension gauges instead:

| Metric family                                                                                 | Purpose                                                                            |
| --------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------- |
| `keeppeek_cameras_{connected,fresh,decodable,recording_requested,recording}`                  | Fleet camera counts per independent evidence dimension.                            |
| `keeppeek_video_streams_{configured,connected,fresh,decodable,recording_requested,recording}` | Fleet expected video stream counts per dimension.                                  |
| `keeppeek_camera_info`                                                                        | Per-camera info gauge carrying canonical `state` label.                            |
| `keeppeek_camera_health_dimension` / `_known` (+ per-stream equivalents)                      | Explicit dimension values paired with availability (`_known`) gauges.              |
| `keeppeek_operational_event_active`                                                           | Active operational outage intervals labeled by camera, stream, kind, and severity. |

For a Prometheus scrape and alert rules template (`examples/deploy/monitoring/prometheus-alerts.yml`), see the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples).
