# Visual configuration management

Manage shared camera defaults, camera templates, runtime profiles, and server settings from `/settings` and `/cameras` without editing TOML by hand. Configuration writes require **Administrator** access. Users can change only browser-local theme, color-scheme, and display time zone settings and view active runtime-profile status. KeepPeek stores durable settings in `config.toml` and file-backed secrets in sibling `secrets.toml`, with revision checks on every write.

## Video walkthrough

Watch Administrators inspect shared camera inheritance, create templates with `{secret:...}` references, and preview and apply bulk fleet changes on `/cameras`.

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.fleet-config.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.fleet-config.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.fleet-config.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.fleet-config.mp4">Download the camera fleet configuration demo</a>.
</video>

## Choose the right editor

| Task                                                                     | Route / surface                                      | Requires restart?                 | Details                                                                                                                                              |
| ------------------------------------------------------------------------ | ---------------------------------------------------- | --------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------- |
| Edit one camera's connection, streams, or recording policy               | `/camera`                                            | No (restarts camera worker)       | Uses `config.toml` revision compare-and-set.                                                                                                         |
| Change shared camera defaults, templates, or bulk policy                 | `/cameras` (**Configuration** / **Manage selected**) | No (per-camera worker activation) | Requires `keeppeek.configuration.v1`.                                                                                                                |
| Switch or edit camera runtime profiles                                   | `/settings#runtime-profiles`                         | No (async worker convergence)     | Persists in `[runtime_profiles]`. Activates over WebRTC only.                                                                                        |
| Change server host, port, retention, buffering profile, or storage paths | `/settings` (**Server**, **Storage & retention**)    | Yes                               | Drafts stage changes until **Apply changes** or restart. See [Storage, buffering, and disk tradeoffs](./storage.md).                                 |
| Manage named storage volumes or metadata relocation                      | `/settings#storage` (**Named storage volumes**)      | Yes (except live drain or moves)  | See [Move storage deliberately](./upgrades-and-migrations.md#move-storage-deliberately).                                                             |
| Configure fourth-tier local archive                                      | `/settings#storage` (**Local archive**)              | Yes                               | See [Recording maintenance](./recording-maintenance.md).                                                                                             |
| Edit dashboards, audience, or kiosk wake lock                            | `/settings#dashboards`                               | No                                | See [Live wall and kiosk display](./live-wall.md).                                                                                                   |
| Manage access keys, User grants, or guest sharing                        | `/settings#access`                                   | No                                | See [Authentication and access control](./authentication.md#camera-and-dashboard-access).                                                            |
| Edit notification rules, cloud push, or MQTT                             | `/settings#notifications`, `/settings#integrations`  | No                                | See [Notifications and integrations](./notifications-and-integrations.md).                                                                           |
| Export or apply full settings and `secrets.toml` ZIP                     | `/settings#backups`                                  | Yes (apply only)                  | See [Export and import configuration](./configuration-export-import.md).                                                                             |
| Change UI theme, color scheme, or display time zone, or view logs        | `/settings#appearance`, `/settings/logs`             | No                                | Theme, color scheme, and display time zone stay browser-local.                                                                                       |
| View **About** status, change **Update policy**, or run **Update now**   | `/settings#appearance` (**System & updates**)        | No (restarts on update swap)      | **Update policy** writes `[updates]` to `config.toml` and notifies the supervisor live. See [Upgrades and migrations](./upgrades-and-migrations.md). |
| Configure file-only native camera events                                 | Stopped `config.toml` (`[cameras.<name>.events]`)    | Yes (manual restart)              | See [Native camera events](./configuration-reference.md#native-camera-events).                                                                       |

## Persistence, drafts, and restart boundaries

Every persisted write holds the shared configuration-update lock, checks the edit-start revision, and runs the startup loaders on the full candidate. Each write preserves unrelated TOML sections and `{secret:KEY}` or `{secret:KEY|url}` references, then replaces `config.toml` atomically with owner-only permissions. The browser never receives resolved secret values.

| Change class                       | Examples                                                                                                                                                                                                                                                             | When it takes effect                                                           | Failure or reload behavior                                                                                                                    |
| ---------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------- |
| **Browser-local preference**       | **Settings → Appearance & time** mode (**Dark**, **Light**, **Match system**) and color scheme (**KeepPeek Paper**, **Dark & White**, **Cool Slate**, **Forest**, **High Contrast**). **Display time zone** (**UTC**, **Site**, **Browser**) also saves per browser. | Immediately in this browser only                                               | KeepPeek stores these values in browser `localStorage`, never `config.toml`. Video surfaces stay dark. `/share` ignores operator preferences. |
| **Live durable apply**             | Single-camera edit, `/cameras` defaults, templates, or bulk plan, **Runtime profiles**, **Update policy**                                                                                                                                                            | Commits atomically, then activates workers or supervisor policy                | If a worker fails to activate, saved settings remain on disk and the UI reports the per-camera reconnect or restart action.                   |
| **Staged save (restart required)** | **Edit server** (**Save server settings**), **Change storage** (**Continue to review** → **Stage storage changes**), **Edit volume draft**, **Edit archive settings** (**Save archive settings**), **Confirm metadata move**                                         | Only after **Apply changes**, **Restart and move storage**, or service restart | Current runtime configuration stays active until restart. Navigating away prompts before discarding unsaved drafts.                           |

### Browser-local appearance and read-only system evidence

Under `/settings#appearance`, **Appearance & time** saves only browser-local preferences in `localStorage`. Select a theme (**Dark**, **Light**, or **Match system**). Select a color scheme (**KeepPeek Paper**, **Dark & White**, **Cool Slate**, **Forest**, or **High Contrast**). Video surfaces stay dark in every combination. Guest links on `/share` ignore operator browser preferences, keep dark KeepPeek Paper, and label timestamps as `UTC`.

Select **Display time zone** (**UTC**, **Site**, or **Browser**, default **UTC**) to set how `/keep` and `/events` format timestamps. KeepPeek saves this choice in browser `localStorage`, while recordings, catalog entries, and APIs stay UTC. **Server time zone** reports the configured `[server].site_timezone` value, or the detected host timezone when absent (see [Server settings](./configuration-reference.md#server-settings)). If **Site** mode lacks a valid server timezone, the UI uses `UTC` instead. **Language** stays English, and **Browser reduced motion** reflects your OS or browser preference.

Under **System & updates**, host, OS, process, uptime, sanitized `config.toml` path, and camera-catalog metadata provide read-only health evidence. The **About** panel displays the running version, build channel, commit SHA, build number, and active supervisor slot. It also reports live update status: **Up to date**, **Update available**, or **Installer required**.

Administrators can switch **Update policy** live between **Master builds** (`main`, `auto`), **Releases** (`release`, `auto`), and **Manual** (`manual`). Saving a policy writes `[updates]` to `config.toml` and notifies the running supervisor live without restarting KeepPeek. When supervised, Administrators can run **Check for updates** and select **Update now** to install a compatible signed update live. When a release requires a breaking runner or supervisor change, **About** reports **Installer required** and links to the fresh Windows installer. Standalone deployments report unsupervised mode while still allowing Administrators to save `[updates]` in `config.toml`.

Use **Restart** to restart the recorder cleanly, and **Recording maintenance** (`/recordings/maintenance`, when available) for scoped recording deletions. Use **Open logs** (`/settings/logs`) or **Download diagnostics** for scrubbed troubleshooting bundles, and see [Upgrades and migrations](./upgrades-and-migrations.md) for version updates.

## Camera fleet configuration (`/cameras`)

Open **Cameras** and select **Configuration** (or select cameras and choose **Manage selected**) to manage shared defaults, templates, and bulk updates. This surface requires the `keeppeek.configuration.v1` capability. If that capability is unavailable, the camera fleet stays readable while write controls stay disabled.

### Inheritance and secret references

Inheritable camera policies resolve in strict order: **Built-in fallback → Shared default (`[camera_defaults]`) → Explicit camera override**. The **Overview** and **Defaults** tabs list the shared default, camera override, effective value, and source. They also report whether the live camera worker matches the saved value.

- **Use inherited value** deletes a camera override so future shared-default edits flow to that camera. It does not freeze the current value.
- **Use built-in value** deletes a shared default.
- Credential fields report configured-state booleans only and accept complete `{secret:KEY}` references. Define the matching key in local `secrets.toml`. Never enter raw secret values in templates.

### Preview and apply a fleet change

1. Open **Configuration** on `/cameras` and select the **Defaults** or **Bulk** tab.
2. For **Bulk** changes, select a target scope: explicit camera IDs, all filtered rows (including offscreen rows), one group, or all cameras. Targeting all configured cameras requires explicit approval.
3. Select a field patch or a saved template, then request a server preview.
4. Inspect the authoritative camera count, old and new values, skipped targets, validation issues, and reconnect or restart impact. Fix missing targets or validation errors before continuing.
5. Apply the active preview. Then check per-camera activation status and [Camera and stream health](./camera-health.md).

**Fleet plan bounds:** A plan targets at most **64 cameras**, expires after **10 minutes**, and must fit within **64 KiB** for WebRTC control messages. Oversized previews fail explicitly, so split them into smaller batches or fewer fields. The server keeps at most **128 plans**.

### Create and exchange camera templates

In the **Templates** tab, create, edit, duplicate, delete, import, or export named templates stored in `[configuration_templates]` in `config.toml`. Templates carry supported camera connection and recording-policy fields plus `{secret:KEY}` credential references. They never store secret values or notification rules.

- Applying a template writes **explicit camera overrides** onto the selected targets. Later edits or deletion of the template never change previously configured cameras.
- Template exchange uses **versioned JSON** (not configuration ZIP or TOML), limited to **16 KiB** and **64 templates** with case-insensitive unique names.
- Import preview checks the candidate before mutation. It rejects unsupported versions, unknown fields, duplicate IDs or names, inline credentials, invalid enums, and out-of-range numbers.

## Runtime profiles (`/settings#runtime-profiles`)

Runtime profiles let an Administrator switch camera behavior between **Base** and up to **32 named profiles** in `[runtime_profiles]` inside `config.toml`. Profiles commit atomically and converge asynchronously across camera workers without restarting the recorder.

- **Activation boundary:** Manage and activate profiles only in **Settings → Runtime profiles** or through an authorized WebRTC `StateStoreCommand` client on `service/runtime-profiles/`. No HTTP, MQTT, Home Assistant, CLI, webhook, or scheduled activation surface exists.
- **Target identity:** Each profile holds up to **127 camera overrides**, keyed by server-managed `profile_identity` UUIDs (`identity_schema = 1` rollback guard). Editing a camera's IP keeps its UUID. Deleting and re-adding a camera creates a new UUID. The old target stays unavailable (`configured camera is missing`) until you delete it or choose **Select Base**.
- **Allowed override fields only:** Each camera entry accepts only **Availability**, **Recording** (`off`, `sub`, `main`, `both`, `event-boost`, `event-only`), **Privacy**, and **Notifications**. **Privacy** feeds `PrivacyRegistry` and cannot weaken an active privacy schedule. **Notifications** suppresses candidates and queued outbox delivery without editing saved rules. Omitted fields inherit **Base**, and profiles cannot enable a disabled Base camera or Base `off` recording.
- **Convergence and recovery:** Visible cameras report `pending`, `applied`, or `degraded` with per-field provenance (`base` or `profile`). Camera stops share a 6-second deadline. Failures or timeouts stay `degraded` without reverting to Base while restrictive privacy stays closed. After fixing the camera or storage fault, choose **Reapply active policy** (with no unsaved draft) or **Select Base**.

## Resolve conflicts and activation failures

| Symptom                                 | Cause                                                                                   | Next action                                                                                                                                                                                                                                                                 |
| --------------------------------------- | --------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Configuration changed while editing     | Compare-and-set revision mismatch (no blind overwrite)                                  | Review the reloaded values against your retained local draft and request a new preview. Single-camera edits track `config.toml` revision. Fleet and template edits track combined config and template revision so template edits do not conflict with single-camera drafts. |
| Preview expired                         | Plan exceeded its 10-minute lifetime                                                    | Request and review a fresh preview before applying.                                                                                                                                                                                                                         |
| Missing target or oversized preview     | Target camera deleted or response exceeds 64 KiB or 64 cameras                          | Update target selection or split into smaller explicit batches.                                                                                                                                                                                                             |
| Validation error                        | Out-of-range value, unknown field, or malformed `{secret:KEY}`                          | Fix the highlighted field using the [configuration reference](./configuration-reference.md).                                                                                                                                                                                |
| Saved value differs from runtime        | Camera worker activation failed or requires restart                                     | Follow the reported per-camera reconnect or restart action, then check health and effective values.                                                                                                                                                                         |
| Runtime profile camera stays `degraded` | Worker stop timeout, missing credentials, storage write failure, or deleted camera UUID | Fix the camera or storage fault or delete stale unavailable targets. Save or discard drafts, then select **Reapply active policy**.                                                                                                                                         |
| Write controls disabled                 | Missing `keeppeek.configuration.v1` or non-Administrator role                           | Check server version and sign in as an Administrator.                                                                                                                                                                                                                       |

For the full schema, defaults, and bounds, see the [configuration reference](./configuration-reference.md) and [configuration engineering guide](https://github.com/xnorpx/keeppeek/blob/main/docs/configuration-management.md).
