# MCP server and LLM configuration

Connect AI assistants like Claude, Codex, Cursor, or Gemini to inspect your KeepPeek recorder's health, logs, events, and recording coverage—and preview validated configuration changes without ever pasting plaintext passwords into chat. MCP network access is disabled by default; you can enable the embedded Streamable HTTP endpoint (`POST /mcp`) live in **Settings → Integrations → MCP server** and connect locally over `stdio` via `keeppeek mcp` or remotely over HTTPS.

```mermaid
flowchart LR
    A["Local AI client"] -->|"stdio JSON-RPC"| B["keeppeek mcp bridge"]
    B -->|"Bearer auth over HTTP or HTTPS"| K["KeepPeek POST /mcp"]
    R["Remote MCP client"] -->|"HTTPS Bearer auth"| P["Trusted reverse proxy or VPN"]
    P --> K
    U["Local operator browser"] -->|"Loopback single-use token"| S["GET/POST /mcp/secret-entry"]
    S --> K
```

## Video walkthrough

Watch enabling the human-gated MCP server in **Settings → Integrations → MCP server**, inspecting bounded read/write policy switches, and previewing audited configuration changes:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.mcp.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.mcp.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.mcp.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.mcp.mp4">Download the MCP server walkthrough</a>.
</video>

## Use the bundled agent skills

Watch setting up KeepPeek end to end using an AI assistant (Claude, Codex, Cursor, or Gemini) and KeepPeek MCP—exporting the bundled skill, discovering and catalog-matching a camera, entering credentials over single-use loopback handoff with zero passwords in chat, approving the redacted diff, and verifying live recording:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.agent-mcp-setup.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.agent-mcp-setup.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.agent-mcp-setup.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.agent-mcp-setup.mp4">Download the AI agent and MCP setup walkthrough</a>.
</video>

KeepPeek ships two canonical agent skills:

