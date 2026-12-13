# Export and import configuration

Transfer KeepPeek settings between hosts or restore a saved configuration snapshot using **Settings**, the `keeppeek config` CLI, or the two HTTP endpoints. Both operations require **Administrator** access and exchange an unencrypted two-file ZIP containing `config.toml` and `secrets.toml` only—never recordings or databases.

For the full backup lifecycle diagram, restart durability matrix, crash-safe activation and rollback guarantees, and private-file hardening rules, see [Backup and restore](./backup-and-restore.md).

## Prerequisites

- Connect as an **Administrator** (see [Authentication and access control](./authentication.md)).
- Export the target recorder's current configuration ZIP first so you have an exact rollback bundle.
- Schedule a recorder restart for apply—export leaves live files and recording uninterrupted, whereas apply activates only on restart.
- Verify you can sign in with the imported access configuration after restart, because imported credentials and secrets replace the target's values.

## Format-3 ZIP contents and boundaries

Every export produces an unmodified format-3 ZIP with **exactly two root files** and a versioned manifest plus checksums in the **ZIP comment** (no third manifest file):

| Component                                                                                                                                                                                                | Included in ZIP?    | Transfer rule                                                                                                                                                                                                                                                                                                             |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `config.toml`                                                                                                                                                                                            | Yes                 | All durable settings: cameras (`profile_identity`), access verifiers/grants, dashboards, templates, `[saved_event_searches]`, `[runtime_profiles]`, notification rules, `[cloud_notifications]`, MQTT, `[sharing]`, `[homekit]`, `[storage.archive]` (preserving `{secret:...}` refs), and settings-backed `state_store`. |
| `secrets.toml`                                                                                                                                                                                           | Yes (**plaintext**) | File-backed secret values referenced by `config.toml`. **Unencrypted**—protect like live credentials and never attach to issues or logs.                                                                                                                                                                                  |
| Environment secrets (`KEEPPEEK_SECRET_*`)                                                                                                                                                                | No                  | Never exported; configure separately on the target host.                                                                                                                                                                                                                                                                  |
| Target storage ownership & paths                                                                                                                                                                         | Preserved on target | Apply retains the target recorder's legacy storage paths, `[storage.named_volumes]`, and `[storage.metadata]`. Uploaded `secrets.toml` must resolve secret references in those preserved roots to the same target owners. Finish or cancel any pending metadata handoff first.                                            |
| Recording catalog, MP4s, thumbnails, archive replicas, `exports-<uuid>.json`, `state-store.db`, `guest-review/grants.db`, `cloud-notifications.db`, `homekit.db`, `.keeppeek-usage-reporting-state.json` | No                  | Excluded from the ZIP. See [What survives a restart](./backup-and-restore.md#what-survives-a-restart) and [Recording archive recovery](./recording-archive-recovery.md).                                                                                                                                                  |

Keep the exported ZIP intact. Do not edit either TOML inside it, strip the ZIP comment, or repack the archive—apply accepts unmodified format-3 exports only.

## Export and apply in Settings

### Export

1. Open **Settings → Backup and restore** (`/settings#backups`) on the source recorder.
2. Select **Export ZIP** and save the archive in a restricted, private location.

### Apply

1. Open **Settings → Backup and restore** on the target recorder.
2. Under **Configuration ZIP**, select the unmodified exported ZIP without extracting it.
3. Confirm the upload for your Administrator session type:
   - **Local Administrator session:** Select **Replace `config.toml` and `secrets.toml` on restart.** and choose **Apply configuration**.
   - **Remote Administrator session:** Choose **Inspect restore archive** to review authentication changes over your active control session; if remote sign-in methods change, complete fresh replacement Administrator verification before confirming. Changing the control session or file invalidates inspection.
4. Wait for **Configuration staged. Restart required.**, then select **Restart to apply**.

### Verify after restart

1. Reconnect (using the imported credentials if access settings changed).
2. Confirm cameras, storage/retention policy, `[storage.archive]`, notification rules, and integrations.
3. Verify camera/stream health and confirm existing recordings remain playable.
4. Check `/settings/logs` if any camera or integration fails (especially for missing `KEEPPEEK_SECRET_*` environment overrides).

For automatic rollback behavior if startup health fails, see [Safe activation](./backup-and-restore.md#safe-activation).

## Use the CLI (`keeppeek config`)

`keeppeek config` calls the same Administrator HTTP endpoints, prints one machine-readable JSON object to stdout, and writes diagnostics to stderr:

```sh
keeppeek config --server http://localhost:8081 export --output keeppeek-config.zip
keeppeek config --server http://localhost:8081 apply keeppeek-config.zip --confirm
```

| Requirement                     | Rule                                                                                                                                                   |
| ------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `--server`                      | Defaults to `http://localhost:8081` (matching KeepPeek's default listener port). Pass explicitly when targeting another host or port.                  |
| Remote authentication           | Requires HTTPS for non-loopback hosts and reads the Administrator key from `KEEPPEEK_ACCESS_KEY` only (never CLI arguments or URLs).                   |
| Export destination (`--output`) | Must be a new file; created with verified owner-only permissions before any bytes are written (see [Backup and restore](./backup-and-restore.md)).     |
| Apply confirmation              | Requires `--confirm`. Returns `RESTORE_STATE_AWAITING_RESTART` on success without restarting—restart via your service manager or **Restart to apply**. |
| Exit codes                      | `0` success, `1` output failure, `2` invalid CLI usage, `3` server 4xx rejection, `4` transport, protocol, or 5xx error.                               |

For a POSIX shell backup wrapper (`examples/integrations/backup/export-config.sh`), see the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples).

## Use HTTP directly

| Method & path        | Request / response contract                                                                                                                                                                  |
| -------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /config/export` | Returns `200` with fresh `application/zip` body and `Cache-Control: no-store`.                                                                                                               |
| `POST /config/apply` | Accepts raw `application/zip` body (not multipart) with required `Content-Length`; returns `202` ProtoJSON `RestoreRecord` (`RESTORE_STATE_AWAITING_RESTART`) and `Cache-Control: no-store`. |

Loopback POSIX shell example:

```sh
umask 077
curl --fail http://localhost:8081/config/export --output keeppeek-config.zip
curl --fail -H 'Content-Type: application/zip' \
  --data-binary @keeppeek-config.zip http://localhost:8081/config/apply
```

HTTP `202` means **staged**, not active; inspect the response before restarting. Browser downloads and `curl` do not inherit CLI permission checks—protect those files separately on the client host.

## Validation limits and HTTP error codes

**Hard bounds:** `config.toml` and `secrets.toml` are each limited to **16 MiB**; compressed and expanded ZIP totals are each limited to **1 GiB**; one archive operation runs at a time. Validation rejects traversal/absolute/backslash/drive paths, symlinks, directories, encrypted or duplicate/case-colliding members, extra files, malformed manifests, bad checksums, invalid merged TOML, and conflicting storage-owner secret references. Error responses are redacted JSON without configuration values, secrets, or internal host paths.

| HTTP status   | Meaning                                                             | Next action                                                                                                                               |
| ------------- | ------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `400`         | Malformed, modified, unsupported, or invalid ZIP/TOML               | Use an unmodified current format-3 KeepPeek export; verify target named-volume secret references and finish any pending metadata handoff. |
| `401` / `403` | Missing auth, non-Administrator, or unverified remote lockout guard | Authenticate as an Administrator; for remote sign-in changes, complete the remote restore inspection and verification flow first.         |
| `409`         | Another configuration apply is already pending                      | Restart and verify the pending apply before submitting a new ZIP. Never delete the restore journal to bypass this guard.                  |
| `411` / `415` | Missing `Content-Length` or wrong `Content-Type`                    | Send a raw `application/zip` body with an explicit `Content-Length`.                                                                      |
| `413`         | Upload exceeds size limit                                           | Confirm you chose a configuration ZIP (≤1 GiB total, ≤16 MiB per TOML), not a media archive.                                              |
| `503`         | Another export/apply is active or backup service unavailable        | Wait for the active operation to complete, then retry.                                                                                    |

A rejected upload leaves live files untouched; never restart after a failed apply as though it succeeded. See [Safe activation](./backup-and-restore.md#safe-activation), [Upgrades and migrations](./upgrades-and-migrations.md), and [Recording archive recovery](./recording-archive-recovery.md).
