# Recording and evidence

Review recorded footage in **Keep** (`/keep`) using **UTC**, **Site**, or **Browser** timelines. Step frame by frame, compare up to four synchronized cameras, and export SHA-256 verified MP4 clips. KeepPeek treats footage as evidence only after finalizing, keyframe-indexing, and verifying playback. A connected camera or MP4 filename alone never proves an interval is reviewable later.

For event search, boolean/semantic queries, triage, bookmarks, and `/activity` analytics, see [Events and activity analytics](./events-and-activity.md). For storage buffering profiles and RAM vs. disk-write tradeoffs, see [Storage, buffering, and disk tradeoffs](./storage.md). For manual deletion, catalog reconciliation, and archive retention removal, see [Recording maintenance](./recording-maintenance.md). For live stream diagnostics, see [Camera and stream health](./camera-health.md).

## Four-tier storage and archive pipeline

KeepPeek moves encoded camera footage through four explicit storage tiers without re-encoding video:

```mermaid
flowchart LR
    C["Camera ingress (H.264 / H.265)"] --> T1["Tier 1: RAM pre-roll and short-term buffer"]
    T1 --> T2["Tier 2: Active .mp4.active segments"]
    T2 -->|"Finalize and index"| T3["Tier 3: Primary MP4 + SQLite catalog"]
    T3 -->|"Optional verified copy"| T4["Tier 4: Local archive (ARCHIVE)"]
    T3 --> K["Keep timeline and MP4 export"]
    T4 -->|"On-demand range stream or restore"| K
```

## Keep workspaces (`/keep`)

![KeepPeek Keep UTC timeline, event markers, and MP4 evidence export](./images/screens/04-keep-timeline-export.png)

Open **Keep**, choose a camera and recorded day, and select one of five investigation modes:

| Mode          | Purpose                                                                                                                          |
| ------------- | -------------------------------------------------------------------------------------------------------------------------------- |
| **Timeline**  | Inspect footage and event intervals around one playhead, with exact frame stepping, timezone switching, and digital zoom.        |
| **Stories**   | Review exact `story` events published by event sources alongside the **Footage calendar** (only days with a dot are selectable). |
| **Swimlanes** | Compare indexed recording availability across authorized cameras around a shared timeline window.                                |
| **Timelapse** | Plan sparse sampled frames across a range and export a silent MP4 plus SHA-256 JSON provenance manifest.                         |
| **Export**    | Prepare, track, and download standalone evidence MP4s (job creation requires Administrator role).                                |

**Stories note:** Story conclusions and wording belong to the publishing event source. KeepPeek never rewrites them.

### Keep timeline, export, and timelapse walkthrough

Watch navigating **Timeline**, **Stories** and the **Footage calendar**, **Swimlanes**, **Export**, and **Timelapse** in Keep (`/keep`):

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/keep.desktop.timeline-export.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/keep.desktop.timeline-export.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/keep.desktop.timeline-export.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/keep.desktop.timeline-export.mp4">Download the Keep timeline, export, and timelapse demo</a>.
</video>

### Playback, exact frame stepping, and shortcuts

Transport controls (play/pause, skip, position slider, volume/mute, speed, quality, fullscreen) sit below the video and stay separate from [digital zoom](./digital-zoom.md). Stored playback does not transcode unsupported codecs. Retain a browser-compatible H.264 stream when browsers must play recordings directly.

| Input            | Action                                                                                          |
| ---------------- | ----------------------------------------------------------------------------------------------- |
| `Space`          | Toggle play/pause.                                                                              |
| `J` / `K` / `L`  | Reverse shuttle / pause / forward shuttle.                                                      |
| `Left` / `Right` | Step previous/next recorded frame when paused at `1.0x` (pans when digitally zoomed & focused). |
| `[` / `]`        | Set export range start / end at the current playhead.                                           |

