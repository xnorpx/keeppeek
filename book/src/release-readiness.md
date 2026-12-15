# Release readiness and known limitations

Use this pre-`1.0.0` qualification bar before promoting or relying on a build. Active promotion evidence lives in [release gate #145](https://github.com/xnorpx/keeppeek/issues/145), and later milestones live on the [roadmap](https://github.com/xnorpx/keeppeek/issues/147).

KeepPeek is **pre-`1.0.0`**, so minor releases can introduce breaking API or configuration changes. Closing tracking issues does not freeze features. Passing automated tests alone does not certify every host, disk, or camera combination.

## What automated validation proves

The repository validation gate runs these checks:

- `scripts/godzilla.py` (blocks `tokio`, `async`, and `ffmpeg` in Rust crates)
- Rust workspace build, `cargo nextest`, Clippy, formatting, and `cargo-machete`
- TypeScript, Svelte, real-media, playback-performance, and Playwright E2E suites
- mdBook/Mermaid builds, Wiki link integrity, and versioned Paper storyboard and visual-harness manifests

Focused benchmarks under `benches/` and `src/tui/benchmark.rs` test latency and memory budgets:

- **Ingest, events, and search:** `event_preroll`, `event_keyframe_lookup`, `advanced_event_search`, `cloud_notifications`, `timelapse`
- **Storage, coverage, and retention:** `storage_safety`, `recording_coverage`, `recording_legacy_bytes_query`, `recording_retention_cold`, `recording_retention_ingest`, `recording_retention_query`, `recording_retention_runtime`, `recording_retention_sql`
- **Memory and HTTP telemetry:** `memory_allocations`, `health_metrics_http.sh`

Some benchmarks run as `#[ignore]` tests or standalone Cargo benches that need explicit runs. A normal green CI run does not prove their results. Always record the exact benchmark command, build, workload, host, and measurements with qualification evidence.

Automated checks prove deterministic contracts and regression fixtures. They do not prove that a specific camera firmware, network, disk, browser, proxy, push provider, or MQTT broker will hold up under sustained load. Paper tests check exported assets, dimensions, hashes, and tokens rather than comparing every live page to every artboard. Test mobile Keep workflows directly on target devices.

## Release and dependency integrity

| Surface                                                   | Integrity and audit policy                                                                                                                                                                                                                                                                   | Scope and caveat                                                                                       |
| --------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------ |
| **Rust workspace (`Cargo.lock`)**                         | Tracked lockfile. Builds, tests, benchmarks, containers, and releases use `--locked`. Security CI runs `cargo audit --deny warnings` with zero exceptions.                                                                                                                                   | Reproducible locked Rust resolution.                                                                   |
| **UI and visual harness (`ui/package.json`)**             | No committed JS lockfiles. Exact direct versions resolve from public npm via Bun `1.4.5`. Security CI generates temporary `--lockfile-only --ignore-scripts` lockfiles and runs `bun audit --audit-level high`.                                                                              | Surfaces upstream breakage quickly. Transitive JS resolution stays unpinned across clean runs.         |
| **Python example (`examples/object_detection_service/`)** | Python 3.12 with intentionally unpinned `requirements.txt`. Security CI audits public PyPI resolution with `pip-audit` without installing model runtimes.                                                                                                                                    | Tracks latest upstream packages by design.                                                             |
| **Embedded CCTV Camera Database**                         | Pinned to `v2.8.0`. `build_support/build.rs` checks its SHA-256 digest and ZIP entry safety before unpacking.                                                                                                                                                                                | Deterministic embedded camera catalog.                                                                 |
| **Containers and signed releases**                        | Docker builds use Bun `1.4.5`, pinned base digests, and an HTTP probe. Windows `x86_64`/`aarch64` binaries and NSIS installer/uninstaller are Authenticode-signed and RFC 3161-timestamped. macOS `aarch64` signing and notarization depend on release secrets, so check downloaded bundles. | Version tags publish only for `main` commits with a matching `Cargo.toml` version and green `push` CI. |

## Representative deployment matrix

Record concrete deployment evidence across every dimension below before promotion. This matrix documents tested configurations and is not a universal compatibility guarantee.

| Dimension                  | Required qualification evidence                                                                                                             |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------- |
| **Cameras and transports** | At least one direct RTSP/ONVIF camera and the native camera path (such as Reolink `reo-proto`, Hikvision ISAPI, or ONVIF PullPoint).        |
| **Streams and codecs**     | Main and sub streams, including both browser-compatible and browser-incompatible codec profiles.                                            |
| **Client surfaces**        | Desktop and mobile browser workflows, plus the foreground TUI if deployed.                                                                  |
| **Network and access**     | Local access, remote access through the intended VPN or reverse proxy, and bounded guest review links (`/share`).                           |
| **Health transitions**     | Healthy, stale, reconnecting, recording-failed, storage-pressure, and recovered states.                                                     |
| **Events and analytics**   | Events with and without images, revised events, a dense event day, boolean/hybrid search (`/events`), and temporal summaries (`/activity`). |
| **Notifications and MQTT** | Pushover success, failure, and retry. Optional Keeppeek Service signaling limits and backoff. MQTT success, outage, and recovery.           |
| **Exports and timelapse**  | Normal, partial, failed, cancelled, retried, and independently decoded MP4 clip exports (plus silent timelapse MP4 export if used).         |

## Continuous recording soak

Run the final release build across segment finalization, catalog maintenance, camera reconnect, provider retry, and storage cleanup cycles:

1. **Account for every unexpected gap** using camera, writer, storage, or catalog evidence.
2. **Check primary recorded playback** stays at source rate while timelines refresh and exports run.
3. **Check bounded resource growth** across memory, SQLite databases, thumbnails, export jobs, notification and MQTT outboxes, logs, threads, file descriptors, sessions, and browser object URLs.
4. **Restart and check state contracts.** In-memory notification state, MQTT outboxes, access audit/activity, and sessions must reset cleanly. Credentials, grants, durable events, export jobs, and catalog state must recover as documented.
5. **Rerun end-to-end workflows** without manual database or recording-file edits.

Stop qualification immediately on any silent recording-loss path, remote authentication bypass, secret leak, runaway job, or open release-blocking defect.

### MQTT restart rehearsal

1. Point an isolated installation at a disposable MQTT broker.
2. Interrupt broker reachability and emit a synthetic event.
3. Check that the pending outbox count increments, then restart KeepPeek.
4. After restart, check that the pending outbox is empty.
5. Restore broker access and check that KeepPeek does **not** replay the pre-restart message (QoS does not make the outbox durable across restarts).
6. Emit a new event and check delivery plus consumer deduplication by `(instance_id, event_id, revision)`.
7. Check that the durable event stays in KeepPeek and recording continued uninterrupted.

## Current limitations

| Area                                                               | Limitation and operational boundary                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| ------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Camera compatibility is evidence-based**                         | Discovery never proves auth, frames, keyframes, or valid MP4s. Test finalized MP4s with independent decode. Prefer `reo-proto`/TCP for Reolink and RTSP/TCP for generic ONVIF.                                                                                                                                                                                                                                                                                                                                                                                        |
| **Browser codec support varies**                                   | KeepPeek never re-encodes video, so browsers like Edge or Firefox may not decode H.265 over WebRTC. Use **Google Chrome** with H.265 hardware decoding ([browser setup](./get-started.md#browser-requirements-and-h265-hevc-playback)) and keep an H.264 substream for universal viewing. Transcoding stays external.                                                                                                                                                                                                                                                 |
| **Config ZIP excludes recording media**                            | ZIP export/apply covers only `config.toml` and plaintext `secrets.toml`. Back up `recordings.db`, MP4s, and thumbnails separately ([Backup and restore](./backup-and-restore.md), [Archive recovery](./recording-archive-recovery.md)). No foreign importer, catalog downgrade, or unknown-MP4 adoption exists.                                                                                                                                                                                                                                                       |
| **Restart resets runtime work**                                    | Notification inbox, history, retries, MQTT outbox/deduplication, and access sessions/audit live in memory and never replay after restart ([What survives a restart](./backup-and-restore.md#what-survives-a-restart)).                                                                                                                                                                                                                                                                                                                                                |
| **Maintenance filesystem boundaries**                              | Manual maintenance destroys whole-recording selections after typed confirmation. Windows mutation requires NTFS with persistent ACLs (ReFS fails). Structural checks never certify full decode or immutability, and KeepPeek never adopts or deletes unknown files automatically ([Recording maintenance](./recording-maintenance.md)).                                                                                                                                                                                                                               |
| **Fixed access roles & UI session race**                           | Only Administrator and User roles exist ([access model](./authentication.md#camera-and-dashboard-access)). Trusted-local clients stay Administrators unless excluded from `access.local_networks`. Dashboard audiences never grant camera access, and saving **User access** edits closes affected User sessions. **Known UI race:** an access change during dashboard load can leave an expired-session banner visible until reload. The server still denies the invalid session ([reconnect steps](./authentication.md#session-expired-after-a-permission-change)). |
| **External AI, optional timelapse encoder & unavailable controls** | Detection, models, zones, and training stay external. Silent MP4 timelapse needs host `ffmpeg`. Live participant groups, rule Forwarder action, event-source registry, background auto-update polling, and Bulk recording deletion stay unavailable ([Feature guide](./feature-guide.md)). Supervised hosts still support explicit **Check for updates** and `keeppeek-supervisor update`, while standalone installs upgrade manually ([Upgrades](./upgrades-and-migrations.md)).                                                                                     |

## Promotion record

Record concrete results for the exact candidate build before signing off. Leave unchecked items explicit. A green build never satisfies a deployment criterion silently.

| Evidence                      | Required record                                                                                                                    |
| ----------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| **Build and deployment**      | Exact version/commit or image digest, host architecture, filesystem, service identity, browser versions, and proxy/VPN topology.   |
| **Camera matrix**             | Camera model and firmware, transport, main/sub codecs, finalized recording result, and independent decode evidence.                |
| **Access**                    | Allowed and denied camera checks, dashboard audiences, expired/revoked sessions, guest links, and local vs. remote classification. |
| **Sustained operation**       | Start/end timestamps, workload, every recording gap and its root cause, memory/storage growth, cleanup, and reconnect results.     |
| **Recovery**                  | Configuration ZIP apply, stopped catalog/media copy, restart, upgrade rehearsal, and recovered vs. missing intervals.              |
| **Integrations and evidence** | Provider/broker outage and restart behavior, completed/failed/cancelled exports, and checked downloaded bytes.                     |
| **Decision**                  | Open issues, workarounds, evidence location, and an explicit promote or reject decision.                                           |

Use [Upgrades and migrations](./upgrades-and-migrations.md) to plan version changes and [Reporting bugs](./reporting-bugs.md) for reproducible defects. This page does not declare a `1.0.0` stability freeze or substitute for long-running deployment qualification.
