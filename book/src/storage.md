# Storage, buffering, and disk tradeoffs

KeepPeek moves recorded video from RAM to disk in **1 GOP** minimum write units. You can choose a built-in storage profile (`low-memory`, `balanced`, `low-disk-writes`, `high-durability`, or `custom`) to balance RAM usage, disk wear, and crash-loss exposure.

See [Configuration reference](./configuration-reference.md#recording-storage) for TOML field schemas. See [Recording maintenance](./recording-maintenance.md) for manual deletion and reconciliation. See [Move storage deliberately](./upgrades-and-migrations.md#move-storage-deliberately) to relocate storage roots.

## Four storage tiers

KeepPeek separates RAM buffering, active recording files, finalized archive media, and optional fourth-tier replicas:

```mermaid
flowchart LR
    Ingest["Camera frames (64 MiB ingest queue)"] --> T1["Tier 1: Short-term RAM buffer (short_term_secs)"]
    T1 -->|"Flush interval / RAM cap / viewer / event"| T2["Tier 2: Active MP4 writer (BufWriter + medium_term_secs)"]
    T2 -->|"Finalize (.active -> .mp4)"| T3["Tier 3: Finalized archive + SQLite catalog"]
    T3 -->|"Optional verified copy"| T4["Tier 4: Local ARCHIVE"]
```

| Tier                           | Where it lives                                    | What it holds                                                           | Key limits                                                                              |
| ------------------------------ | ------------------------------------------------- | ----------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| **Tier 1 · Short-term buffer** | Process RAM (`ShortTermBuffer`)                   | Recent encoded frames waiting to batch into disk writes while idle      | `short_term_secs`, `flush_interval_secs`, and global `short_term_max_bytes`             |
| **Tier 2 · Active MP4 writer** | Disk (`*.mp4.active`) + `BufWriter` in RAM        | Fragmented ISO MP4 segments receiving complete GOP fragments            | `medium_term_secs`, `write_buffer_bytes`, and `16 MiB` pending-GOP ceiling per writer   |
| **Tier 3 · Finalized archive** | Disk (`*.mp4`) + SQLite catalog (`recordings.db`) | Immutable, keyframe-indexed recordings ready for playback and retention | `long_term_max_gb`, free-space safety thresholds, and optional `[storage.retention]`    |
| **Tier 4 · Local archive**     | Separate mounted local filesystem (`ARCHIVE`)     | Independently verified replica MP4s and exported evidence clips         | Optional `[storage.archive]`. See [Recording and evidence](./recording-and-evidence.md) |

Cameras with `event-only` or `event-boost` and `event_pre_recording_duration_secs > 0` use a separate RAM ring buffer. That buffer holds up to `30 s` of pre-event video, bounded by `pre_recording_stream_max_bytes` and `pre_recording_global_max_bytes`.

## Minimum write unit: 1 GOP

KeepPeek writes fragmented ISO MP4 files where every `moof`/`mdat` fragment starts with a video keyframe. `MediumTermWriter` holds the current GOP in memory up to `16 MiB` per active writer. When the next video keyframe arrives, it commits the fragment to disk and the SQLite catalog.

- **Direct-write mode (`short_term_secs = 0` and `flush_interval_secs = 0`):** Bypasses Tier 1 (`ShortTermBuffer`) and commits **1 complete GOP** at every keyframe (every `2–4 s` on most cameras). This mode uses the least RAM and limits crash loss, but writes to disk and SQLite most often.
- **Batched idle mode (`flush_interval_secs > 0`):** Holds multiple complete GOPs in Tier 1 while a stream is idle. Every `flush_interval_secs`, it drains on **video keyframe boundaries**. Each idle flush writes one contiguous multi-GOP burst through `write_buffer_bytes` and records all fragments in **one batched SQLite WAL transaction**.
- **Immediate flush on viewers, events, and shutdown:** Opening live view or Keep playback (`RecordingDemand`), receiving an event (`EVENT_LIVE_FLUSH_WINDOW`), or stopping KeepPeek cleanly (`Shutdown`) flushes queued frames immediately. RAM buffering never delays live viewing or event clips.

## Built-in storage profiles

Set `[storage].profile` in `config.toml`, or select a preset in **Settings → Storage & retention → Change storage**. Omitting `[storage].profile` selects `balanced` (`60 s` / `30 s` / `256 KiB` write buffer / `256 MiB` short-term cap).

Explicit fields in `[storage]` override the selected profile for those fields. Setting `profile = "custom"` (or choosing the **Custom** card in Settings) enables manual per-field tuning, with `balanced` defaults for omitted fields.

| Setting                          | `low-memory`                | `balanced`                    | `low-disk-writes`                                  | `high-durability`                             |
| -------------------------------- | --------------------------- | ----------------------------- | -------------------------------------------------- | --------------------------------------------- |
| **Primary goal**                 | Minimize RAM footprint      | Balance RAM, wear, and safety | Minimize IOPS, flash wear, and HDD wakeups         | Minimize crash-loss window with full pre-roll |
| **Best hardware fit**            | Raspberry Pi, SBC, tiny VPS | Home server, desktop, mini-PC | MicroSD card, consumer QLC SSD, USB flash, NAS/HDD | Security NVR without UPS on reliable SSD/NVMe |
| `short_term_secs`                | `0` _(direct write)_        | `60`                          | `300` _(5 min)_                                    | `0` _(direct write)_                          |
| `flush_interval_secs`            | `0` _(direct write)_        | `30`                          | `180` _(3 min bursts)_                             | `0` _(direct write)_                          |
| `short_term_max_bytes`           | `0` _(bypassed)_            | `268435456` (`256 MiB`)       | `1073741824` (`1 GiB`)                             | `0` _(bypassed)_                              |
| `medium_term_secs`               | `900` _(15 min)_            | `1800` _(30 min)_             | `3600` _(60 min)_                                  | `600` _(10 min)_                              |
| `write_buffer_bytes`             | `65536` (`64 KiB`)          | `262144` (`256 KiB`)          | `1048576` (`1 MiB`)                                | `262144` (`256 KiB`)                          |
| `pre_recording_stream_max_bytes` | `16777216` (`16 MiB`)       | `67108864` (`64 MiB`)         | `67108864` (`64 MiB`)                              | `67108864` (`64 MiB`)                         |
| `pre_recording_global_max_bytes` | `67108864` (`64 MiB`)       | `268435456` (`256 MiB`)       | `268435456` (`256 MiB`)                            | `268435456` (`256 MiB`)                       |

### Tradeoff comparison

| Dimension                                 | `low-memory`                       | `balanced`                                    | `low-disk-writes`                             | `high-durability`                     |
| ----------------------------------------- | ---------------------------------- | --------------------------------------------- | --------------------------------------------- | ------------------------------------- |
| **Idle RAM buffer**                       | `0 B` (`ShortTermBuffer` bypassed) | Up to `60–90 s` of streams (capped `256 MiB`) | Up to `5–8 min` of streams (capped `1 GiB`)   | `0 B` (`ShortTermBuffer` bypassed)    |
| **Idle disk bursts & SQLite commits**     | Every GOP (~15–30/min/stream)      | Every `30 s` (~10–15x fewer commits)          | Every `180 s` (~45–90x fewer commits)         | Every GOP (~15–30/min/stream)         |
| **Uncommitted loss on sudden power cut**  | ~1 GOP (`2–4 s`)                   | Up to `60–90 s` of idle footage               | Up to `5–8 min` of idle footage               | ~1 GOP (`2–4 s`)                      |
| **Live-view & event flush latency**       | Immediate                          | Immediate                                     | Immediate                                     | Immediate                             |
| **Segment rotation & pruning chunk size** | `15 min` files (finer pruning)     | `30 min` files                                | `60 min` files (fewer renames, coarser prune) | `10 min` files (fastest finalization) |
| **Pre-recording RAM ceiling**             | Tight (`16 MiB` / `64 MiB`)        | Standard (`64 MiB` / `256 MiB`)               | Standard (`64 MiB` / `256 MiB`)               | Standard (`64 MiB` / `256 MiB`)       |

## Sizing RAM and disk wear

In batched mode, peak idle Tier 1 memory reaches roughly `bitrate * (short_term_secs + flush_interval_secs)` across all recording streams before each flush, clamped by `short_term_max_bytes`:

| Stream bitrate         | `low-memory` / `high-durability` | `balanced` (`60 s + 30 s` peak) | `low-disk-writes` (`300 s + 180 s` peak) |
| ---------------------- | -------------------------------- | ------------------------------- | ---------------------------------------- |
| Substream (`512 kbps`) | `0 MiB`                          | `~5.8 MiB` / stream             | `~31 MiB` / stream                       |
| Main 1080p (`4 Mbps`)  | `0 MiB`                          | `~45 MiB` / stream              | `~240 MiB` / stream                      |
| Main 4K (`8 Mbps`)     | `0 MiB`                          | `~90 MiB` / stream              | `~480 MiB` / stream _(clamped by cap)_   |

**How the global RAM cap behaves:** When total idle Tier 1 memory exceeds `short_term_max_bytes`, KeepPeek flushes the largest idle stream's completed GOPs early to disk. **KeepPeek never drops footage** to stay under `short_term_max_bytes`. It trades longer batching for bounded memory. Setting `short_term_max_bytes = 0` disables the global cap.

### Fixed process memory baselines

Account for these fixed non-Tier-1 ceilings when sizing a small host:

- **SQLite/Turso catalog page caches:** Up to `56 MiB` total (`32 MiB` writer + `16 MiB` reader + `8 MiB` location reader).
- **Storage ingest command queue:** Up to `64 MiB` of queued encoded frames globally.
- **Active MP4 writer pending GOP:** Up to `16 MiB` per open writer.
- **Event pre-recording buffer:** Up to `pre_recording_global_max_bytes` (allocated only when cameras set `event_pre_recording_duration_secs > 0`).

### Reducing total bytes written (TBW)

`low-disk-writes` reduces **write frequency, IOPS, and SQLite commit amplification**. However, continuous recording still writes the same total video bytes each day.

To cut **total gigabytes written per day** on flash media, combine `low-disk-writes` with a camera recording policy:

- `event-boost` records only the low-bitrate substream until an event occurs.
- `event-only` writes nothing while idle.

See [Camera recording policies and pre-recording](./recording-and-evidence.md#camera-recording-policies-and-pre-recording).

## Example `config.toml` configurations

Minimal profile selection:

```toml
[storage]
profile = "low-disk-writes"
```

Profile with overrides (`low-disk-writes` batching with a `512 MiB` RAM cap and `30 min` segments):

```toml
[storage]
profile = "low-disk-writes"
short_term_max_bytes = 536870912
medium_term_secs = 1800
```

Constrained single-board computer (Raspberry Pi / 1–2 GiB RAM):

```toml
[storage]
profile = "low-memory"
```

Custom writer tuning (omitted fields fall back to `balanced`):

```toml
[storage]
profile = "custom"
short_term_secs = 90
flush_interval_secs = 45
write_buffer_bytes = 524288
short_term_max_bytes = 536870912
```

## Capacity safety, retention, and volumes

Buffering profiles control how frames move from RAM into active MP4 segments. Retention and disk-headroom policies operate separately on finalized recordings:

- **Headroom and archive caps:** `long_term_max_gb`, `minimum_free_gb`, `maximum_used_percent`, `warning_free_gb`, `critical_free_gb`, and `cleanup_hysteresis_gb` protect the host filesystem. KeepPeek prunes oldest unprotected finalized files first, or pauses writes cleanly when no eligible file can be pruned. See [Recording storage](./configuration-reference.md#recording-storage).
- **Named storage volumes and metadata placement:** Separate active media, archive media, thumbnails, and the SQLite catalog across disks with `[storage.named_volumes]`. See [Named storage volumes](./configuration-reference.md#named-storage-volumes) and [Move storage deliberately](./upgrades-and-migrations.md#move-storage-deliberately).
- **Retention policies and manual maintenance:** Configure time-based per-camera and event retention in `[storage.retention]`. See [Recording maintenance](./recording-maintenance.md) and [Recording archive recovery](./recording-archive-recovery.md) for explicit deletion, retention pins, and catalog reconciliation.

Restart KeepPeek to apply `[storage]` profile and limit changes. Verify active writer health and playable coverage in **Settings → Storage & retention** and **Recording integrity** (`/recordings`).