To inspect adjacent pictures in **Timeline**, pause playback and use **Previous recorded frame**, **Next recorded frame**, or `Left`/`Right`. KeepPeek verifies sample order (including duplicate-timestamp pictures) from a random-access GOP bounded to `4,096` samples, `10 s`, and `32 MiB`. **Recorded frame** shows the active-timezone recording position with an explicit timezone label and syncs timeline and export handles. **Source presentation** also appears when original camera timing differs. Use **Read selected frame time** for active-timezone screen-reader announcements and **Play recording** to resume. Gaps, recording changes, or unresolvable source timing keep the last shown picture and explain why. Older recorders or browsers without exact decoding fall back to estimated frame-rate stepping (variable-rate media may skip or repeat pictures).

### Synchronized multi-camera comparison

In **Keep**, open **Compare with** and use **Add camera** or **Group** to compare up to `4` cameras on one shared playhead. Compact screens run `2` active decoders. Groups larger than four load the first four authorized cameras with a notice. **Remove** drops a camera, and dropping to one returns to single-camera view at the shared time.

- **Navigation:** **Play**, **Pause**, **Speed**, 5-second seek buttons, the timestamp seek input (**Go to time**), and **Previous event** / **Next event** drive one shared clock. Event stepping covers the active civil day (up to `256` events/stream with a truncation notice). While paused on a focused camera supporting exact stepping, **Prev frame** / **Next frame** steps that camera's verified picture. Sibling cameras seek to the stepped UTC timestamp without claiming identical frame boundaries.
- **Drift and codec diagnostics:** Each tile shows its latest presented frame time (with explicit timezone label), stream/codec, and **Diagnostics**. Diagnostics report drift, forward buffer, audio state, and correction count. Drift of `100`–`250 ms` uses a bounded `3%` rate slew. Drift `> 250 ms` seeks once buffered and shows **Synchronizing** with measured offset until back within tolerance (`750 ms` minimum between corrections per player). After two failed paused corrections, **Retry recording** reopens that camera. Gaps show explicit gap status and rejoin when playable footage resumes. Unsupported codecs name the stream and codec instead of showing a gap.
- **Audio, focus, and export:** **Audio** selects the single audible camera (**Mute** / **Unmute**). Tiles show active, muted, unavailable, or configured audio-offset state. **Focus** sets decoder priority, paused frame-step target, and export camera. Mark up to `2 min` with **Set range start** / **Set range end**, then choose **Export focused camera** (**Back to comparison** restores cameras, focus, audio, range, and playhead). **Single camera** exits to the focused camera. **Back to event** returns to Events.
- **Session behavior:** Browser storage remembers playback speed and mute. Pausing, seeking, or changing focus or audio updates the URL. **Copy link to this moment** captures the live playhead while playing. Hidden tabs release players and reopen on return. Disconnects clear views and reopen paused at the last shared instant. Unavailable cameras in a link still open remaining authorized cameras.

### Keep on phones

In portrait, Keep shows a compact camera/date row, player, and horizontal timeline. Tap the camera or date to open **Camera and date** (search or wrap-around previous/next camera on available days only). Tap **Playback options** for volume, speed, quality, **Copy link to this moment**, and **Refresh recordings** (**Done**, close, `Escape`, or browser Back returns focus without resetting playback). In multi-camera comparison on phones, **Comparison options** groups camera, audio, speed, time seek, and range controls. All five modes remain accessible.

### Bounded timelapse review and silent MP4 export

Open **Timelapse** in **Keep** to inspect quiet periods via sparse sampled frames without loading continuous video. Choose **Last 15 min**, **Last hour**, or **Custom** (absolute UTC milliseconds, unaffected by DST transitions). Set cadence by target count or second interval, and review lazily loaded thumbnails. Selecting any sampled frame opens **Timeline** at its exact UTC source timestamp.

Unavailable ranges (`Missing`, `Retained`, `Privacy`, `UnsupportedCodec`, `Corrupt`, `OpenRecording`) render as explicit gap cards. KeepPeek never repeats a stale frame across a gap.

