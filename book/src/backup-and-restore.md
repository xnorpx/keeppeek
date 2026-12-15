# Backup and restore

Protect your KeepPeek configuration and secrets with crash-safe ZIP backups, and know which settings, databases, and queues survive a server restart. Backup and restore require **Administrator** access, plus host-operator access for service restarts and offline media copies. A configuration ZIP stores `config.toml` and plaintext `secrets.toml` only, never the recording catalog, state databases, or MP4 files.

For Settings UI steps, ZIP format rules, CLI options, and HTTP error codes, see [Export and import configuration](./configuration-export-import.md).

## Video walkthrough

Watch configuration ZIP export, staged restore approval, and safe restart activation in **Settings → Backup & restore**.

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.config-zip.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.config-zip.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.config-zip.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/settings.desktop.config-zip.mp4">Download the backup and restore demo</a>.
</video>

## Backup lifecycle and boundaries

KeepPeek exposes a stateless two-endpoint Administrator surface: `GET /config/export` and `POST /config/apply`, gated by `keeppeek.backup.v1`. KeepPeek keeps no server-side backups, upload reservations, section selectors, path-mapping requests, or HTTP dry-run routes. The retired `/api/backups` routes return `404`.

```mermaid
flowchart LR
    E["Export ZIP (GET /config/export)"] --> S["Validate and stage (POST /config/apply -> 202)"]
    S --> R["Controlled restart"]
    R --> A["Pre-open swap and startup health check"]
    A -->|"Config, HTTP, and workers healthy"| F["Restore finalized"]
    A -->|"Startup health check fails"| B["Automatic rollback to prior TOML pair"]
```

| Phase                 | Trigger                                                          | Live-file impact                                       | Guarantees and guards                                                                                                                                                                                                               |
| --------------------- | ---------------------------------------------------------------- | ------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Export**            | **Export ZIP** / `GET /config/export`                            | None. Recording continues.                             | Snapshots `config.toml` and plaintext `secrets.toml` under the shared configuration lock. Embeds the format-3 manifest and checksums in the ZIP comment.                                                                            |
| **Remote inspection** | **Inspect restore archive** (remote browser sessions)            | None                                                   | Streams the ZIP over the active remote control session to inspect authentication changes. Requires fresh replacement Administrator verification before lockout-risk changes. Local sessions keep the server lockout guard directly. |
| **Stage**             | **Apply configuration** / `POST /config/apply`                   | None. Returns `202` (`RESTORE_STATE_AWAITING_RESTART`) | Verifies ZIP structure, checksums, merged TOML, permissions, free space, preserved target storage owners, and pending-handoff locks. Stages owner-only copies and a crash-recovery journal.                                         |
| **Activate**          | **Restart to apply** / service restart                           | Atomic pair replacement before DB/config owners open   | Verifies before-image digests and installs the pair. Requires healthy config, HTTP, and camera-worker startup to finalize.                                                                                                          |
| **Rollback**          | Startup health failure (automatic) or earlier ZIP apply (manual) | Restores prior `config.toml` and `secrets.toml`        | Runs automatically on startup failure. No HTTP rollback endpoint exists once a restore completes cleanly.                                                                                                                           |

### Secrets, storage ownership, and archive fencing

- **Plaintext secrets:** Format-3 ZIPs store file-backed `secrets.toml` unencrypted, including camera passwords, access keys, MQTT credentials, webhook URLs, notification destinations, and cloud signing seeds. Protect archive files like live secrets. KeepPeek never copies `KEEPPEEK_SECRET_*` environment overrides into the bundle.
- **Preserved target storage:** Apply keeps the target recorder's `[storage.named_volumes]`, `[storage.metadata]`, and legacy media, catalog, and thumbnail paths. Secret references inside those preserved roots stay in configuration. They must resolve through the uploaded `secrets.toml` to the same target owners, or apply rejects before mutation. Finish or cancel any pending metadata handoff before applying.
- **Local archive round-trip and restore fence:** `[storage.archive]` settings and raw `{secret:...}` references round-trip through export, apply, and restart activation. Replica files and catalog bindings stay outside the ZIP. While a staged restore awaits restart, archive deletion verifies the staged bundle. It rejects deletion if the bundle replaces the database or changes the active `[storage.archive]` target ID, root, or enabled state.

## What survives a restart

A restart always interrupts active recording and resets in-memory queues and audit trails, even when durable settings return intact. Collect needed audit and delivery evidence before stopping the server.

