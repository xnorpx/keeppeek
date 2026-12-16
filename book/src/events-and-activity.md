# Events and activity analytics

Find when a person, vehicle, or alarm appeared across your fleet, triage alerts, and spot trends without scrubbing hours of video. **Events** (`/events`) and **Activity summary** (`/activity`) enforce your role and camera grants on every query. Both pages handle camera-native detections and external AI events identically.

For recorded timeline playback, synchronized multi-camera review, timelapse, and MP4 clip exports, see [Recording and evidence](./recording-and-evidence.md). To configure event producers, see [Native camera events](./native-camera-events.md) and [External analysis](./external-analysis.md).

![KeepPeek Events search, confidence scores, and bounding-box review](./images/screens/05-events-detail-activity.png)

## Video walkthrough

Watch **Advanced search** boolean filtering, inspecting the event detail drawer, managing bookmarks, and opening **Activity summary** (`/activity`):

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.mp4">Download the Events search, review, and Activity demo</a>.
</video>

## Search and triage events (`/events`)

Open **Events** to filter authorized cameras by time range, camera, event kind, origin, zone, confidence, image state, text prefix, review state, and bookmarks.

**Events** supports **UTC** (default), **Site**, and **Browser** display timezone modes. Switch modes in **Settings → Appearance & time** or from the inline timezone pill in the Events header. Local civil dates and `From`/`To` time inputs map to exact half-open UTC millisecond query bounds (including 23-hour and 25-hour DST days). Event cards, bookmarks, and detail drawers display explicit timezone or UTC offset badges. KeepPeek rejects nonexistent spring-forward times explicitly, and **Open at this moment** links always use timezone-invariant `/keep?at=<ms>` deep links.

Select any card to inspect its canonical preview, metadata, and revision. When recorded video exists, the detail drawer plays the clip inline with a **Clip** / **Snapshot** toggle. From the drawer you can select **Open at this moment** in [Keep](./recording-and-evidence.md), **Share recording range** ([Guest review links](./guest-review.md)), or export a clip. **Back to event** restores your filters and selection. Check server capability notices before assuming an empty result means zero events.

### Advanced boolean and hybrid semantic search

Select **Advanced search** (requires `keeppeek.event-search.advanced.v1`) to build nested `AND`, `OR`, and `NOT` trees over `14` indexed predicates: `camera_ids`, `group_ids`, `event_types`, `origins`, `zones`, `missing_zone`, `missing_confidence`, `has_image`, `confidence`, `time_range`, `text`, `workflow`, `producer_ids`, and `model_ids`.

- **Strict two-valued null and negation rules:** Every leaf evaluates to `true` or `false` within the caller's authorized cameras and UTC window, never SQL `UNKNOWN`. Missing `zone` or `confidence` makes positive zone or threshold predicates `false`. Thus `NOT (zone in ['porch'])` includes events without zones, and `NOT (...)` never widens camera authorization or UTC bounds.
- **Hybrid semantic ranking (`keeppeek.event-search.semantic.v1`):** Ranks structured-predicate matches by exact cosine similarity against embeddings supplied by authorized `Administrator` external producers.
  - KeepPeek never creates embeddings implicitly and never returns raw vectors in hits, summaries, logs, errors, exports, or planner diagnostics.
  - KeepPeek keys embeddings by `(event_id, model_id, model_version)` and binds them to the event's current `revision`. Updates or deletions invalidate or cascade embeddings in the same transaction.
  - Queries compare only within exact `(model_id, model_version, dimensions)`, filter `minimum_score` before top-K, and tie-break by `(score DESC, start_time_ms DESC, event_id ASC)`.
  - If semantic storage is unavailable, structured boolean and standard search keep working.
