# Recording maintenance

Use `/recordings` to prove every camera records as configured. Use `/recordings/maintenance` for permanent, typed-confirmation deletion, catalog reconciliation, and fourth-tier local archive retention.

Reading `/recordings` requires **User** access. All deletion, reconciliation, and archive-retention mutations require **Administrator** access and the matching server capability. Never delete recording files directly on disk. Never clear catalog rows or private staging directories manually.

## Video walkthrough

Watch Administrator recording deletion preview, typed `DELETE N` confirmation, durable ledger execution, and bounded catalog reconciliation on `/recordings/maintenance`.

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/recordings.desktop.maintenance.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/recordings.desktop.maintenance.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/recordings.desktop.maintenance.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/recordings.desktop.maintenance.mp4">Download the recording maintenance demo</a>.
</video>

## Recording integrity and coverage (`/recordings`)

**Recording integrity** (`/recordings`, backed by WebRTC `RecordingCoverageCommand`) joins camera policy, live writer telemetry, finalized fragments, and the deletion ledger. It proves whether requested streams actually record. The view refreshes every 30 seconds while visible and links Administrators to **Maintenance** (`/recordings/maintenance`) and **Open Keep** (`/keep`).

| Element                        | Current contract & bounds                                                                                                                                                                                                                                      |
| ------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Fleet states**               | `healthy`, `degraded`, `paused_by_policy`, `not_configured` (shown only when nonzero), `unknown`. Policy-disabled streams produce no unexpected gaps.                                                                                                          |
| **Playable coverage**          | Counts **only** finalized, random-access fragments with indexed keyframes (merges gaps ≤1 ms). Ongoing trailing gaps keep `end_ms: null` (`observed_end_ms` marks snapshot time).                                                                              |
| **Filters & intervals**        | `24h`, `7d`, `30d` (API max 31 days), camera search (≤128 chars), state, stream (`main`/`sub`), group, and minimum camera gap (`≥1m` to `≥1h`).                                                                                                                |
| **Pagination & detail bounds** | 25 cameras/page (API 1–50), bound to `catalog_revision` with 15-minute `page_token` expiry (HTTP `409` resets pagination). Up to 256 exact ranges and 256 deletion intervals per stream (10,000-entry ledger). Strips use 15m/1h/6h buckets with exact totals. |

