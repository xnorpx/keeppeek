# Export and import configuration

Transfer KeepPeek settings between hosts or restore a configuration snapshot with **Settings**, the `keeppeek config` CLI, or HTTP. Both operations require **Administrator** access. Each export creates an unencrypted ZIP containing only `config.toml` and `secrets.toml`, never recordings or databases.

For the backup lifecycle diagram, restart durability matrix, activation and rollback rules, and private-file hardening, see [Backup and restore](./backup-and-restore.md).

## Prerequisites

- Connect as an **Administrator** (see [Authentication and access control](./authentication.md)).
- Export the target recorder's current configuration ZIP first to keep an exact rollback bundle.
- Schedule a recorder restart for apply. Export does not interrupt recording, and apply activates only on restart.
- Verify that you can sign in with the imported credentials after restart. Imported access settings and secrets replace the target's values.

## Format-3 ZIP contents and boundaries

Every export produces a format-3 ZIP with **exactly two root files** and a versioned manifest with checksums in the **ZIP comment**:

| Component                                                                                                                                                                                                | Included in ZIP?    | Transfer rule                                                                                                                                                                                                                                                                                                                 |
| -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `config.toml`                                                                                                                                                                                            | Yes                 | All durable settings: cameras (`profile_identity`), access verifiers and grants, dashboards, templates, `[saved_event_searches]`, `[runtime_profiles]`, notification rules, `[cloud_notifications]`, MQTT, `[sharing]`, `[homekit]`, `[storage.archive]` (preserving `{secret:...}` refs), and settings-backed `state_store`. |
| `secrets.toml`                                                                                                                                                                                           | Yes (**plaintext**) | File-backed secret values referenced by `config.toml`. This file is **unencrypted**. Protect it like live credentials and never attach it to issues or logs.                                                                                                                                                                  |
| Environment secrets (`KEEPPEEK_SECRET_*`)                                                                                                                                                                | No                  | Never exported. Configure these variables separately on the target host.                                                                                                                                                                                                                                                      |
| Target storage ownership & paths                                                                                                                                                                         | Preserved on target | Apply keeps the target recorder's legacy storage paths, `[storage.named_volumes]`, and `[storage.metadata]`. Uploaded `secrets.toml` must resolve secret references in those preserved roots to the same target owners. Finish or cancel any pending metadata handoff first.                                                  |
| Recording catalog, MP4s, thumbnails, archive replicas, `exports-<uuid>.json`, `state-store.db`, `guest-review/grants.db`, `cloud-notifications.db`, `homekit.db`, `.keeppeek-usage-reporting-state.json` | No                  | Excluded from the ZIP. See [What survives a restart](./backup-and-restore.md#what-survives-a-restart) and [Recording archive recovery](./recording-archive-recovery.md).                                                                                                                                                      |

Keep the exported ZIP intact. Do not edit either TOML file, strip the ZIP comment, or repack the archive. Apply accepts unmodified format-3 exports only.

## Export and apply in Settings

### Export

1. Open **Settings → Backup & restore** (`/settings#backups`) on the source recorder.
2. Select **Export ZIP** and save the archive in a private location.

### Apply

1. Open **Settings → Backup & restore** on the target recorder.
2. Under **Configuration ZIP**, select the unmodified exported ZIP without extracting it.
3. Approve the upload for your Administrator session type:
   - **Local Administrator session:** Select **Replace `config.toml` and `secrets.toml` on restart.** and choose **Apply configuration**.
   - **Remote Administrator session:** Choose **Inspect restore archive** to review authentication changes over your active control session. If remote sign-in methods change, complete fresh replacement Administrator verification before applying. Changing the control session or file invalidates inspection.
4. Wait for **Configuration staged. Restart required.**, then select **Restart to apply**.

### Verify after restart

1. Reconnect using the imported credentials if access settings changed.
2. Verify cameras, storage and retention policy, `[storage.archive]`, notification rules, and integrations.
3. Verify camera health, stream health, and existing recording playback.
4. Inspect `/settings/logs` if any camera or integration fails, especially for missing `KEEPPEEK_SECRET_*` environment overrides.

For automatic rollback when startup health fails, see [Safe activation](./backup-and-restore.md#safe-activation).

## Use the CLI (`keeppeek config`)

`keeppeek config` calls the Administrator HTTP endpoints, prints one JSON object to stdout, and writes diagnostics to stderr:

```sh
keeppeek config --server http://localhost:8081 export --output keeppeek-config.zip
keeppeek config --server http://localhost:8081 apply keeppeek-config.zip --confirm
```

| Requirement                     | Rule                                                                                                                                                        |
| ------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `--server`                      | Defaults to `http://localhost:8081`, matching KeepPeek's default listener port. Pass `--server` explicitly for another host or port.                        |
| Remote authentication           | Requires HTTPS for non-loopback hosts. Reads the Administrator key from `KEEPPEEK_ACCESS_KEY` only, never CLI arguments or URLs.                            |
| Export destination (`--output`) | Must be a new file. The CLI creates it with verified owner-only permissions before writing any bytes (see [Backup and restore](./backup-and-restore.md)).   |
| Apply confirmation              | Requires `--confirm`. Returns `RESTORE_STATE_AWAITING_RESTART` on success without restarting. Restart through your service manager or **Restart to apply**. |
| Exit codes                      | `0` success, `1` output failure, `2` invalid CLI usage, `3` server 4xx rejection, `4` transport, protocol, or 5xx error.                                    |

For a POSIX shell backup wrapper (`examples/integrations/backup/export-config.sh`), see the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples).

## Use HTTP directly

| Method & path        | Request / response contract                                                                                                                                                                    |
| -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `GET /config/export` | Returns `200` with a fresh `application/zip` body and `Cache-Control: no-store`.                                                                                                               |
| `POST /config/apply` | Accepts a raw `application/zip` body (not multipart) with required `Content-Length`. Returns `202` ProtoJSON `RestoreRecord` (`RESTORE_STATE_AWAITING_RESTART`) and `Cache-Control: no-store`. |

Loopback POSIX shell example:

```sh
umask 077
curl --fail http://localhost:8081/config/export --output keeppeek-config.zip
curl --fail -H 'Content-Type: application/zip' \
  --data-binary @keeppeek-config.zip http://localhost:8081/config/apply
```

HTTP `202` means **staged**, not active. Inspect the response before restarting. Browser downloads and `curl` do not apply CLI permission guards. Protect those files separately on the client host.

## Validation limits and HTTP error codes

**Hard bounds:** `config.toml` and `secrets.toml` each have a **16 MiB** limit. Compressed and expanded ZIP totals each have a **1 GiB** limit. KeepPeek runs one archive operation at a time. Validation rejects traversal, absolute, backslash, or drive paths, symlinks, directories, encrypted members, and duplicate or case-colliding members. It also rejects extra files, malformed manifests, bad checksums, invalid merged TOML, and conflicting storage-owner secret references. Error responses return redacted JSON without configuration values, secrets, or internal host paths.

| HTTP status   | Meaning                                                                 | Next action                                                                                                                               |
| ------------- | ----------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- |
| `400`         | Malformed, changed, unsupported, or invalid ZIP or TOML                 | Use an unmodified current format-3 KeepPeek export. Verify target named-volume secret references and finish any pending metadata handoff. |
| `401` / `403` | Missing auth, non-Administrator, or unverified remote lockout guard     | Authenticate as an Administrator. For remote sign-in changes, complete the remote restore inspection and verification flow first.         |
| `409`         | Another configuration apply is pending                                  | Restart and verify the pending apply before submitting a new ZIP. Never delete the restore journal to bypass this guard.                  |
| `411` / `415` | Missing `Content-Length` or wrong `Content-Type`                        | Send a raw `application/zip` body with an explicit `Content-Length`.                                                                      |
| `413`         | Upload exceeds size limit                                               | Verify that you chose a configuration ZIP (≤1 GiB total, ≤16 MiB per TOML), not a media archive.                                          |
| `503`         | Another export or apply is active, or the backup service is unavailable | Wait for the active operation to finish, then retry.                                                                                      |

A rejected upload leaves live files untouched. Never restart after a failed apply as though it succeeded. See [Safe activation](./backup-and-restore.md#safe-activation), [Upgrades and migrations](./upgrades-and-migrations.md), and [Recording archive recovery](./recording-archive-recovery.md).
