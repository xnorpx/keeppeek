# Recording archive recovery

Host operators and **Administrators** use this runbook to back up, rehearse, restore, and diagnose KeepPeek's complete recording archive (catalog, state databases, media roots, and configuration).

KeepPeek has **no recording-archive importer, no database merge tool, and no automatic adoption of unknown MP4 files**. A configuration ZIP restores settings and file-backed secrets only. Live filesystem copies do not guarantee recoverability.

## Inventory the recovery set

1. Sign in as an Administrator.
2. Open **Settings → Storage & retention → Named storage volumes** (and **Local archive** if enabled).
3. Record every configured root, its stable ID, and the OS account running KeepPeek.

Do not rely on default paths when Settings defines overrides. Never treat exported evidence clips as a recording archive backup.

| Asset                                                | Default / configured location                                                | Covered by config ZIP?                 | Recovery requirement                                                                                                                              |
| ---------------------------------------------------- | ---------------------------------------------------------------------------- | -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `config.toml` + sibling `secrets.toml`               | Config directory (`--config`)                                                | Yes (**plaintext secrets**)            | Cameras, policies, grants, dashboards, templates, `[runtime_profiles]`, `[storage.archive]`, settings-backed `state_store`.                       |
| Recording catalog + SQLite sidecars (`-wal`, `-shm`) | Metadata volume (`catalog-<uuid>.db`) or legacy `recordings.db`              | No                                     | Recording identities, owned paths, playback indexes, events, coverage/deletion ledger, maintenance intent. Copy as one stopped family.            |
| Runtime state store + sidecars                       | Long-term storage (`state-store.db`)                                         | No (only `state_store` config entries) | Desired-state docs, leases, namespace/entry revisions, byte counters. Copy and restore as one unit.                                               |
| Guest review grant store + sidecars                  | Metadata volume (`guest-review/grants.db`)                                   | No                                     | Guest link verifiers, revocations, view/download counters. Follow [Recover guest links](#recover-guest-links) on historical restores.             |
| Cloud mobile push state + sidecars                   | Long-term storage (`cloud-notifications.db`)                                 | No                                     | Event aliases, pending/claimed intents, rolling rate windows, monotonic clock floor. Copy as one stopped family.                                  |
| Apple HomeKit pairing store + sidecars               | Long-term storage (`homekit.db`, mode `0600`)                                | No (`[homekit]` config only)           | Accessory identities, Ed25519 keys, setup codes, allocated ports, paired controllers. Copy as one stopped family to preserve Apple Home pairings. |
| Usage reporting state (optional)                     | Config directory (`.keeppeek-usage-reporting-state.json`)                    | No (`[usage_reporting]` config only)   | Exists only when opt-in usage reporting runs. Holds pseudonymous installation ID, proof token, sequence, and pending deletions.                   |
| Active & archive media volume roots                  | `storage/media` or configured named volumes                                  | No                                     | Copy the **entire** root, including hidden/staging directories and `.active` files, not just `*.mp4`.                                             |
| Fourth-tier local archive root (optional)            | `[storage.archive] root`                                                     | No (`[storage.archive]` config only)   | Verified replica files and private staging. Preserve paired with catalog manifests and target bindings.                                           |
| Thumbnail volume roots                               | `storage/images` or configured roots                                         | No                                     | Event-image bytes referenced by catalog.                                                                                                          |
| Export volume roots + export history                 | `storage/exports` + metadata volume (`exports-<uuid>.json`)                  | No                                     | Export artifacts (independent expiry) and durable export history.                                                                                 |
| Host & operational dependencies                      | Service unit/SCM, `KEEPPEEK_SECRET_*`, TLS certs, sibling `log-filter`, logs | No                                     | Preserve separately in your protected operations store.                                                                                           |

Copying maintenance private staging preserves forensic evidence, **not** permission to retry destructive work on another disk. Filesystem device and inode identities can change across copies.

## Create a consistent offline copy

1. Finish pending configuration applies and storage moves.
2. Export a private [configuration ZIP](./configuration-export-import.md).
3. Finish or cancel active exports and maintenance jobs, and save reports for unresolved work. To capture a failure state instead, keep unfinished journals and mark the copy as forensic rather than a clean recovery point.
4. Stop KeepPeek through its service manager and check that the process exits. Recording pauses during this window.
5. Copy the config directory (including `.keeppeek-usage-reporting-state.json` if present) and every inventoried volume root while stopped.
6. Include all SQLite sidecar files (`-wal`, `-shm`) for the catalog, `state-store.db`, `guest-review/grants.db`, `cloud-notifications.db`, and `homekit.db`. Never delete sidecars to simplify copying.
7. Preserve file ownership and owner-only permissions, and record the exact KeepPeek build and source paths.
8. Check copy integrity off the source disk.
9. Restart the source recorder and check that new recordings finalize normally.

A live copy of a SQLite file alone can disagree with its WAL or MP4 files. KeepPeek's configuration export lock does **not** snapshot databases or media. If you use storage snapshots instead of stopping the service, design and test a multi-volume consistent snapshot across every writer.

## Recover guest links

Guest link verifiers, revocations, and view/download counters live in `guest-review/grants.db` on the metadata volume. `[sharing]` in `config.toml` holds sharing policy. Restart ends active guest sessions and transfers.

Restoring a historical metadata volume image can resurrect revoked grants or reset consumed counters. Neutralize old guest grants before exposing a restored recorder:

1. Keep the original backup unchanged offline.
2. Before you start the working copy, set `enabled = false` in `[sharing]` in `config.toml` and keep the public guest origin offline.
3. Delete the entire `guest-review/` directory (`grants.db` and all SQLite sidecars) from the **working copy** of the metadata volume. Startup creates an empty guest store.
4. Start KeepPeek in isolation and check recovered recordings and exports.
5. Enable `[sharing]` and check that the Administrator's all-creators guest-link list is empty before restoring public access.
6. Issue fresh guest links only for recordings and completed exports an Administrator still authorizes.

## Restore the runtime state store before accepting watches

Restore `state-store.db` and its SQLite sidecars together **before** KeepPeek accepts watches. That keeps namespace revisions, entry revisions, and byte counters consistent. Restoring entries without counters lets new writes reuse old revisions and breaks compare-and-set ordering.

After restore, clients open fresh watches and reconcile snapshots against current `ServerCapabilities`. No resume token crosses a restore. When mobile push signaling runs, restore `cloud-notifications.db` and its sidecars as a matching stopped family.

## Rehearse recovery on an isolated host

1. Leave the original backup read-only.
2. Restore a working copy onto an isolated host with the matching KeepPeek version, compatible local filesystem (NTFS on Windows), enough capacity, and service-account permissions.
3. Block outbound access to real cameras, notification providers, and MQTT brokers until you test them. Imported credentials and rules are live, so a duplicate recorder can trigger duplicate alerts or device contention.
4. Restore the catalog family, state databases, and all media, archive, thumbnail, and export roots together at their **original configured paths**. Do not boot with missing archive mounts, and do not edit catalog SQL. Use [Move storage deliberately](./upgrades-and-migrations.md#move-storage-deliberately) for intentional relocation.
5. Restore `config.toml`, `secrets.toml`, and `KEEPPEEK_SECRET_*` environment variables separately.
6. Start KeepPeek and inspect startup logs immediately. Stop and preserve logs on any catalog, path, or migration error.
7. Check cameras and access grants, open a known older interval in Keep, and play a finalized recording.
8. Check coverage and event thumbnails, then create a small evidence export and decode the downloaded MP4 independently (for example with FFmpeg).
9. Open **Recording integrity** (`/recordings`) and run **Recording maintenance → Reconciliation** (`Inspect catalog`). Review missing, unknown, interrupted, and protected items before touching old maintenance jobs.

Repeat these steps on production cutover. Keep the old copy until acceptance passes.

## Understand startup recovery

Startup reconciles narrow interrupted states automatically. It is **not** a full media scan or substitute for a consistent backup.

| Area                                   | Automatic startup behavior                                                                                                                                               | Operator boundary                                                                                                                                     |
| -------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Interrupted recording finalization** | Reconnects eligible catalog rows to finalized siblings. Keeps all existing `.active` files untouched.                                                                    | Inspect preserved `.active` files instead of deleting by extension.                                                                                   |
| **Missing bound named/archive root**   | Keeps catalog ownership and marks the bound volume or target offline. **Never** recreates a missing directory.                                                           | Restore the original root identity. KeepPeek rejects an empty replacement directory.                                                                  |
| **Interrupted or missing exports**     | Marks running exports and missing ready artifacts as `failed` (retryable). Cleans partial artifacts only inside owned export storage.                                    | Retry requires surviving source recordings.                                                                                                           |
| **Missing event thumbnails**           | Keeps catalog references and unindexed or temp images. Quota cleanup deletes only catalog-referenced images in the configured root.                                      | Restore the thumbnail volume root to recover missing JPEGs.                                                                                           |
| **Interrupted maintenance jobs**       | Runs a 2-second recovery pass that settles completion only when staging-directory identity and absence prove unlink finished. Leaves other claims `Failed` and reserved. | Copied files can change filesystem IDs, causing restored checkpoints to refuse retry safely. See [Recording maintenance](./recording-maintenance.md). |

## Diagnose incomplete recovery

| Symptom                                                       | Next action                                                                                                                                           |
| ------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| Settings returned, recordings did not                         | Restore the catalog and media roots together. A configuration ZIP excludes both.                                                                      |
| Settings returned, generic runtime state did not              | Restore `state-store.db` with its sidecars and counters, then have clients open fresh watches.                                                        |
| Recordings appear missing after a path change                 | Check mount availability, service-account permissions, effective paths, and original catalog paths before editing files.                              |
| MP4 files exist on disk but are absent in Keep                | Run **Inspect catalog** in Reconciliation. KeepPeek never adopts unknown files automatically, and **Rebuild index** covers only cataloged recordings. |
| Cataloged recording has a valid MP4 but broken playback index | Use the previewed **Rebuild index** remedy if offered. It rebuilds indexes without changing media bytes.                                              |
| Reconciliation reports container corruption                   | Preserve the original file and downloaded report. Structural fMP4 checks are not a full decode or content checksum.                                   |
| Copied maintenance job refuses retry                          | Preserve the job report and checkpoint evidence. Never delete private staging or clear catalog reservations manually.                                 |
| Old ready export is unavailable                               | Check export expiry and artifact presence. Export metadata can outlive bytes, and retry needs surviving source recordings.                            |
| Both configuration activation and rollback fail               | Preserve the full config directory (`.backups/restore-journal.json`, `.staged`, `.rollback`) and service logs before manual recovery.                 |

**Hard prohibitions:** Never delete unknown media, SQLite sidecars, restore journals, or private maintenance staging to clear an error. **Retain tombstone** records catalog cleanup of missing media and does **not** recover bytes. KeepPeek does not support quarantine, arbitrary archive import, or automatic adoption of unknown files.

## Record the recovery result

Archive a recovery report with these details:

- Exact KeepPeek build, OS, and filesystem
- Source and destination layouts
- Backup timestamp and downtime window
- Commands run and verification checksums
- Tested pre-backup and post-backup recording intervals
- Interrupted-work test results and any discrepancies

Representative recovery and sustained-operation evidence remains part of the [pre-1.0.0 qualification matrix](./release-readiness.md).