- **Saved searches:** Owner-scoped saved searches live under `[saved_event_searches]` in `config.toml` (not copied with catalog DB embeddings). See [Saved event searches](./configuration-reference.md#saved-event-searches). Each entry tracks a revision, flags missing or tombstoned camera or group references, and preserves newer schema versions read-only.

| Advanced search bound          | Limit                                                                                                     |
| ------------------------------ | --------------------------------------------------------------------------------------------------------- |
| Expression depth / AST nodes   | `<= 8` depth / `<= 64` nodes                                                                              |
| Predicate list values / text   | `<= 64` total list values, `<= 256 B` value (`128 B` model/producer), `<= 16 KiB` expression              |
| Cameras / UTC window           | `<= 127` authorized cameras / `<= 31 days`                                                                |
| Candidates / page / URL `expr` | `<= 10,000` candidates / `<= 128` hits per page / `<= 2,048 B` URL param (use saved search ID above that) |

### Review workflow, bookmarks, and canonical previews

- **Review states:** **Reviewed** and **Dismissed** are independent per-identity flags (**Unreviewed** means neither is active). Dismissing an item clears it from the queue without deleting recordings or attachments, and event updates never reset workflow flags.
- **Bulk review and counts:** The server computes queue counts. Bulk actions (**Mark N visible reviewed**, **Mark N selected reviewed**) accept up to `128` selected events across pages. Undo applies only to acknowledged targets, and stale writes prompt **Reload and retry** while keeping drafts.
- **Identity:** Named credentials retain review state across credential rotation. Trusted-local browsers use a persistent **Local workspace** identity. Clearing site storage starts a new workspace, and unavailable storage disables mutations instead of silently using an ephemeral ID.
- **Saved bookmarks:** Authorized camera viewers share saved bookmarks. The creator or an Administrator can edit plain-text notes (up to `1,024` UTF-8 bytes) or delete a bookmark. The bookmark library provides its own source, date, and creator filters.
- **Retention pins:** Workflow bookmarks and exports do not protect footage from retention cleanup. Explicit retention pins (`keeppeek.bookmarks.v1` / **Pin recording**) protect overlapping finalized recording segments until unpinned. Deleted-event references stay for `90 days` as metadata-only entries naming missing events, sources, or media.
- **Canonical preview:** Events, Keep, notifications, MQTT, and exports share one event revision and canonical preview. KeepPeek chooses the producer-named attachment first, then snapshot → story frame → retained thumbnail in deterministic ordinal/time/ID order.
- **Missing bytes and overlays:** Missing canonical bytes report unavailable instead of substituting another image. Bounding boxes draw only when their coordinate space matches the canonical image. Event `kind` is authoritative, and icons are presentation-only.

## Activity summary and temporal analytics (`/activity`)

Open **Events → Activity summary** (`/activity`, requires `keeppeek.activity-analytics.v1`) for bounded temporal summaries of producer-reported `recording_events` metadata. Activity never reprocesses video, runs object detection, deduplicates real-world objects across cameras, or infers real-world identity, occupancy, or threat totals.

- **Scope and privacy:** KeepPeek enforces camera authorization before counting, comparing, or ranking. `reviewed` and `dismissed` workflow filters stay principal-local, and the server never computes global reviewed totals.
- **Windows and granularities:** Choose **Last 24 hours**, **Last 7 days**, or **Last 30 days** (storage queries UTC half-open `[start, end)`). Pick a granularity (`Hour`, `Day`, `Week`, `Month`, `Hour of day (0-23)`, `Weekday vs weekend`), an IANA timezone, week start (`Monday` or `Sunday`), and **Comparison** (**Previous equal duration**, **Previous calendar window**, or **No comparison**).
- **DST and non-hour offsets:** Civil day, week, and month boundaries honor 23-hour and 25-hour DST days and leap days. Hour buckets record `utc_offset_seconds` and `dst_fold` without fabricating spring-forward hours. Non-hour-offset zones (such as `Asia/Kolkata`) sum interior UTC-hour rollups and scan exact partial edge slices.
- **Measures and confidence bands:** Reports `event_count` (`== distinct_event_count`), clipped interval durations (`total_duration_ms`, `average_duration_ms` excluding zero-length point events, and `open_interval_event_count`), and completeness percentages (`image`, `confidence`, `zone`). Fixed confidence bands are `unknown`, `low [0.0, 0.5)`, `medium [0.5, 0.8)`, and `high [0.8, 1.0]`.
- **Completeness and source health:** Retention deletions mark overlapping buckets `partial_retention`. KeepPeek never extrapolates historical event-source health backward from present status. Each camera maps per window to `reporting`, `healthy_no_reports`, `missing_health`, `no_expected_source`, or `unknown_history`.
- **Exports:** Use **Export CSV** or **Export JSON** (capped at `25,000` aggregate rows).
- **Rollup recovery:** Incremental double-buffered rollups degrade safely without blocking canonical event writes if quotas (`500,000` default rows, range `1,000`–`5,000,000`) or integrity checks trip. Administrators can run **Rebuild rollups** for a bounded shadow rebuild (`<= 512` events/tx, `<= 65,536` dirty catch-up IDs) without changing canonical events.

| Activity bound                | Limit                                                                         |
| ----------------------------- | ----------------------------------------------------------------------------- |
| Time buckets / grouped series | `<= 366` buckets / `<= 64` grouped series / `<= 64` ranked rows per dimension |
| Cameras / `group_by` / range  | `<= 127` authorized cameras / `<= 8` dimensions / `<= 10 years` UTC           |
| Canonical fallback / workflow | `<= 7 days` short-range fallback / `<= 250,000` events workflow scan          |
| Response payload / export     | `<= 1 MiB` serialized response / `<= 25,000` aggregate export rows            |

Further references: [Advanced event search](https://github.com/xnorpx/keeppeek/blob/main/docs/advanced-event-search.md), [Event workflow](https://github.com/xnorpx/keeppeek/blob/main/docs/event-workflow.md), [Event presentation](https://github.com/xnorpx/keeppeek/blob/main/docs/event-presentation.md), [Event Activity Summaries and Temporal Analytics](https://github.com/xnorpx/keeppeek/blob/main/docs/activity-analytics.md), and [Notifications and integrations](./notifications-and-integrations.md).
