# Events and activity analytics

Find the exact moment a person, vehicle, or alarm appeared across your entire camera fleet, triage what needs attention, and spot patterns over days or weeks without scrubbing through hours of video. **Events** (`/events`) and **Activity summary** (`/activity`) enforce your role and camera grants on every query and work identically for camera-native detections and external AI events.

For recorded timeline playback, synchronized multi-camera review, timelapse, and MP4 clip exports, see [Recording and evidence](./recording-and-evidence.md). For configuring event producers, see [Native camera events](./native-camera-events.md) and [External analysis](./external-analysis.md).

![KeepPeek Events search, confidence scores, and bounding-box review](./images/screens/05-events-detail-activity.png)

## Video walkthrough

Watch **Advanced search** boolean filtering, inspecting the event detail drawer, managing bookmarks, and opening **Activity summary** (`/activity`):

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/events.desktop.search-review.mp4">Download the Events search, review, and Activity demo</a>.
</video>

## Search and triage events (`/events`)

Open **Events** to search authorized cameras by UTC date/time range, camera, event kind, origin, zone, confidence, image availability, text prefix, review state, and bookmarks. Select any card to inspect its canonical preview (with inline clip playback and a **Clip** / **Snapshot** toggle when recorded video exists), metadata, revision, **Open at this moment** in [Keep](./recording-and-evidence.md), **Share recording range** ([Guest review links](./guest-review.md)), or clip export (**Back to event** restores your filters and selection). Check server capability notices before assuming an empty result means no events exist.

### Advanced boolean and hybrid semantic search

Select **Advanced search** (requires `keeppeek.event-search.advanced.v1`) to build nested `AND`, `OR`, and `NOT` trees over `14` indexed predicates (`camera_ids`, `group_ids`, `event_types`, `origins`, `zones`, `missing_zone`, `missing_confidence`, `has_image`, `confidence`, `time_range`, `text`, `workflow`, `producer_ids`, `model_ids`).

