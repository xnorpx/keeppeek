# Upgrades and migrations

Upgrade KeepPeek across manual platform packages and `keeppeek-supervisor`, handle startup migrations, relocate storage deliberately, and roll back safely.

Upgrades require host-operator privileges and **Administrator** access. Automatic installs stay off by default (`[updates].mode = "notify"`). Standalone installs replace binaries or container images manually. Supervised installs (`keeppeek-supervisor` or `keeppeek-service.exe`) support background checks, manual **Update now**, and live A/B slot auto-updates across signed channels. See [Automatic updates and security](./automatic-updates-and-security.md) for update policies, signature verification, and threat trade-offs.

Always run application upgrades separately from storage moves or configuration imports. Rehearse on an isolated host while KeepPeek is pre-`1.0.0`.

## Pre-upgrade checklist

**Settings → System & updates** opens the **About** panel and **Update policy** controls alongside host status and **Restart**. The **About** panel shows the running version, build channel, commit SHA, build number, and active supervisor slot. It also shows the live update status: **Up to date**, **Update available**, or **Installer required**.

Administrators pick one of three **Update policy** options in **Settings → System & updates**:

- **Master builds** (`channel = "main"`, `mode = "auto"`): Checks and installs signed rolling `master` builds automatically during runtime.
- **Releases** (`channel = "release"`, `mode = "auto"`): Checks and installs signed SemVer releases automatically during runtime.
- **Manual** (`mode = "manual"`): Disables background checks and automatic installs while keeping the configured channel.

Policy changes save to `[updates]` in `config.toml` and reload supervisor policy live. When supervised, Administrators can run **Check for updates** and select **Update now** to install a compatible signed update on demand. Standalone and container installs report unsupervised mode.

Before replacing the binary or container:

1. Record the running version, install method, OS service account, and listener address.
2. Record effective config, catalog, recording, and thumbnail paths (service accounts often use a different config directory than interactive logins).
3. Review target release notes and [Release readiness and known limitations](./release-readiness.md).
4. Keep the exact previous package, installer, or container image digest for rollback.
5. Export a private [configuration ZIP](./configuration-export-import.md), and record `KEEPPEEK_SECRET_*` overrides and external dependencies outside the ZIP.
6. Capture a consistent offline [recording archive recovery copy](./recording-archive-recovery.md) (catalog, state stores, and media). A configuration ZIP cannot recover a failed disk or catalog migration.
7. Finish staged configuration applies, pending storage moves, active exports, and maintenance jobs. Save reports for unresolved work and notify users of the recording pause.
8. Stop KeepPeek through its service manager and check that the process exits.

**Safety rules:** Never run two KeepPeek versions against the same directories. Never overwrite `config.toml` with a sample file because credentials, grants, dashboards, templates, profiles, and notification rules live there.

## Replace the application

| Platform              | Package / artifact                                   | Service unit                        | Upgrade behavior & watchouts                                                                                                                                                                                                                                |
| --------------------- | ---------------------------------------------------- | ----------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Linux (Docker)**    | Release image (pin digest)                           | Container runtime                   | Keep `/config` and media mounts. UID `65532` must keep write access. Container replacement discards the writable layer.                                                                                                                                     |
| **macOS**             | Apple Silicon (`arm64`) `.dmg` + `.sha256`           | Per-user `launchd` (`com.keeppeek`) | Opening new `KeepPeek.app` rewrites the LaunchAgent plist. Recheck local service edits afterward.                                                                                                                                                           |
| **Windows**           | Architecture installer or runtime A/B `keeppeek.exe` | SCM (`KeepPeekService`)             | First install registers `KeepPeekService` with embedded `keeppeek-supervisor`. Runtime updates swap `keeppeek.exe` live until a breaking runner change requires the installer. Re-running the installer recreates the service, so recheck custom SCM edits. |
| **Standalone binary** | Platform binary                                      | Custom / manual                     | Pass the same `--config <path>` and environment. Sibling `secrets.toml` follows `--config`.                                                                                                                                                                 |

### Docker on Linux

1. Pull the target image and record its digest (`latest` is mutable).
2. Stop the existing container.
3. Start the replacement with the same `/config` and media mounts, ports, user mapping, and environment variables.