- `skills/keeppeek-mcp/SKILL.md` teaches LLM assistants how to locate `config.toml` and `secrets.toml`, collect missing secrets out-of-band via `request_secret_entry` or `keeppeek secret`, probe cameras with `{secret:KEY}` references, run `plan_configuration_change` or dry-run hardware previews before requesting writes, and respect privacy and role boundaries.
- `skills/keeppeek-camera-debug/SKILL.md` guides developers through opt-in packet/bitstream debugging and offline replay fixtures; see [MCP camera protocol debugging and local supervisor development](https://github.com/xnorpx/keeppeek/blob/main/docs/mcp-debugging.md).

List, print, or export bundled skills from any installed KeepPeek binary:

```sh
keeppeek mcp skill --list
keeppeek mcp skill
keeppeek mcp skill --output ./skills/keeppeek-mcp
keeppeek mcp skill camera-debug --output ./skills/keeppeek-camera-debug
```

Release artifacts and container images also include both `SKILL.md` files directly:

| Package                       | Shipped skill paths                                                                                                                     |
| ----------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| Linux `.tar.gz` archive       | `keeppeek-<version>-<platform>/skills/keeppeek-mcp/SKILL.md`, `keeppeek-<version>-<platform>/skills/keeppeek-camera-debug/SKILL.md`     |
| Windows `.zip` archive        | `keeppeek-<version>-<platform>\skills\keeppeek-mcp\SKILL.md`, `keeppeek-<version>-<platform>\skills\keeppeek-camera-debug\SKILL.md`     |
| macOS `.dmg` (`KeepPeek.app`) | `KeepPeek.app/Contents/Resources/skills/keeppeek-mcp/SKILL.md`, `KeepPeek.app/Contents/Resources/skills/keeppeek-camera-debug/SKILL.md` |
| Container image               | `/usr/local/share/keeppeek/skills/keeppeek-mcp/SKILL.md`, `/usr/local/share/keeppeek/skills/keeppeek-camera-debug/SKILL.md`             |

To guide an assistant (Claude, Codex, Cursor, or Gemini), copy the relevant skill folder into the assistant's skills directory or point the assistant at the exported `SKILL.md` file.

## Enable and configure `[mcp]`

All MCP server settings live in `config.toml` under `[mcp]`. Every capability that opens network access, mutates configuration, writes on-camera hardware settings, captures camera frames, or captures raw camera traffic defaults to `false`.

A **human Administrator** can enable or disable MCP access live without restarting KeepPeek from **Settings → Integrations → MCP server** (trusted local network access or an interactive OIDC/identity-proxy browser session; explicit confirmation is required to enable—remote browser sessions authenticated with a Bearer access key cannot enable MCP or silence warnings). To change policy flags (`allow_writes`, `allow_snapshots`, `allow_camera_device_writes`, `allow_camera_debugging`, `debug_camera_ids`, or payload/rate caps), stop KeepPeek before editing `config.toml`, update `[mcp]`, and restart:

```toml
[mcp]
enabled = true
allow_writes = false
allow_snapshots = false
allow_camera_device_writes = false
allow_camera_debugging = false
debug_camera_ids = []
max_concurrent_requests = 4
max_response_bytes = 65536
request_timeout_seconds = 15
max_snapshot_bytes = 262144
max_snapshot_dimension = 1280
snapshot_min_interval_seconds = 5
```

| Field                           | Type           | Default  | Allowed range     | Meaning                                                                                                                                                                |
| ------------------------------- | -------------- | -------- | ----------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `enabled`                       | `bool`         | `false`  | `true`/`false`    | Enable the embedded Streamable HTTP endpoint at `POST /mcp` (and loopback `/mcp/secret-entry`). Live via Web UI or `disable_mcp_access`.                               |
| `enabled_at_unix_secs`          | Optional `u64` | Absent   | Unix epoch secs   | Server-managed timestamp recorded when `enabled` becomes `true`; drives the 7-day enabled warning and clears when disabled.                                            |
| `long_enabled_warning_silenced` | `bool`         | `false`  | `true`/`false`    | Human Administrator acknowledgement silencing the 7-day enabled MCP warning banner for the current stretch; clears when disabled.                                      |
| `allow_writes`                  | `bool`         | `false`  | `true`/`false`    | Permit Administrator KeepPeek configuration write tools after explicit approval.                                                                                       |
| `allow_snapshots`               | `bool`         | `false`  | `true`/`false`    | Permit privacy-gated single-frame snapshots via `get_camera_snapshot` and `get_event_snapshot`.                                                                        |
| `allow_camera_device_writes`    | `bool`         | `false`  | `true`/`false`    | Permit live on-camera hardware writes via `update_camera_device_settings` (`dry_run: false`).                                                                          |
| `allow_camera_debugging`        | `bool`         | `false`  | `true`/`false`    | Developer opt-in for raw packet/bitstream capture (`camera_debugging`); see [MCP debugging guide](https://github.com/xnorpx/keeppeek/blob/main/docs/mcp-debugging.md). |
| `max_concurrent_requests`       | `usize`        | `4`      | `1..=32`          | Maximum simultaneous in-flight MCP requests.                                                                                                                           |
| `max_response_bytes`            | `usize`        | `65536`  | `4096..=262144`   | Maximum serialized JSON-RPC response size in bytes (`get_camera_snapshot` uses `max_snapshot_bytes`).                                                                  |
| `request_timeout_seconds`       | `u64`          | `15`     | `1..=60`          | Server-side deadline per MCP request, in seconds.                                                                                                                      |
| `max_snapshot_bytes`            | `usize`        | `262144` | `16384..=1048576` | Maximum encoded JPEG size for `get_camera_snapshot`, in bytes (base64 + metadata overhead is added).                                                                   |
| `max_snapshot_dimension`        | `u32`          | `1280`   | `160..=1920`      | Maximum width or height of returned snapshot frames, in pixels.                                                                                                        |
| `snapshot_min_interval_seconds` | `u64`          | `5`      | `1..=300`         | Minimum interval between snapshot captures per camera, in seconds.                                                                                                     |

### Human-only enable, agent self-disable, and 7-day warning

MCP access is designed as a temporary maintenance surface rather than an unmonitored permanent open door:

- **Agent self-disable (`disable_mcp_access`):** An authenticated Administrator agent can turn off MCP access itself when finished by calling `disable_mcp_access` with `{ "confirm": true }` (and an optional `reason`). This works even when `[mcp].allow_writes = false` (though blocked under `--read-only` / `X-KeepPeek-MCP-Read-Only: true`), persists `[mcp].enabled = false` in `config.toml` (failing safe by still turning MCP off live if persistence fails), drops pending `/mcp/secret-entry` handoffs, and immediately switches new `/mcp` requests to `404` without restarting.
- **Human-only enable and warning silence:** No MCP tool can enable MCP or silence warnings. Enabling MCP or silencing warnings over WebRTC (`keeppeek.mcp-access.v1`) requires a **human Administrator** (trusted local network or interactive OIDC/identity-proxy browser session) and rejects Bearer access-key credentials with `403`. Bearer-authenticated configuration restores (`POST /config/apply`) are also rejected with `403` if they attempt to enable `[mcp]`, silence warnings, escalate `[mcp]` write/snapshot flags, or alter `[access]` / `[external_auth]` / `[external_identities]` trust policy.
- **7-day and camera-debugging warning banners:** When `[mcp].enabled` stays `true` for `>= 7` days without being silenced—or when `allow_camera_debugging = true` is active without being silenced for the current scope—KeepPeek adds an Administrator-only warning (`scope: "mcp"`) to server health and the Web UI with direct **Disable MCP** and **Silence warning** actions. Disabling and later re-enabling MCP resets the timer and clears silence records.

See [Configuration reference](./configuration-reference.md#mcp-server) for every `[mcp]` field, including camera-debugging storage limits.

## Connect an MCP client

Create a dedicated named credential in **Settings → Access** for each MCP client so its activity appears separately in audit records and can be rotated or revoked independently. Use the **User** role for camera-scoped read-only monitoring, or **Administrator** for full diagnostics, camera onboarding, hardware tuning, and configuration management. See [Authentication and access control](./authentication.md).

Ready-to-adapt client config templates (`examples/integrations/mcp/claude_desktop_config.json`, `examples/integrations/mcp/cursor-mcp.json`, and `examples/integrations/mcp/README.md`) are available in the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples).

### Local `stdio` bridge

Most desktop AI assistants launch MCP servers over `stdio`. KeepPeek provides a built-in `stdio` JSON-RPC bridge over `POST /mcp` (with `[mcp].enabled = true`):

```sh
keeppeek mcp [--server <URL>] [--config <PATH>] [--credential-file <PATH>] [--read-only]
```

- `--server <URL>` targets a specific KeepPeek server origin (for example `http://127.0.0.1:8081` or `https://keeppeek.example.net`).
- `--config <PATH>` selects an alternate `config.toml` when resolving local server settings.
- `--credential-file <PATH>` reads the Bearer access key from an owner-only file instead of an environment variable.
- `--read-only` sends `X-KeepPeek-MCP-Read-Only: true`, blocking all configuration and on-camera hardware write tools even if the server enables `[mcp].allow_writes` or `[mcp].allow_camera_device_writes`.
- In `stdio` bridge mode, `stdout` is reserved strictly for newline-delimited JSON-RPC frames; warnings and diagnostic logs go to `stderr`.

Example MCP client configuration (Claude Desktop, Cursor, or other `mcpServers` clients) using an environment variable:

```json
{
  "mcpServers": {
    "keeppeek": {
      "command": "keeppeek",
      "args": ["mcp", "--server", "http://127.0.0.1:8081", "--read-only"],
      "env": {
        "KEEPPEEK_ACCESS_KEY": "replace-with-dedicated-access-key"
      }
    }
  }
}
```

Example using an owner-only credential file (`chmod 600` on Unix) so the access key stays out of the MCP client's JSON file:

```json
{
  "mcpServers": {
    "keeppeek": {
      "command": "keeppeek",
      "args": [
        "mcp",
        "--server",
        "https://keeppeek.example.net",
        "--credential-file",
        "/path/to/keeppeek-mcp.key",
        "--read-only"
      ]
    }
  }
}
```

Remove `"--read-only"` only when you intentionally allow the assistant to apply approved changes against a server configured with `[mcp].allow_writes = true` or `[mcp].allow_camera_device_writes = true`.

### Remote Streamable HTTP (`POST /mcp`)

Clients that support MCP Streamable HTTP directly can send JSON-RPC requests to `POST /mcp` once `[mcp].enabled = true` is enabled live from **Settings → Integrations → MCP server** (or configured in `config.toml` and KeepPeek has restarted):

```json
{
  "mcpServers": {
    "keeppeek": {
      "url": "https://keeppeek.example.net/mcp",
      "headers": {
        "Authorization": "Bearer replace-with-dedicated-access-key",
        "X-KeepPeek-MCP-Read-Only": "true"
      }
    }
  }
}
```

Omit `X-KeepPeek-MCP-Read-Only` when the client needs to call approved write tools and the server enables `[mcp].allow_writes = true` or `[mcp].allow_camera_device_writes = true`. When exposing `POST /mcp` beyond loopback, keep `[access].require_secure_remote = true` and terminate HTTPS at a trusted reverse proxy listed in `[access].trusted_proxies`, or reach KeepPeek over a private VPN. Direct plain HTTP from a remote-classified address is rejected with HTTP `426`.

## Manage secrets without plaintext chat (`keeppeek secret` and loopback UI handoff)

KeepPeek never accepts raw camera passwords or webhook secrets through MCP tool arguments, and assistants should never ask you to paste passwords into chat. Store secrets in `secrets.toml` out-of-band using either the local CLI or the loopback secret-entry handoff, then reference them as `{secret:KEY}` or `{secret:KEY|url}`.

### `keeppeek secret` CLI

Manage `secrets.toml` entries directly from a local shell without ever placing secret values in command-line arguments:

```sh
keeppeek secret set <KEY> [--config <PATH>] [--server <URL>] [--stdin]
keeppeek secret list [--config <PATH>]
keeppeek secret remove <KEY> [--config <PATH>]
```

- Keys must match `^[A-Z_][A-Z0-9_]*$` (1–128 bytes); values must be non-empty, at most 4 KiB, and contain no NUL bytes.
- `keeppeek secret set` reads values only from a no-echo interactive terminal prompt or `--stdin` (never from positional arguments or flags).
- `keeppeek secret list` prints sorted key names only and never prints values.
- Writes use owner-only file permissions (`0600` on Unix / owner-only DACL on Windows), atomic replacement under the shared configuration lock, and zeroized temporary buffers.
- A running KeepPeek server automatically detects `secrets.toml` updates so newly added keys work immediately in `probe_camera_streams` and `manage_camera` without restarting.

### Loopback-only secret-entry UI handoff (`GET` / `POST /mcp/secret-entry`)

When an assistant discovers that a secret key is missing from `list_secret_keys`, it can call `request_secret_entry` to create a short-lived, single-use handoff (`60..=300` seconds, default 180, capped at 16 pending handoffs). KeepPeek returns a loopback URL:

```text
http://127.0.0.1:<port>/mcp/secret-entry?token=<256-bit-single-use-token>
```

- Open the link locally on the recorder host, enter the values in the self-contained HTML form, and submit. KeepPeek writes `secrets.toml` atomically, reloads secrets live without a restart, invalidates the token immediately, emits a value-free audit event, and never echoes secret values.
- The assistant polls `get_secret_entry_status`, which returns only `status` (`"pending"`, `"completed"`, `"expired"`, or `"failed"`), `configured_keys`, and `expires_at_ms`.
- `/mcp/secret-entry` is strictly **loopback-only**: non-loopback connections, proxy-forwarded requests, non-loopback `Host` headers, and cross-origin `POST` requests are rejected with `403`. When `[mcp].enabled = false`, `/mcp/secret-entry` returns `404`.
- Form responses enforce `Cache-Control: no-store`, `Referrer-Policy: same-origin`, `X-Frame-Options: DENY`, and a strict Content Security Policy.

## Available MCP tools (38 total) and resources

KeepPeek also exposes three read-only MCP resources via `resources/list` and `resources/read` (`keeppeek://health`, `keeppeek://config/summary` for Administrators, and `keeppeek://logs/recent` for Administrators), all passed through `SecretRedactor`.

### Read-only, dry-run, onboarding, and secret-handoff tools (25)

These tools do not modify persisted KeepPeek configuration or on-camera hardware settings. `plan_configuration_change` always runs as a dry-run preview and remains available even when `allow_writes = false`.

| Tool                         | Minimum role  | Purpose                                                                                                               |
| ---------------------------- | ------------- | --------------------------------------------------------------------------------------------------------------------- |
| `get_server_health`          | User          | Recorder status, stream health, and disk pressure (filtered to permitted cameras for Users).                          |
| `search_events`              | User          | Search stored events across permitted cameras (bounded `limit`, default 25, max 100).                                 |
| `get_recording_coverage`     | User          | Inspect recorded intervals and coverage gaps for permitted cameras over a bounded time window.                        |
| `search_logs`                | Administrator | Query redacted server logs filtered by level, target, camera, time, and limit.                                        |
| `get_logging_settings`       | Administrator | Inspect active logging destination and diagnostic filter settings.                                                    |
| `get_configuration`          | Administrator | Read current configuration with `{secret:KEY}` references preserved and raw secrets redacted.                         |
| `list_secret_keys`           | Administrator | Return sorted key names from `secrets.toml` without ever returning secret values.                                     |
| `plan_configuration_change`  | Administrator | Validate a proposed configuration change and return `plan_id`, revision, redacted diff, and impact.                   |
| `get_storage_status`         | Administrator | Inspect storage configuration, disk pressure, named volumes, archive status, and maintenance state.                   |
| `get_notification_status`    | Administrator | Summarize notification rules, cloud push status, and MQTT delivery health without raw secrets.                        |
| `get_homekit_status`         | Administrator | Inspect sanitized Apple HomeKit export settings, revision, Bonjour mDNS health, and per-camera status (no PIN/QR).    |
| `discover_cameras`           | Administrator | Run a bounded LAN camera discovery probe.                                                                             |
| `search_camera_catalog`      | Administrator | Search KeepPeek's embedded camera catalog (`limit` `1..=25`) and attach credential-free RTSP `stream_hints` by IP.    |
| `probe_camera_streams`       | Administrator | Probe ONVIF/RTSP streams using single `{secret:KEY}` refs or `credential_candidates` (max 5); returns refs only.      |
| `request_secret_entry`       | Administrator | Create a single-use loopback `/mcp/secret-entry` handoff URL and CLI instructions for missing secret keys.            |
| `get_secret_entry_status`    | Administrator | Check whether a secret-entry handoff is `pending`, `completed`, `expired`, or `failed` (never returns values).        |
| `get_camera_device_settings` | Administrator | Read live on-camera hardware settings and supported/unsupported sections for one configured camera.                   |
| `get_runtime_configuration`  | Administrator | Read runtime storage, retention, and listener settings and revision.                                                  |
| `list_runtime_profiles`      | Administrator | List saved runtime profiles and active selection.                                                                     |
| `get_metrics_snapshot`       | Administrator | Read parsed server, camera, and storage Prometheus metrics as structured JSON (`generated_at_ms`).                    |
| `inspect_camera_pipeline`    | Administrator | Read live camera ingest backend, stream, health, and profile summary without enabling `[mcp].allow_camera_debugging`. |
| `get_access_audit`           | Administrator | Inspect redacted access, credential, and MCP audit log entries.                                                       |
| `list_operational_events`    | Administrator | List bounded system and camera operational events without raw credentials.                                            |
| `get_restore_status`         | Administrator | Read active `POST /config/apply` restore journal status if available.                                                 |
| `get_privacy_status`         | Administrator | Inspect per-camera privacy schedule and temporary override state without exposing secrets.                            |

### Opt-in KeepPeek configuration and device control write tools (8)

Configuration and live camera control write tools require `[mcp].allow_writes = true`, an **Administrator** credential (or trusted-local Administrator access), and neither `--read-only` nor `X-KeepPeek-MCP-Read-Only: true`:

| Tool                           | Minimum role  | Purpose                                                                                                                                           |
| ------------------------------ | ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------- |
| `apply_configuration_plan`     | Administrator | Apply a previously reviewed `plan_configuration_change` plan with revision verification.                                                          |
| `manage_camera`                | Administrator | Add, update, or remove a camera by IP address using `{secret:KEY}` or `{secret:KEY\|url}` references only.                                        |
| `update_runtime_configuration` | Administrator | Update runtime storage, retention, or listener settings (always requires `expected_configuration_revision`).                                      |
| `manage_homekit`               | Administrator | Configure Apple HomeKit export (`expected_revision`) or reset a camera's pairings (`confirm: true`) without returning setup codes or QR payloads. |
| `set_runtime_profile`          | Administrator | Activate or update runtime profile selection.                                                                                                     |
| `set_logging_filter`           | Administrator | Update the live diagnostic log filter atomically (bounded to 512 bytes).                                                                          |
| `control_camera_ptz`           | Administrator | Inspect PTZ capabilities/presets (`status`, `list_presets`) or drive movement (`move`, `stop`, `goto_preset`) with non-blocking stop timer.       |
| `restart_camera_ingress`       | Administrator | Request an immediate restart of one camera's live ingest worker.                                                                                  |

### Opt-in on-camera hardware write, snapshot, debug, and governance tools (5)

| Tool                            | Minimum role  | Gate & purpose                                                                                                                                                                                                                 |
| ------------------------------- | ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `update_camera_device_settings` | Administrator | Defaults to `dry_run: true` (safe redacted diff). Live writes (`dry_run: false`) require `[mcp].allow_camera_device_writes = true` and no `--read-only`; permanently forbids firmware/reboot/network/password changes (`403`). |
| `get_camera_snapshot`           | User          | Capture one privacy-gated, downscaled JPEG frame for a permitted camera when `[mcp].allow_snapshots = true`.                                                                                                                   |
| `get_event_snapshot`            | User          | Return one privacy-gated, single-frame JPEG still associated with an authorized event (`[mcp].allow_snapshots = true`).                                                                                                        |
| `camera_debugging`              | Administrator | Developer packet/bitstream capture and sanitized repro-fixture export when `[mcp].allow_camera_debugging = true`; see [MCP debugging guide](https://github.com/xnorpx/keeppeek/blob/main/docs/mcp-debugging.md).               |
| `disable_mcp_access`            | Administrator | Self-disable governance tool (`{"confirm": true}`); persists `[mcp].enabled = false` and disables `/mcp` live even when `allow_writes = false`.                                                                                |

## Multi-candidate stream probing and on-camera hardware support

### Pre-populated `secrets.toml` multi-candidate probing

If a site uses a few known camera credential pairs already stored in `secrets.toml`, an assistant can pass up to **5** `{secret:KEY}` pairs in `probe_camera_streams.credential_candidates`:

- Raw credential fields and inline RTSP userinfo or query-string credentials are rejected.
- Targets are SSRF-bounded: unspecified, multicast, broadcast, link-local (`169.254.0.0/16`), public IPs, unconfigured loopback addresses, and mismatched RTSP URL hosts are blocked.
- Probing stops immediately on the first matching credential pair or if the camera reports lockout, HTTP `429`, or becomes unreachable.
- Responses return only `matched_credentials` (`{secret:KEY}` references), `failed_candidates` indexes, `recommended_backend`, verified RTSP URLs, and redacted diagnostics.

### Honest on-camera hardware capability matrix

`get_camera_device_settings` and `update_camera_device_settings` normalize hardware controls into seven sections (`encoder`, `imaging`, `lighting`, `motion`, `osd`, `time`, `ptz`) and report unsupported sections honestly per protocol:

| Camera protocol | Supported sections and capabilities                                                                                                                                                                                                         |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Reolink         | `encoder` (read), `imaging` (brightness, contrast, saturation, sharpness, day/night, HDR), `lighting` (IR mode, white LED), `motion` (MD & AI sensitivity), `osd` (channel name, max 32 chars), `time` (clock/NTP), `ptz` (presets, guard). |
| Hikvision ISAPI | `encoder` (stream resolution, bitrate, framerate), `motion` (motion + smart rules: `line`, `field`, `region_entrance`, `region_exit`), `time` (`manual`/`ntp`), `ptz` (`store_preset` 1–300).                                               |
| Dahua           | `encoder`, `imaging`, `lighting`, `motion`, `osd`, `time`, `ptz` (normalized capability probe and settings apply via camera CGI/ONVIF).                                                                                                     |
| TP-Link Tapo    | Normalized capability probe and writable settings support across supported Tapo sections (`imaging`, `lighting`, `motion`, `osd`, `time`, `ptz`).                                                                                           |
| ONVIF           | `encoder` (video encoder settings validated against camera `GetVideoEncoderConfigurationOptions`), `osd` (plain-text OSD up to 64 chars).                                                                                                   |
| RTSP-only       | None (`supported_sections: []`, all 7 sections listed in `unsupported_sections`; live writes return `501`).                                                                                                                                 |

## Safe configuration workflow

KeepPeek enforces plan-before-apply so an assistant never modifies cameras, hardware settings, or storage blindly:

1. Inspect the current configuration (`get_configuration`) and available secret key names (`list_secret_keys`).
2. Add missing camera or integration passwords out-of-band via `keeppeek secret set <KEY>` or the loopback `request_secret_entry` UI handoff (or `KEEPPEEK_SECRET_<KEY>` in the server environment), and reference them as `{secret:KEY}` or `{secret:KEY|url}`. Never paste raw passwords into an LLM prompt.
3. Run `discover_cameras` and `search_camera_catalog` for new devices, verify streams with `probe_camera_streams`, then call `plan_configuration_change` (or check a `manage_camera` configuration update).
4. Review the returned redacted diff, validation errors, revision, and live-apply versus restart summary.
5. Approve the plan explicitly, then allow the assistant to call `apply_configuration_plan` (or the approved `manage_camera` write action).
6. If tuning on-camera settings, inspect with `get_camera_device_settings`, preview with `update_camera_device_settings` (`dry_run: true`), approve explicitly, and apply with `dry_run: false` (requires `[mcp].allow_camera_device_writes = true`).
7. Check `get_server_health` and `search_logs` to confirm activation, or restart KeepPeek when the plan reports that a restart is required.

See [Visual configuration management](./configuration-management.md) for revision conflicts, inheritance, and template rules.

## Protocol debugging and local supervisor development

For developer-focused workflows—capturing decrypted PCAPNG and raw elementary bitstreams with `camera_debugging`, streaming remote traces with `keeppeek mcp logs --follow`, downloading captures with `keeppeek mcp pull-capture`, exporting sanitized `keeppeek.camera-repro.v1` replay fixtures, and hot-swapping local builds on a `--allow-local` supervised host—see [MCP camera protocol debugging and local supervisor development](https://github.com/xnorpx/keeppeek/blob/main/docs/mcp-debugging.md).

## Security, privacy, and resource boundaries

- **Authentication, RBAC, and audit:** `POST /mcp` reuses `[access]` authentication and authorization. **User** credentials can call only `get_server_health`, `search_events`, `get_recording_coverage`, and (when enabled) `get_camera_snapshot` / `get_event_snapshot` scoped to their granted cameras; **Administrator** credentials are required for logs, configuration, secret handoffs, discovery, probing, hardware settings, and writes. Narrow `[access].local_networks` if a local MCP client must be restricted to a **User** credential.
- **Secret redaction:** Every MCP response, diff, probe diagnostic, log result, and error passes through `SecretRedactor`—scrubbing values from `secrets.toml` (including URL-encoded forms), credential-like field names, embedded URL userinfo, and sensitive query parameters while preserving `{secret:KEY}` references.
- **DNS rebinding and cross-origin protection:** Non-browser MCP clients omitting `Origin` are permitted; unauthenticated trusted-local requests require `Host` to be `localhost`, `127.0.0.1`, or `[::1]` (`403` otherwise); requests with a browser `Origin` must match `[direct_card].allowed_origins` and send `Authorization: Bearer <key>`. `/mcp/secret-entry` allows loopback peers only and rejects proxy-forwarded headers.
- **Fail-closed privacy and snapshot limits:** `get_camera_snapshot` requires `[mcp].allow_snapshots = true`, camera view permission, per-camera rate limit (`snapshot_min_interval_seconds`), and verified-inactive camera privacy (`[privacy]` schedules and runtime profiles), failing closed if privacy state cannot be verified.
- **Concurrency and payload caps:** Simultaneous calls cap at `max_concurrent_requests`, enforce `request_timeout_seconds`, and reject responses above `max_response_bytes` so automated assistants cannot starve camera ingest, recording, or live playback.

## Troubleshooting

| Symptom                                                                  | Check                                                                                                                                                                                                                |
| ------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `POST /mcp` or `/mcp/secret-entry` returns `404`                         | Confirm MCP is enabled by a human Administrator in **Settings → Integrations → MCP server** (or `[mcp].enabled = true` in `config.toml` + restart).                                                                  |
| `POST /mcp` returns HTTP `403` (Origin/Host) or JSON-RPC `-32001` (RBAC) | Check whether `Origin` is missing from `[direct_card].allowed_origins`, `Host` is non-local for local trust, or the JSON-RPC call returned `-32001` on HTTP `200` because a User token called an Administrator tool. |
| `/mcp/secret-entry` returns `403` or `410`                               | Open the link directly from loopback without a reverse proxy, and verify the single-use token has not expired or been consumed.                                                                                      |
| `POST /mcp` returns `426`                                                | Remote plain HTTP is blocked by `[access].require_secure_remote = true`. Use HTTPS via a trusted proxy or a private VPN.                                                                                             |
| Configuration write tool is denied                                       | Confirm `[mcp].allow_writes = true`, an Administrator credential, and that `--read-only` is not set.                                                                                                                 |
| On-camera hardware write is denied (`403`)                               | Confirm `[mcp].allow_camera_device_writes = true`, `--read-only` is not set, and no excluded security field was requested.                                                                                           |
| `probe_camera_streams` rejects input                                     | Replace any raw password or inline RTSP credentials with `{secret:KEY}` refs and keep `credential_candidates` to at most 5.                                                                                          |
| `get_camera_snapshot` is denied                                          | Confirm `[mcp].allow_snapshots = true`, camera view permission, inactive privacy mode, and the per-camera interval limit.                                                                                            |
| `camera_debugging` is denied                                             | Confirm `[mcp].allow_camera_debugging = true`, an Administrator credential, `debug_camera_ids` scope, and no `--read-only` flag for capture/delete actions.                                                          |
| Request returns `429` or `503` or times out                              | Too many simultaneous MCP calls (`max_concurrent_requests`), camera rate-limit/lockout, or slow probe exceeding timeout.                                                                                             |
| `apply_configuration_plan` fails conflict                                | Configuration changed after the plan was created. Call `get_configuration` and generate a fresh plan.                                                                                                                |
| `keeppeek mcp` fails to connect remotely                                 | Confirm `KEEPPEEK_ACCESS_KEY` or `--credential-file` is set and readable, and verify `--server` points to the HTTPS origin.                                                                                          |