- **Strict two-valued null and negation rules:** Every leaf evaluates to `true` or `false` inside the caller's authorized cameras and UTC window—never SQL `UNKNOWN`. Missing `zone` or `confidence` makes positive zone/threshold predicates `false`, so `NOT (zone in ['porch'])` includes events with missing zones, and `NOT (...)` never widens camera authorization or UTC bounds.
- **Hybrid semantic ranking (`keeppeek.event-search.semantic.v1`):** Ranks structured-predicate matches by exact cosine similarity against embeddings supplied by authorized external producers (`Administrator` role). KeepPeek never generates embeddings implicitly and never returns raw embedding vectors in hits, summaries, logs, errors, exports, or planner diagnostics. Embeddings are keyed by `(event_id, model_id, model_version)` and bound to the event's current `revision` (invalidated/cascaded in the same transaction on update or delete). Queries compare only within exact `(model_id, model_version, dimensions)`, filter `minimum_score` before top-K, and tie-break deterministically by `(score DESC, start_time_ms DESC, event_id ASC)`. If semantic storage is unavailable, structured boolean and common search continue normally.
- **Saved searches:** Owner-scoped saved searches persist under `[saved_event_searches]` in `config.toml` (not copied with catalog DB embeddings; see [Saved event searches](./configuration-reference.md#saved-event-searches)). Each entry tracks a revision, flags missing/tombstoned camera or group references, and preserves newer schema versions read-only.

| Advanced search bound          | Limit                                                                                                     |
| ------------------------------ | --------------------------------------------------------------------------------------------------------- |
| Expression depth / AST nodes   | `<= 8` depth / `<= 64` nodes                                                                              |
| Predicate list values / text   | `<= 64` total list values; `<= 256 B` value (`128 B` model/producer); `<= 16 KiB` expression              |
| Cameras / UTC window           | `<= 127` authorized cameras / `<= 31 days`                                                                |
| Candidates / page / URL `expr` | `<= 10,000` candidates / `<= 128` hits per page / `<= 2,048 B` URL param (use saved search ID above that) |

### Review workflow, bookmarks, and canonical previews

- **Review states:** **Reviewed** and **Dismissed** are independent per-identity flags (**Unreviewed** = neither set). Dismissal removes an item from the queue without deleting recordings or attachments, and event updates never reset workflow flags. Counts are server-computed. Bulk actions (**Mark N visible reviewed** / **Mark N selected reviewed**) support up to `128` selected events across pages; undo applies only to acknowledged targets, and stale writes prompt **Reload and retry** while keeping drafts.
- **Identity:** Named credentials retain review state across credential rotation. Trusted-local browsers use a persistent **Local workspace** identity (clearing site storage starts a new workspace; unavailable storage disables mutations instead of silently using an ephemeral ID).
- **Saved bookmarks and retention pins:** Shared with authorized camera viewers; creator or Administrator can edit plain-text notes (up to `1,024` UTF-8 bytes) or delete. The bookmark library has its own source/date/creator filters. Workflow bookmarks and exports do not pin recordings through retention, while explicit retention pins (`keeppeek.bookmarks.v1` / **Pin recording**) protect overlapping finalized recording segments until unpinned; deleted-event references persist for `90 days` as honest metadata-only entries naming missing events, sources, or media.
- **Canonical preview:** Events, Keep, notifications, MQTT, and exports share the same event revision and canonical preview (producer-named attachment, else snapshot → story frame → retained thumbnail by deterministic ordinal/time/ID order). Missing canonical bytes report unavailable instead of silently substituting another image; bounding boxes render only when their coordinate space matches the canonical image. Event `kind` is authoritative; semantic icons are presentation-only.

## Activity summary and temporal analytics (`/activity`)

Open **Events → Activity summary** (or `/activity`, requires `keeppeek.activity-analytics.v1`) for bounded temporal summaries of producer-reported `recording_events` metadata. Activity never reprocesses video, runs object detection, deduplicates real-world objects across cameras, or infers real-world identity, occupancy, or threat totals.

- **Scope and privacy:** Camera authorization is enforced before counting, comparing, or ranking. `reviewed` and `dismissed` workflow filters stay strictly principal-local (global reviewed totals are never computed).
- **Windows and civil timezones:** Choose **Last 24 hours**, **Last 7 days**, or **Last 30 days** (underlying storage always queries UTC half-open `[start, end)`), granularities (`Hour`, `Day`, `Week`, `Month`, `Hour of day (0-23)`, `Weekday vs weekend`), an IANA display timezone, week start (`Monday`/`Sunday`), and **Comparison** (**Previous equal duration**, **Previous calendar window**, or **No comparison**). Civil day/week/month boundaries respect 23/25-hour DST days and leap days; hour buckets record `utc_offset_seconds` and `dst_fold` (spring-forward missing hours are never fabricated); non-hour-offset zones (such as `Asia/Kolkata`) sum interior UTC-hour rollups and scan exact partial edge slices.
- **Measures and confidence bands:** Reports `event_count` (`== distinct_event_count`), clipped interval durations (`total_duration_ms`, `average_duration_ms` excluding zero-length point events, plus `open_interval_event_count`), completeness percentages (`image`, `confidence`, `zone`), and fixed confidence bands: `unknown`, `low [0.0, 0.5)`, `medium [0.5, 0.8)`, `high [0.8, 1.0]`.
- **Completeness and source health:** Retention deletions mark overlapping buckets `partial_retention`. Historical event-source health is never extrapolated backward from present status—cameras are classified per window as `reporting`, `healthy_no_reports`, `missing_health`, `no_expected_source`, or `unknown_history`.
- **Exports and rollup recovery:** Use **Export CSV** or **Export JSON** (capped at `25,000` aggregate rows). Incremental double-buffered rollups degrade safely without blocking canonical event writes if quotas (`500,000` default rows, range `1,000`–`5,000,000`) or integrity checks trip; Administrators can run **Rebuild rollups** for a bounded shadow rebuild (`<= 512` events/tx, `<= 65,536` dirty catch-up IDs) without modifying canonical events.

| Activity bound                | Limit                                                                         |
| ----------------------------- | ----------------------------------------------------------------------------- |
| Time buckets / grouped series | `<= 366` buckets / `<= 64` grouped series / `<= 64` ranked rows per dimension |
| Cameras / `group_by` / range  | `<= 127` authorized cameras / `<= 8` dimensions / `<= 10 years` UTC           |
| Canonical fallback / workflow | `<= 7 days` short-range fallback / `<= 250,000` events workflow scan          |
| Response payload / export     | `<= 1 MiB` serialized response / `<= 25,000` aggregate export rows            |

Further references: [Advanced event search](https://github.com/xnorpx/keeppeek/blob/main/docs/advanced-event-search.md), [Event workflow](https://github.com/xnorpx/keeppeek/blob/main/docs/event-workflow.md), [Event presentation](https://github.com/xnorpx/keeppeek/blob/main/docs/event-presentation.md), [Event Activity Summaries and Temporal Analytics](https://github.com/xnorpx/keeppeek/blob/main/docs/activity-analytics.md), and [Notifications and integrations](./notifications-and-integrations.md).