Do not delete named volumes or host recording directories during an upgrade. Ensure UID `65532` keeps write access on mounted directories. See [Get started](./get-started.md#linux-with-docker) for the mount contract.

### macOS

1. Download `keeppeek-<version>-macos-aarch64.dmg` (Apple Silicon `arm64` only) and its `.sha256` file.
2. Check the digest with `shasum -a 256 -c`.
3. Drag the new `KeepPeek.app` into `/Applications` and open it once.

The launcher reinstalls and starts the per-user `com.keeppeek` LaunchAgent (starts at user login, not system boot) while keeping `~/Library/Application Support/keeppeek`.

Check service state and logs, and reapply any local LaunchAgent edits:

```sh
launchctl print gui/"$(id -u)"/com.keeppeek
tail -n 100 ~/Library/Logs/KeepPeek/keeppeek.log ~/Library/Logs/KeepPeek/keeppeek-error.log
```

See the [macOS installation guide](https://github.com/xnorpx/keeppeek/blob/main/docs/macos-installation.md) for signing and notarization details.

### Windows

Windows separates first-time installation from runtime updates:

- **First-time install:** Run the architecture installer (`keeppeek-<tag>-windows-<arch>-installer.exe`). The installer places `keeppeek.exe`, `keeppeek-service.exe`, and `keeppeek-supervisor.exe` on disk. It registers `KeepPeekService` with an embedded `keeppeek-supervisor` runtime.
- **Runtime updates (Master builds or Releases):** After first install, KeepPeek does not re-run the installer for routine updates. The supervisor downloads only the signed `keeppeek.exe` binary and Manifest v2 into an immutable A/B slot. It checks the Ed25519 signature, SHA-256 digest, and runner compatibility before swapping live. Each swap enforces a 30-second readiness probe and a 5-second probation window, with automatic rollback on failure. KeepPeek serves the HTML shell and `/_app/version.json` with `Cache-Control: no-cache, no-store, must-revalidate`. Open Web UI tabs detect the new build on reconnect and reload automatically into the updated interface. While you edit a form or dialog, the tab keeps your draft and shows a **Reload now** banner.
- **Breaking runner or supervisor updates:** A release may increase `runner_protocol_version`, raise `min_supervisor_version`, or increment the major version. When that happens, KeepPeek refuses in-place slot swaps, shows **Installer required** in **About**, and links to the fresh Windows installer. Re-running the Windows installer replaces `keeppeek.exe`, `keeppeek-service.exe`, and `keeppeek-supervisor.exe`. On the next service start, the supervisor detects the updated installer binary and supersedes stale pre-installer slots automatically.

When `KeepPeekService` already exists, the installer selects the service component by default. It stops and deletes the old registration, replaces the installed binaries, and recreates and starts `KeepPeekService`.

Record custom SCM identity, startup, recovery, and environment settings before running the installer. Service recreation clears SCM customizations, so check and reapply them afterward.

From an elevated PowerShell prompt, inspect or control the service. Poll `sc.exe query` between `stop` and `start` because `sc.exe stop` returns before exit finishes:

```powershell
sc.exe query KeepPeekService
sc.exe qc KeepPeekService
sc.exe stop KeepPeekService
sc.exe start KeepPeekService
```

Resolve any failure to stop the old service before retrying the installer. Service logs default to `keeppeek-service.log` beside the service account's `config.toml`. `[logging] service = "event_log"` writes to the Windows Application event log once the source exists. See the [Windows service guide](https://github.com/xnorpx/keeppeek/blob/main/docs/windows-service.md).

### Standalone binary and slim supervisor

Stop the running process, replace the executable, and start it with the same `--config <path>` flag and environment. `--config` selects both the TOML file and sibling `secrets.toml`. A fresh config creates named storage beside itself. An existing metadata binding keeps its recorded owner.

KeepPeek also ships the `keeppeek-supervisor` crate and two slim parent hosts (`keeppeek-supervisor` CLI and `keeppeek-service.exe` on Windows). The supervisor stores immutable executables under `<supervisor_root>/versions/<slot_id>/keeppeek[.exe]` (and optional `<supervisor_root>/vision/<slot_id>/keeppeek-vision[.exe]`). It writes an atomic `supervisor-state.json` journal and `<supervisor_root>/runtime/` control files (`supervisor.lock`, `supervisor-status.json`, `control-<component>.json`):

- **Three explicit update channels:**
  - `release` (**Releases**): Latest compatible SemVer release on GitHub Releases (`xnorpx/keeppeek`). Enforces Ed25519 Manifest v2 signatures pinned to the release channel key set.
  - `main` (**Master builds**): Rolling `main` branch builds under the `master` prerelease tag. Uses Manifest v2 signatures pinned to a separate `main`-channel key set (or dev-only `--allow-unsigned-sha256` + `--allow-unsigned-main`).
  - `local`: Local developer builds staged from disk (`target/debug/keeppeek[.exe]` or `target/release/keeppeek[.exe]`). Requires `--allow-local` at runtime and never persists in `config.toml`.
- **Fresh-install compatibility policy:**
  - Pre-1.0 (`0.x.y`): KeepPeek allows in-place slot updates across `0.x.y` while runner compatibility holds.
  - Post-1.0 (`>= 1.0.0`): Minor and patch updates run in place on the same major line while runner compatibility holds.
  - Breaking runner or major updates: KeepPeek blocks in-place swaps when `runner_protocol_version` increases, `min_supervisor_version` exceeds the running supervisor, or the major version increments. `keeppeek-supervisor check` reports the breaking reason and installer URL, and **About** shows **Installer required** with a fresh-installer link.
- **Security and lifecycle guarantees:** Every supervisor start checks owner-only ACLs on `<supervisor_root>` when you pass `--enforce-root-acl` or `--allow-local` (and always in `keeppeek-service.exe`). It rechecks Manifest v2 Ed25519 signatures and binary digests before each slot start without expiry bricking. It enforces a 30-second readiness probe and 5-second probation window, rolls back automatically on failure, and keeps only 2 unreferenced slots.
- **Host firewall rules on supervised upgrades:** Each applied version starts from a new `<supervisor_root>/versions/<slot_id>/keeppeek[.exe]` path. Path-based firewalls (**Windows Defender Firewall** and **macOS Application Firewall**) can block the new binary until updated, while Linux `ufw`/`firewalld` port rules stay unaffected. On Windows, apply the recommended `Private` profile setup (`NotifyOnListen False` and `Program: Any` TCP/UDP rules) so supervised upgrades pass without per-version firewall edits. See [Windows Defender Firewall](./battery-cameras-and-push-ingest.md#windows-defender-firewall-including-supervised-upgrades-and-routed-vlans).

```sh
# Check for compatible updates (and surface newer major versions requiring fresh install)
keeppeek-supervisor check --root <dir> --channel release --json

# Stage and live-apply a signed release or main update into a running supervisor
keeppeek-supervisor update --root <dir> --channel release --apply --wait --json
keeppeek-supervisor update --root <dir> --channel main --apply --wait --json

# Fast local developer build hot-swap loop (requires --allow-local on the running supervisor)
keeppeek-supervisor run --root <dir> --config <path/to/config.toml> --allow-local --probation-ms 500
keeppeek-supervisor update --root <dir> --channel local --binary target/debug/keeppeek --apply --wait --json

# Inspect persisted + live state, or manually roll back
keeppeek-supervisor status --root <dir> --json
keeppeek-supervisor rollback --root <dir> --component core --apply --wait
```

Automatic installs stay off by default (`[updates].mode = "notify"` checks in the background without installing). Set `[updates].mode = "manual"` to disable background checks. Pick **Master builds** or **Releases** in **Settings → System & updates** for automatic runtime updates. On Linux `systemd`, keep the default `KillMode=control-group` so hard supervisor shutdown also stops child processes.

## What startup migrates

When a current `config.toml` section does not exist, startup imports supported legacy sidecar files, writes `config.toml` atomically, and deletes the retired input on success. Keep an offline pre-upgrade copy if you need original inputs.

| Legacy / pre-upgrade input               | Current location or startup behavior                                                                                                                                                                     |
| ---------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `access.toml`                            | Moves identities, verifiers, roles, revisions, and grants into `[access_credentials]`, then deletes `access.toml`.                                                                                       |
| `peek-layouts.json`                      | Moves layouts and per-user selections into `[peek_layouts]` (legacy private layouts become server-owned restricted dashboards), then deletes `peek-layouts.json`.                                        |
| `configuration-templates.json`           | Moves templates into `[configuration_templates]`, then deletes `configuration-templates.json`.                                                                                                           |
| `notifications.db` + sidecars            | Moves rule drafts and active rules into `[notifications]` without replaying delivery history or pending runtime work, then deletes the retired DB files.                                                 |
| `mqtt-forwarder.db` + sidecars           | Retires and deletes the file. Current MQTT queues and deduplication live in memory and never replay from it.                                                                                             |
| Legacy camera runtime-profile IP targets | Assigns missing camera `profile_identity` UUIDs atomically, converts targets (`missing-ip:<address>` if absent), keeps raw `{secret:...}` IPs, and writes `identity_schema = 1` in `[runtime_profiles]`. |
| Recording catalog SQLite schema          | Applies schema, index, and playable-summary migrations in place on open.                                                                                                                                 |

**Migration boundaries:** Existing `config.toml` sections stay authoritative. Legacy files never merge into them, and recreating retired files has no effect.

KeepPeek has **no general-purpose downgrade command**. Older binaries reject `identity_schema = 1` fail-closed and may fail to open a migrated catalog. Keep pre-upgrade config, catalog, and media together whenever you may need rollback. See [Configuration reference](./configuration-reference.md) and [What survives a restart](./backup-and-restore.md#what-survives-a-restart).

## Copy `config.toml` and `secrets.toml` to a replacement host

When copying `config.toml` and `secrets.toml` manually to a replacement host with different drives, adjust storage settings before startup:

- **Delete old storage bindings:** Delete `[storage.metadata]`, `[storage.metadata_pending]`, `[storage.named_volumes]` (`[[storage.named_volumes.volumes]]` and `[[storage.named_volumes.placement]]`), `recording_catalog_path`, `medium_term_path`, and `long_term_path`. Startup then creates local storage bindings instead of exiting with code `1`.
- **Write UTF-8 without a BOM on Windows:** PowerShell 5.1 `Out-File` defaults to UTF-16, which fails UTF-8 decoding. `Set-Content -Encoding utf8` adds a UTF-8 BOM that external TOML tools may reject. Write plain UTF-8 without a BOM (for example with `[System.IO.File]::WriteAllText($path, $text, [System.Text.UTF8Encoding]::new($false))`).
- **Size `long_term_max_gb` for the target disk:** Inspect `long_term_max_gb` under `[storage]`. Lower it when the replacement host has a smaller disk.

## Move storage deliberately

Use **Settings → Storage & retention → Named storage volumes** to relocate media or metadata without manual SQL edits.

### 1. Add a destination volume

1. Create a private directory owned by the recorder account on a supported local filesystem. On Windows, use local **NTFS** only (KeepPeek rejects ReFS, FAT, and network shares for owned storage).
2. Open **Settings → Storage & retention → Named storage volumes → Edit volume draft**.
3. Enter the volume's stable ID, path, roles, byte limits, and placement rules, then save.
4. Restart KeepPeek to activate the draft. Placement rules apply to **future** objects only. Existing objects keep their catalog owner.

If startup reports a pending journaled transfer from separate legacy capture and archive roots, boot with the pre-migration config and both original roots mounted. Wait for KeepPeek to finish the transfer, then reschedule the move.

### 2. Drain and move stored media

1. Select **Stop new writes** on the source volume. Operator drain survives restart, and active fragments finish writing normally.
2. Under **Move stored objects**, select the source volume and choose **Load stored objects**.
3. Select a compatible destination volume and role.
4. Select **Preview move** (one object) or **Preview next 16 objects** (batch up to 16), and check file count and total bytes.
5. Select **Confirm this move** or **Confirm batch of N moves**.
6. Track progress or cancel before authoritative publication under **Move jobs**. Select **Stop after current request** to pause further batch requests while admitted jobs finish.

Each move copies into a confined temporary file, checks byte length and SHA-256, and publishes the new catalog owner. KeepPeek retires the source copy only after active readers finish.

Interrupted jobs resume from their durable journal, and lost confirmation replies reconcile against the original job ID. Expired or stale previews require a fresh review.

Before deleting a volume definition, stop writes. Ensure zero owned or reserved bytes, no unfinished jobs or cleanup receipts, and no active archive-policy references. Deleting a volume definition leaves its directory and unrelated files untouched.

### 3. Relocate metadata (catalog and export history)

1. Create and save a `disabled` named volume with **only** the `metadata` role.
2. Under **Catalog and export history**, select that destination and choose **Preview metadata move** to review downtime and required bytes.
3. Select **Confirm metadata move** (locks storage settings until restart or **Cancel pending metadata move**).
4. Select **Restart and move storage**, or restart the service manually.

Startup copies and checks both the catalog snapshot and export history before media workers resume. KeepPeek keeps the previous files for recovery. A missing bound root stays offline and KeepPeek **never** recreates it. If activation fails, preserve both copies and the pending configuration. Never edit journals, overwrite a conflicting destination, or clear fencing records. See [Named storage volumes](./configuration-reference.md#named-storage-volumes).

## Verify and roll back

After startup:

1. Check server version, camera count, credentials, grants, dashboards, storage roots, and integration status.
2. Test live playback, one newly finalized recording, and one known older recording.
3. Check `/recordings` integrity and any retained export or maintenance history.
4. Reconnect remote clients (sessions and browser keys reset on restart).

**Rollback boundary:** Configuration ZIP automatic rollback covers only `config.toml` and `secrets.toml`. It never rolls back application binaries, catalog schema upgrades, or storage moves.

If an upgrade fails, stop KeepPeek and preserve the failed directory state. Restore a complete pre-upgrade copy (binary, config, catalog, and media) in isolation and check it before replacing the failed host. **Never run an older binary against the sole copy of a potentially migrated catalog.** Record results and gaps in the [qualification record](./release-readiness.md#promotion-record).