| State                                                                                                                                                                                                                                                         | Storage location                                                              | Survives restart?                                  | In configuration ZIP?                                                               |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------- | -------------------------------------------------- | ----------------------------------------------------------------------------------- |
| Cameras (`profile_identity`), access verifiers/grants, dashboards, templates, `[saved_event_searches]`, `[runtime_profiles]`, notification rules, `[cloud_notifications]`, MQTT, `[sharing]`, `[homekit]`, `[storage.archive]`, settings-backed `state_store` | `config.toml`                                                                 | Yes                                                | Yes                                                                                 |
| File-backed secrets                                                                                                                                                                                                                                           | Sibling `secrets.toml`                                                        | Yes                                                | Yes (**plaintext**)                                                                 |
| Environment secret overrides (`KEEPPEEK_SECRET_*`)                                                                                                                                                                                                            | Host process environment                                                      | Depends on service unit                            | No                                                                                  |
| Recording catalog, events, playable coverage, maintenance intent, analytics rollups                                                                                                                                                                           | `recordings.db` or bound `catalog-<uuid>.db`                                  | Yes                                                | No                                                                                  |
| MP4 recordings and event thumbnails                                                                                                                                                                                                                           | Configured primary/named volume roots                                         | Yes                                                | No                                                                                  |
| Fourth-tier local archive replicas                                                                                                                                                                                                                            | Local archive root + catalog manifests/bindings/receipts                      | Yes                                                | No (`[storage.archive]` settings only)                                              |
| Evidence-export history and artifacts                                                                                                                                                                                                                         | Metadata volume (`exports-<uuid>.json`) + export volumes (independent expiry) | Yes                                                | No                                                                                  |
| Guest review grants, revocations, and view/download counters                                                                                                                                                                                                  | Metadata volume (`guest-review/grants.db`)                                    | Yes (active guest sessions end)                    | No (see [Recover guest links](./recording-archive-recovery.md#recover-guest-links)) |
| Generic runtime state store (desired-state docs, leases, revisions)                                                                                                                                                                                           | Long-term storage (`state-store.db`)                                          | Yes (overdue TTL leases purged on open)            | No                                                                                  |
| Cloud mobile push signaling state (aliases, intents, rolling rate windows)                                                                                                                                                                                    | Long-term storage (`cloud-notifications.db`)                                  | Yes                                                | No                                                                                  |
| Apple HomeKit pairings, accessory identities, setup codes, and Ed25519 keys                                                                                                                                                                                   | Long-term storage (`homekit.db`, mode `0600`)                                 | Yes                                                | No (`[homekit]` settings only)                                                      |
| Opt-in usage reporting identity, proof token, sequence, and deletion queue                                                                                                                                                                                    | Config directory (`.keeppeek-usage-reporting-state.json`)                     | Yes (created only with usage reporting enabled)    | No (`[usage_reporting]` settings only)                                              |
| Diagnostic log filter                                                                                                                                                                                                                                         | Sibling `log-filter` file                                                     | Yes                                                | No                                                                                  |
| Notification delivery jobs, retries, inbox/history, cooldowns, counters                                                                                                                                                                                       | Process memory                                                                | **No** (saved rules survive)                       | No                                                                                  |
| MQTT pending publications, retries, deduplication history                                                                                                                                                                                                     | Process memory                                                                | **No** (events do not auto-replay)                 | No                                                                                  |
| Access audit history, credential last-use, active sessions                                                                                                                                                                                                    | Process memory                                                                | **No** (durable identities survive)                | No                                                                                  |
| Browser sign-in key, media handles, active wake lock                                                                                                                                                                                                          | Browser runtime                                                               | **No** (saved dashboard wake-lock intent survives) | No                                                                                  |

Applying a configuration ZIP to an existing named metadata volume keeps its `guest-review/grants.db` grants, revocations, and counters. A replacement host with an empty guest store needs new links. Back up `homekit.db` with `config.toml` if existing Apple Home pairings must survive a host rebuild. For offline catalog and media backups, see [Recording archive recovery](./recording-archive-recovery.md). For version changes, see [Upgrades and migrations](./upgrades-and-migrations.md).

## Safe activation

1. **Pre-stage verification:** `POST /config/apply` enforces format-3 structure, manifest checksums, and a two-member layout (≤16 MiB per TOML, ≤1 GiB compressed or expanded). It also verifies merged configuration and secrets, target file permissions, free disk space, and remote lockout-guard authorization.
2. **Owner-only staging:** After verification succeeds, KeepPeek writes owner-only `.staged` copies beside both targets and records before-image SHA-256 digests in `.backups/restore-journal.json`. It returns HTTP `202` with `RESTORE_STATE_AWAITING_RESTART` and leaves live files untouched.
3. **Pre-open activation:** On restart, recovery runs **before** configuration or database owners open. It verifies target before-image digests, refuses stale targets, reconciles interrupted swaps, writes `.rollback` before-images, and installs the staged pair.
4. **Health-gated completion or automatic rollback:** Completion requires healthy configuration loading, HTTP startup, and camera-worker startup. If startup health fails, KeepPeek restores the prior `config.toml` and `secrets.toml` pair and records the rollback outcome.
5. **Single-pending lock:** An unfinished apply blocks any second upload with HTTP `409`. Once a restore finishes healthy, a later verified apply replaces the prior recovery point.

**Do not edit, move, or delete `.backups/restore-journal.json`, `.staged`, or `.rollback` files manually.** If startup reports that activation and rollback both failed, preserve the configuration directory and service logs before manual recovery.

## Automation and private-file hardening

The `keeppeek config` CLI automates `GET /config/export` and `POST /config/apply`, defaulting `--server` to `http://localhost:8081`. It prints one JSON object on stdout and requires `KEEPPEEK_ACCESS_KEY` over HTTPS for non-loopback hosts. Exit codes are explicit: `1` output failure, `2` usage, `3` server 4xx, and `4` transport, protocol, or 5xx. See `examples/integrations/backup/export-config.sh` in the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples) for a POSIX shell wrapper.

```sh
keeppeek config --server http://localhost:8081 export --output keeppeek-config.zip
keeppeek config --server http://localhost:8081 apply keeppeek-config.zip --confirm
```

Exported ZIPs hold plaintext secrets. `keeppeek config export` creates and verifies a private destination **before writing any archive bytes** and refuses to overwrite existing files:

- **Unix:** Creates the output file exclusively with mode `0600`.
- **Windows:** Rejects alternate data streams and creates the file with a verified protected DACL permitting only the current user, `SYSTEM`, and `Administrators`. The command fails closed if it cannot verify the live security descriptor before the first write.
- **Browser and direct HTTP clients:** These clients do not inherit CLI file creation. Protect downloaded files separately on the client filesystem.

For Win32 ACL rules, error codes, staging invariants, and release benchmark commands, see the [backup and restore engineering guide](https://github.com/xnorpx/keeppeek/blob/main/docs/backup-and-restore.md).