Generating a timelapse MP4 (**Generate Silent MP4**) is a separate Administrator action using a capability-gated local FFmpeg worker (`libx264` / `libopenh264`, fixed safe arguments). Output is always **silent** (`-an`, never carries source audio) and is a time-compressed derivative rather than continuous source evidence. Optional timestamp overlays and the manifest timezone field resolve in order: camera privacy-schedule timezone, `[server].site_timezone`, then `UTC` (see [Server settings](./configuration-reference.md#server-settings)). The companion SHA-256-verified JSON provenance manifest (`schema_version = 1`, **Manifest JSON**) records exact UTC source timestamps, `(recording_id, fragment_sequence, sample_ordinal)` identities, sampling settings, and omitted gap intervals. Source recordings remain read-only and immutable.

| Timelapse bound           | Limit / default                                                                              |
| ------------------------- | -------------------------------------------------------------------------------------------- |
| Requested range           | `<= 31 days` (`2,678,400,000 ms`)                                                            |
| Sampled frames            | `<= 3,600` (deduplicated, tolerance default `10 s`, max `300 s`)                             |
| Output dimensions & FPS   | `64×64` to `1920×1080` (even dimensions), `1`–`30 FPS`                                       |
| Output size / source read | `<= 512 MiB` MP4 / `<= 4 GiB` source read budget                                             |
| Concurrency & thumbnails  | `1` generating job globally and per requester, `<= 2` thumbnail fetches (`64 MiB` cache)     |
| Explicit confirmation     | Required at `>= 600` samples or `>= 64 MiB` estimated output. Gaps require **Allow partial** |

See [Bounded Timelapse Review and Export](https://github.com/xnorpx/keeppeek/blob/main/docs/timelapse.md).

### UTC rules and explicit gaps

Storage, SQLite/Turso catalog records, MP4 filenames, and wire APIs stay 100% **UTC**. Keep supports **UTC** (default), **Site**, and **Browser** viewing timezone modes. Switch modes in **Settings → Appearance & time** or from the inline timezone pill in Keep's header. **Site** mode uses `[server].site_timezone` when configured, or the detected host timezone otherwise (see [Server settings](./configuration-reference.md#server-settings)).

Selecting a local civil date queries the exact half-open UTC millisecond window `[start_ms, end_ms)`. Civil-day timelines handle 23-hour spring-forward days and 25-hour fall-back days cleanly. During repeated fall-back fold hours, labels add explicit UTC offset markers such as `-07:00` and `-08:00`. Switching timezone modes updates the timeline axis, calendar dots, playhead, frame-step readout, screen-reader frame-time announcements, and export range inputs without reloading media.

Switching cameras keeps the exact UTC instant even if the destination camera has a gap. Switching recorded days preserves the civil clock time in the active timezone. Deep links using `/keep?at=<ms>` keep absolute Unix UTC milliseconds and open the exact same instant across timezones. KeepPeek never silently jumps an unavailable timestamp to the latest clip. Gaps stay visible with **Previous recording** and **Next recording** actions (searching `±5 min` within the active day) or direct timeline selection. Loading, no recorded days, unavailable footage, and decode failures are distinct states.

## Copy a recording moment

Use the link icon in Keep's command bar (or beside **Open at this moment** in Events) to copy an authenticated `/keep` deep link. Copying reads the current clock without pausing, seeking, or changing history. If the browser denies clipboard access, lacks support, or exceeds `2.5 s`, a dialog selects the URL in a read-only field for manual copy. Press `Escape` to close it and restore focus.

These links require server authentication and camera authorization. They are not public shares and contain no access keys, session IDs, media URLs, or file paths. Treat camera IDs and event filter context as private operational data. Inspection zoom crops are never included.

| `/keep` query parameter                      | Meaning                                                                                                                                                                                                     |
| -------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `camera`                                     | Server-provided camera source identifier.                                                                                                                                                                   |
| `at`                                         | Absolute Unix UTC timestamp in integer milliseconds (wins over conflicting `date` and opens the same instant in any timezone).                                                                              |
| `date`                                       | With `at`, Keep writes the canonical UTC `YYYY-MM-DD` for portable links and opens the active civil day containing `at`. Without `at`, Keep reads and writes `date` as a civil date in the active timezone. |
| `stream`                                     | Requested preference: `auto`, `high`, `low`, `main`, or `sub`.                                                                                                                                              |
| `mode`                                       | Omitted for Timeline. Otherwise `stories`, `swimlanes`, `timelapse`, or `export`.                                                                                                                           |
| `event`                                      | Optional event identifier.                                                                                                                                                                                  |
| `returnTo`                                   | Optional verified local `/events` route preserving supported filters and selected event.                                                                                                                    |
| `compare`, `audio`, `rangeStart`, `rangeEnd` | Optional synchronized comparison cameras (`2`–`4`), audio camera, and marked range (`<= 2 min`).                                                                                                            |

KeepPeek restores playback for retained, supported media within `max(1 s, 1 source frame)`. Missing and unauthorized cameras share one unavailable-or-not-authorized message. Malformed links fail visibly instead of substituting another camera.

## Export evidence

Administrators can export up to `2 minutes` of continuous or explicitly partial retained footage from **Keep → Export** as a standalone MP4. The normal path avoids re-encoding. Timestamp burn-in requires a configured re-encoding worker and otherwise fails explicitly. Opening export from an event seeds `±15 s` around the event while preserving camera, stream, event revision, filters, and **Back to event**.

- **Lifecycle states:** `running`, `ready`, `partial`, `failed`, `cancelled`, `expired`.
- **Job guarantees:** KeepPeek deduplicates identical running jobs and offers an existing matching `ready` file before creating a new one. It names every missing interval before allowing a `partial` export. Jobs stop after `30 s` without progress or `5 min` total runtime. KeepPeek removes partial files on failure or cancel, marks interrupted jobs `failed` and retryable after restart, and re-verifies SHA-256 before download.
- **Retention and scope:** Ready files expire after `24 hours`. Bounded job history retains up to `500` jobs for `30 days`, scoped to the creating Administrator identity. A `partial` file covers only its available intervals. Never describe it as continuous coverage.

To share a completed export or recording range externally without creating a KeepPeek account, see [Guest review links](./guest-review.md).

## Events search and Activity analytics

See [Events and activity analytics](./events-and-activity.md) for boolean and hybrid semantic event search, per-identity review states, bookmarks, retention pins, and `/activity` temporal summaries.

## Camera recording policies and pre-recording

Each camera uses one recording policy in its camera settings (see [Camera defaults and camera entries](./configuration-reference.md#camera-defaults-and-camera-entries)):

| Policy        | Behavior                                                                                                  |
| ------------- | --------------------------------------------------------------------------------------------------------- |
| `off`         | Records no video. Intentional and never reported as a gap.                                                |
| `sub`         | Records substream continuously.                                                                           |
| `main`        | Records main stream continuously.                                                                         |
| `both`        | Records main and substream independently.                                                                 |
| `event-boost` | Default. Records substream continuously, switches to main at a keyframe on events, then returns to sub.   |
| `event-only`  | Records selected `main` or `sub` stream only for accepted events plus available pre-event memory history. |

- **Pre-recording memory buffer:** `event-only` and `event-boost` accept `0`–`30 s` of in-memory pre-event history (default `0 s`). Default RAM ceilings are `64 MiB` per stream and `256 MiB` globally (`balanced`, `low-disk-writes`, `high-durability`). The `low-memory` storage profile lowers these ceilings to `16 MiB` per stream and `64 MiB` globally ([Storage, buffering, and disk tradeoffs](./storage.md)).
- **Pre-roll boundaries:** In `event-boost`, KeepPeek delays continuous sub writes up to the configured pre-roll so main-stream history can replace them cleanly. A crash can lose uncommitted delay, and memory pressure shortens history. Recordings always start at a retained decodable keyframe, so startup, long GOPs, or byte limits can shorten the interval. KeepPeek omits audio packets that cross the video boundary without re-encoding. Restart, privacy activation, reconnect, or storage pause clears pre-event history.
- **Downgrading from `event-only`:** Before downgrading to a version without `event-only` support, switch policies, set pre-recording to `0`, and back up configuration (committed media needs no conversion).
- **Runtime profiles and write-failure recovery:** When a runtime profile reports a camera **Degraded**, new recording input stops while live viewing can continue. This occurs after rejected storage settings, queue/acknowledgement failure, or an active input write failure. **Pending** awaits writer acceptance. **Applied** proves configuration acceptance only (verify retained footage in **Recording integrity**). After fixing settings or storage, save or discard profile edits and select **Reapply active policy** in **Settings → Runtime profiles**. Idle event recording and ordinary writes do not clear a latched write failure automatically.
- **Admission vs. retention:** Recording policies control admission, not independent per-event-class retention deadlines. Storage pressure can shorten coverage ([recording policy audit](https://github.com/xnorpx/keeppeek/blob/main/docs/recording-policy-audit.md)).

## Local fourth-tier archive (`ARCHIVE`)

KeepPeek separates RAM buffering, active recording files, finalized primary media, and the optional fourth **ARCHIVE** tier. **ARCHIVE** stores a verified replica on a mounted local filesystem. It differs from the `archive` named-volume placement role, which relocates primary files without creating a second replica. Offsite providers are not yet supported.

1. As Administrator, create a private directory owned by the recorder account on a mounted local disk. Do not overlap primary or metadata roots.
2. Configure target ID, root, limits, and optional source filter in **Settings → Storage & retention → Local archive** ([Fourth-tier local archive](./configuration-reference.md#fourth-tier-local-archive)). Save with expected-revision verification (**Reload archive settings** discards drafts). Restart KeepPeek, test the destination, and refresh jobs (a pending probe is not a passing test).
3. Queue manual copies of finalized recordings or exports, or enable automatic copying after minimum age. An empty source list selects all. Copies verify the replica independently. Refresh before retrying uncertain results because duplicate replies reconcile by durable job ID.

- **Playback and primary eviction:** Primary eviction defaults **off**. Enable automatic eviction deliberately or approve **Evict primary** per job (verified against archive integrity, active reader leases, and retention holds). Evicted recordings remain indexed in Keep and stream needed byte ranges directly from archive with the notice **ARCHIVE — Playing from archive. Startup and seeking may take longer.** Use **Restore primary** to transfer a verified copy back.
- **Archived exports:** After local export expiry or pruning, open **Keep → Export → Find completed exports** (same account, no segment selected). It lists up to `64` verified archived exports newest-first. Older exports remain accessible by job ID. Active camera privacy hides and blocks downloads, and each download verifies the mounted target.
- **Cancellation and offline mounts:** Cancel stops cancellable copy/restore jobs and cleans partial staging (**Retry / finish cleanup** keeps job identity and waits for acknowledged cleanup). Durable primary eviction intents cannot be cancelled and must reconcile. An offline archive mount marks archive health unavailable without blocking live recording ingest. Never substitute a missing mount.

For archive retention deletion, platform primary-protection rules (`fs-verity`, NTFS handles), and catalog exclusion semantics, see [local archive retention](./recording-maintenance.md#administrator-confirmed-local-archive-retention). For offline recovery, see [Recording archive recovery](./recording-archive-recovery.md).

## Prove recording integrity (`/recordings`)

Open **Recording integrity** (`/recordings`) to verify retained footage before an incident occurs. It pairs effective camera policy, live writer timestamps, finalized playable coverage (`24 h`, `7 d`, `30 d`), estimated daily growth, and explicit gap causes. Gap causes cover `source silence`, `transport outage`, `stale frames`, `decode failure`, `writer failure`, `disk pressure`, `retention deletion`, `storage migration`, `catalog mismatch`, and `unknown`, with links to nearby footage, health, and logs.

See [Recording integrity and coverage](./recording-maintenance.md#recording-integrity-and-coverage-recordings) for fleet states, filter and pagination bounds, and maintenance workflows. On legacy Unix recording roots, never manually remove private recovery subdirectories left after an interrupted header write. See [recording integrity](https://github.com/xnorpx/keeppeek/blob/main/docs/recording-integrity.md) and [Recording archive recovery](./recording-archive-recovery.md).

## Compare RTSP source clocks

Use these advanced diagnostic logs when troubleshooting camera A/V drift or RTSP clock resets.

RTSP streams log `camera.rtsp.source_timing` (`RTSP source timing`) at info level on completed sessions and failed `PLAY` attempts with accepted RTP. To sample periodic entries, enable `keeppeek::rtsp::timing=trace`. The first enabled collection starts one `5-minute` window per recorder process. Reconnects and toggles do not extend that window. Each single-track media stream with accepted RTP emits its own entry, keyed by `session_uuid_0..3` and `camera_uuid_0..3` (unregistered cameras log `camera_registered=false`).

| Log field                                                       | Meaning                                                                                                                            |
| --------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `first_rtp_ticks`, `latest_rtp_ticks`, `clock_rate_hz`          | Raw 32-bit RTP timestamps (`elapsed_ticks * 1000 / clock_rate_hz = ms`). Use extended fields across wrap.                          |
| `missing_sequence_numbers`, `backward_timestamp_steps`          | Sequence gaps and backward PTS steps. Reordering can cause backward steps, and neither field alone proves a clock reset.           |
| `sender_rtp_ticks`, `sender_ntp_seconds`, `sender_ntp_fraction` | Latest matching RTCP SR RTP/NTP clock from the camera. These fields may be absent or inaccurate.                                   |
| `latest_audio_minus_video_play_us`                              | Audio minus video position on the camera PLAY timeline. Positive values mean audio leads video, and interleaving affects readings. |

These readings precede transcoding, timeline normalization, and presentation offsets. Measure audible sync with a flash/tone preview or a physical clap. Newly recorded RTSP files retain per-sample source timing for the file's lifetime, while older files retain stored PTS only. If long GOPs or repeated clock jumps exhaust a file's metadata budget, KeepPeek logs `recording recovery budget exhausted`. It preserves the valid prefix and rotates at the next keyframe, leaving a coverage gap until that keyframe.

## Calibrating live audio

Open a camera's **Audio synchronization** settings and select **Live audio** to align live audio and video on the Main or Sub stream:

1. Produce a visible sound (such as a clap) on the target stream. Listen across several repetitions to separate constant offset from jitter.
2. Enter a whole-millisecond offset from `-200` through `+200`. Use a **positive** offset to delay early audio. Use a **negative** offset to delay video when sound arrives late (preview shows added video latency).
3. Select **Apply preview** to test in the current viewer, or **Reset preview** to restore saved timing. Save as the camera default or a per-stream override (`0` disables correction, **Inherit** uses the camera default).

Live timing is independent of recorded-audio sync and never changes stored recordings or exports. Live diagnostics show saved vs. applied timing separately from browser jitter-buffer delay. `HealthCommand` and camera health expose `live_audio` held bytes, held encoded video frames, and capacity or expiry drops. Rising drops indicate that audio holding exceeded the server's time or memory budget. Measurements end at the server listener handoff. Camera capture, external transcoders, speakers, and physical distance require separate measurement.

Further references: [recording integrity](https://github.com/xnorpx/keeppeek/blob/main/docs/recording-integrity.md), [exact frame step](https://github.com/xnorpx/keeppeek/blob/main/docs/exact-frame-step.md), and [evidence exports](https://github.com/xnorpx/keeppeek/blob/main/docs/evidence-exports.md).