See [Recording and evidence](./recording-and-evidence.md#local-fourth-tier-archive-archive) for fourth-tier archive setup and playback. See the [recording integrity guide](https://github.com/xnorpx/keeppeek/blob/main/docs/recording-integrity.md) for Prometheus `/metrics`.

## Storage safety invariants

- **Manual vs. automatic retention:** Automatic retention runs separately from manual deletion. Active manual claims exclude recordings from automatic retention and new playback or export resolution until a terminal state.
- **Named storage volumes:** Deletion follows each recording's catalog owner, including relocated recordings. The bound root must stay online and writable. Deletion blocks while readers or unfinished moves hold the object, and interrupted jobs keep capacity ownership until checkpoints finish.
- **Active files (`.active`):** Startup keeps `.active` files and catalog rows in every root intact. Writers create `.active` files exclusively and fail instead of truncating or replacing an existing path.
- **No side-effect deletions:** Workflow bookmarks do **not** protect footage. Only explicit retention pins (`keeppeek.bookmarks.v1` / **Pin recording**) protect overlapping finalized segments until unpinned. Deleting source recordings never deletes ready exports, and KeepPeek never adopts or deletes unknown files automatically.

## Plan-then-confirm recording deletion (`/recordings/maintenance`)

This workflow requires **Administrator** access and `keeppeek.recording-maintenance.v1` over WebRTC. Before deleting irreplaceable footage, retain an evidence export or [archive recovery copy](./recording-archive-recovery.md) and test it independently.

### Deletion runbook

1. Open **Recording integrity → Maintenance** (`/recordings/maintenance`, **Recordings** tab). You can also select **Review deletion** in Keep's export-range view to pass the camera, stream, and UTC interval.
2. If you came from Keep, close it to release its playback cursor.
3. Select **Camera**, **Stream** (`Sub` or `Main`), **Reason** (**Operator cleanup** or **Privacy request**), and half-open **Start (UTC)** / **End (UTC)** bounds (`[start, end)`).
4. Select **Preview deletion**.
5. Review every whole-recording boundary, byte total, catalog revision, gap, bookmark, related export, and stated consequence. You cannot proceed if the selection includes active, protected, retention-pending, unknown-end, or identity-unavailable recordings.
6. Close competing playback and wait for active exports to finish.
7. Type the exact prompt text (for example `DELETE 1`) and select **Delete permanently**. Select **Keep recordings** to dismiss, or **Cancel job** to cancel prepared or queued work.
8. Track per-object outcomes. Use **Refresh job** after disconnects, **Retry failed objects** for recoverable failures, and **Download report** for a redacted JSON record without nonces or host paths.

A failed confirmation consumes its server nonce. Select **Refresh preview**, review the new snapshot, and enter the prompt text again. Losing Administrator access or the capability immediately discards the active review and any late preview responses.

### Scope, durability, and crash-recovery contract

- **Whole-object scope:** Maintenance addresses stable source, stream, and recording IDs only (never display names or caller paths). It selects every **whole recording** overlapping `[start, end)` without trimming boundary files.
- **Hard limits:**
  - **≤128 objects/plan** and **≤31-day range**
  - **≤4,096 catalog rows inspected** (exceeding limits fails explicitly instead of returning partial scope)
  - **10-minute** plan expiry across wall and monotonic clocks (restart invalidates prepared plans)
  - **≤128 prepared plans** and **≤256 confirmed/cancelled jobs**. KeepPeek may prune expired or terminal records older than 30 days and never evicts unresolved claims.
- **Identity binding & concurrency:** Preparation locks an opaque device/file fingerprint, catalog revision, requester identity, and hashed nonce. One deletion worker runs at a time, shares the configuration-update lock with restore/access/export retries, and re-evaluates session authorization before filesystem mutations. Confirmation stays idempotent across lost replies and restarts.
- **Restart recovery:** Startup runs a **2-second bounded recovery pass** before recording pipelines start. It settles catalog completion **only** when staging-directory identity and absence prove unlink finished. It never moves or deletes present media. Abandoned `Working` items report `Failed` and keep reservations for authenticated **Retry failed objects** (even on cancelled jobs). Cancelling interrupted work never releases a claim without positive identification of the original file.
- **Audit evidence:** Access audit links outcomes to the durable job ID. Structured `recording_maintenance` logs record requester, scope, expanded bounds, reason, revision, counts, and outcome (`hold_override` is always `false`). KeepPeek redacts paths, nonces, and raw failures.

| Job / object state | Meaning                                                                                                                    |
| ------------------ | -------------------------------------------------------------------------------------------------------------------------- |
| `Prepared`         | Short-lived preview waiting for confirmation. No recordings reserved.                                                      |
| `Expired`          | Plan timed out or catalog restarted. Repeat **Preview deletion**.                                                          |
| `Queued`           | Confirmation and per-object ledger committed atomically. Ready for execution.                                              |
| `Working`          | Live deletion worker owns the object.                                                                                      |
| `Staged`           | Worker moved the file into private maintenance staging with a durable directory-identity checkpoint.                       |
| `Deleted`          | Unlink succeeded and catalog recorded completion (irreversible).                                                           |
| `Failed`           | Deletion did not finish. Claim stays active for inspection or **Retry failed objects**.                                    |
| `Cancelled`        | Unstarted objects do not run. Already-deleted objects stay deleted. Failed or staged items stay inspectable and retryable. |

## Administrator-confirmed local archive retention

Fourth-tier local archive copies (**Settings → Storage & retention → Local archive**, requiring `keeppeek.local-archive-retention.v1`) protect the **last verified copy** during retention deletion. Setting **Archive retention days** (`retention_days`, blank for indefinite) makes verified replicas eligible for preview only. **Expiry alone never deletes any archive copy.**

### Archive deletion runbook

1. Open **Settings → Storage & retention → Local archive**.
2. Select **Preview archive deletion** on one ready job, or **Preview expired archive copies** for one page of up to **16** eligible jobs.
3. Review the target ID, object IDs, bytes, verification timestamp, and per-item eligibility (`Eligible for deletion`, `Within retention period`, `Restore the primary copy first`, `Verified primary unavailable`, `Preservation hold or maintenance`, `An active reader is using this object`, `Awaiting fresh verification`).
4. Select **Confirm archive deletion** to queue **only** the eligible items on that page. Preview and confirm each additional page separately.
5. Select **Cancel queued archive deletion** before execution starts if you need to stop the job.

### Last-verified-copy protection rules

- **Two-copy proof & durable staging:** Before claiming a job, the worker checks both complete copies within one `operation_timeout_secs`. It records retirement intent, quarantines the archive, and records staging. It then re-checks the staged archive and protected primary in the same turn before unlinking. Restart resumes from the last durable step.
- **Evicted primaries & expired exports:** Evicted recordings require a completed **Restore primary** before archive deletion. Expired exports with retired primaries keep their archive copy. Holds, active readers, changed media, or unavailable primary storage block deletion (`archive_deletion_blocked`).
- **Staged restore fence:** KeepPeek refuses archive deletion while a pending restore would replace the database or change or disable the active `[storage.archive]` target ID or root.
- **Permanent catalog exclusion:** After acknowledgement, KeepPeek records the deletion in the catalog. It permanently excludes that recording or export from automatic archiving and the manual copy picker while that catalog remains active.

| Server platform             | Surviving-primary protection requirement before archive deletion                                                                                                                                                                                                                                                                                                 |
| --------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Windows (NTFS)**          | KeepPeek holds a writer-excluding read handle on the primary throughout archive deletion.                                                                                                                                                                                                                                                                        |
| **Linux**                   | Primary **must** have `fs-verity` and `chattr +i`. Mutable primaries keep both copies (`archive_primary_write_protection_required`). After the job reaches `acknowledged`, a host admin may check catalog identity and digest, then run `chattr -i -- <path>` if moves or retention must resume. Never run it while queued, claimed, or pending acknowledgement. |
| **macOS & other platforms** | KeepPeek keeps both copies. Archive deletion does not proceed.                                                                                                                                                                                                                                                                                                   |

## Catalog reconciliation (`/recordings/maintenance` → Reconciliation)

Select **Inspect catalog** to run a bounded read-only inventory comparing the catalog against archive roots:

- **Scan bounds:** Reads at most **4,096 catalog rows** and **4,096 archive entries**, returning at most **128 findings**. Incomplete reports disable all remedies. Reports belong to the requesting Administrator and expire after **10 minutes**. The server keeps at most **16** in memory.
- **Findings reported:** Missing or unknown files, duplicate paths or catalog file identities, size or identity mismatch, and rejected paths. Also reports temporary files, interrupted work, corrupt containers, and playback-index mismatch. KeepPeek never mislabels protected recordings as interrupted and never parses active recordings.
- **Bounded fMP4 inspection:** KeepPeek checks box boundaries, decode times, track IDs, sample extents, and decoder metadata of finalized cataloged files. Limits are **4,096 fragments**, **8 MiB metadata**, **2 tracks**, and **65,536 samples/track fragment**. This structural inspection is not a full media decode or content checksum.
- **Reports & remedies:** Filter by category and save evidence with **Download reconciliation report**. Mutating remedies share storage coordination with deletion and restore and require a fresh scan afterward. Quarantine, content-checksum comparison, and previewed temp-file deletion do not exist.

| Remedy               | Eligible finding                                                       | Effect & preconditions                                                                                                                                                                                 |
| -------------------- | ---------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Acknowledge**      | Any finding                                                            | Marks the finding ignored in the in-memory report only. Touches neither catalog nor disk.                                                                                                              |
| **Retain tombstone** | Missing, unprotected cataloged file                                    | Re-evaluates absence and catalog revision, clears stale rows and playback indexes, and keeps a deletion-coverage tombstone. Deletes **no** disk bytes. Fails if the file reappears or catalog changes. |
| **Rebuild index**    | Existing unprotected cataloged file with valid fMP4 and index mismatch | Re-evaluates revision, index fingerprint, and file identity, then rebuilds fragment/keyframe indexes and coverage in one transaction. Leaves media bytes untouched. Unavailable for unknown files.     |

## Preflight statuses and filesystem trust boundaries

Internal preflight runs an actor-owned queued job. It takes one catalog read transaction, closes it, and runs at most **128 filesystem probes** under a **2-second cooperative deadline**. Paths stay within **4,096 bytes** and **16 components**. Timeouts return no partial report, and malformed persisted fingerprints fail with redacted errors.

| Preflight status                                            | Meaning                                                                                                             |
| ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------- |
| `Present`                                                   | Preparation fingerprint, current catalog ID, observed file identity, and byte size all match (contents not hashed). |
| `IdentityChanged`                                           | Preparation fingerprint, current catalog ID, and observed file disagree.                                            |
| `IdentityUnavailable`                                       | Missing preparation or catalog identity evidence (path and size alone never match).                                 |
| `MissingFile` / `MissingCatalog`                            | File absent at resolved path, or catalog row absent (disk state unknown).                                           |
| `CatalogChanged`                                            | Source, stream, time bounds, or recorded byte count changed since preview.                                          |
| `ActiveRecording` / `ProtectedRecording` / `CleanupPending` | Catalog state blocks manual maintenance (reported before filesystem inspection).                                    |
| `SizeMismatch`                                              | Observed file length differs from catalog byte count.                                                               |
| `PathRejected` / `InspectionFailed`                         | Escapes, hidden directories (such as `.exports`), alternate streams, links, nonregular files, or OS I/O error.      |

### What filesystem checks prove—and remaining pre-1.0.0 boundaries

- **Path & handle safety:** Inspection pins the archive root and walks descendant directories without following links. It rejects hidden directories, traversal, alternate data streams, symlinks, nonregular files, and multi-hardlink files before and on the opened non-writable handle. Unix uses a nonblocking open, and Windows opens by attribute only. Neither platform reads media bytes or requests write or truncate access.
- **Staging & OS guarantees:** Deletion moves files into owner-only private staging, re-evaluates identity, and syncs directories before catalog completion. Unix enforces process-owned directories, atomic no-replace rename, and post-unlink link-count proofs. Native Windows requires **NTFS** with persistent ACLs, flushed directories, and handle-based rename and disposition. KeepPeek rejects **ReFS** (needs 128-bit identity and a separate durability contract), FAT, and network shares before mutation.
- **Explicit limits:** A `Present` preflight is never standalone permission to delete. Filesystem probes are not atomic with catalog reads or unlinks, and the OS can reuse file IDs after handle drop. Probes do **not** isolate maintenance from another process under the same OS user or `root`. Never treat retries after external staging tampering as qualified recovery.
- **Qualification status:** Implementation [issue #133](https://github.com/xnorpx/keeppeek/issues/133) passed native Windows, macOS, and Linux synthetic tests. Deployment-specific qualification stays open under [release gate #145](https://github.com/xnorpx/keeppeek/issues/145). Open items cover adversarial replacement at mutation boundaries, full NTFS/Linux runtime and unsupported-FS coverage, and cross-feature coordination and audit. They also cover crash recovery across file/catalog/tombstone states, remaining reconciliation remedies, browser retry/revocation flows, and final-commit performance evidence.

See [Diagnose incomplete recovery](./recording-archive-recovery.md#diagnose-incomplete-recovery) for missing bytes vs. catalog drift. See [Backup and restore](./backup-and-restore.md) before storage edits, and [Release readiness and known limitations](./release-readiness.md) for open gates.
