# MCP server and LLM configuration

Connect AI assistants such as Claude, Codex, Cursor, or Gemini to inspect recorder health, logs, events, and recording coverage. Preview audited configuration plans without pasting plaintext passwords into chat.

MCP network access defaults to off. Enable the embedded Streamable HTTP endpoint (`POST /mcp`) live in **Settings → Integrations → MCP server**, then connect locally over `stdio` via `keeppeek mcp` or remotely over HTTPS.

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

Watch enabling the human-gated MCP server in **Settings → Integrations → MCP server**, inspecting read/write policy switches, and previewing audited configuration diffs:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.mcp.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.mcp.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.mcp.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.mcp.mp4">Download the MCP server walkthrough</a>.
</video>

## Use the bundled agent skills

Watch end-to-end KeepPeek setup with an AI assistant (Claude, Codex, Cursor, or Gemini) and KeepPeek MCP. The walkthrough exports the bundled skill, discovers a camera, collects secrets over single-use loopback handoff, approves the redacted diff, and inspects live recording:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.agent-mcp-setup.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.agent-mcp-setup.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.agent-mcp-setup.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.agent-mcp-setup.mp4">Download the AI agent and MCP setup walkthrough</a>.
</video>

KeepPeek ships three canonical agent skills:

- `skills/keeppeek-mcp/SKILL.md`: Guides assistants to find `config.toml` and `secrets.toml`, collect missing secrets out-of-band via `request_secret_entry` or `keeppeek secret`, and probe cameras with `{secret:KEY}` references. Also enforces `plan_configuration_change`, dry-run hardware previews, privacy rules, and role limits.
- `skills/keeppeek-camera-debug/SKILL.md`: Guides developers through opt-in packet/bitstream debugging and offline replay fixtures. See [MCP camera protocol debugging and local supervisor development](https://github.com/xnorpx/keeppeek/blob/main/docs/mcp-debugging.md).
- `skills/keeppeek-camera-share/SKILL.md`: Exports sanitized camera compatibility reports and `config.toml` snippets through read-only MCP tools and optionally publishes Hardware discussions to `xnorpx/keeppeek` with `working`, `partial`, or `not working` labels.

List, print, or export bundled skills from any installed KeepPeek binary:

```sh
keeppeek mcp skill --list
keeppeek mcp skill
keeppeek mcp skill --output ./skills/keeppeek-mcp
keeppeek mcp skill camera-debug --output ./skills/keeppeek-camera-debug
keeppeek mcp skill camera-share --output ./skills/keeppeek-camera-share
```

Release artifacts and container images also ship all bundled `SKILL.md` files directly:

| Package                       | Shipped skill paths                                                                                          |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------ |
| Linux `.tar.gz` archive       | `keeppeek-<version>-<platform>/skills/{keeppeek-mcp,keeppeek-camera-debug,keeppeek-camera-share}/SKILL.md`   |
| Windows `.zip` archive        | `keeppeek-<version>-<platform>\skills\{keeppeek-mcp,keeppeek-camera-debug,keeppeek-camera-share}\SKILL.md`   |
| macOS `.dmg` (`KeepPeek.app`) | `KeepPeek.app/Contents/Resources/skills/{keeppeek-mcp,keeppeek-camera-debug,keeppeek-camera-share}/SKILL.md` |
| Container image               | `/usr/local/share/keeppeek/skills/{keeppeek-mcp,keeppeek-camera-debug,keeppeek-camera-share}/SKILL.md`       |

Copy the exported skill folder into your assistant's skills directory, or point the assistant at the exported `SKILL.md` file.

All bundled canonical skills live in [`.agents/skills/`](https://github.com/xnorpx/keeppeek/tree/main/.agents/skills) under the MIT License (`LICENSE` in each skill directory). For multi-client installs (Antigravity, Claude Code, Codex, Cursor, VS Code, and Gemini CLI), use [`xnorpx/keeppeek-agent-plugin`](https://github.com/xnorpx/keeppeek-agent-plugin). That repository syncs bundled MIT skills from `xnorpx/keeppeek` daily.

## Enable and configure `[mcp]`

All MCP server settings live in `config.toml` under `[mcp]`. Every flag that opens network access, writes config, writes camera hardware settings, captures snapshots, or captures raw traffic defaults to `false`.

A **human Administrator** can enable or disable MCP and toggle `allow_data_management` or `allow_destructive_data_writes` live in **Settings → Integrations → MCP server**. This requires trusted local network access or an interactive OIDC/identity-proxy browser session, plus explicit confirmation when raising access. Remote Bearer-key sessions cannot enable MCP, raise data-access flags, or silence warnings.

To change other policy flags (`allow_writes`, `allow_snapshots`, `allow_camera_device_writes`, `allow_camera_debugging`, `debug_camera_ids`, `data_camera_ids`, or payload/rate caps), stop KeepPeek, edit `[mcp]` in `config.toml`, and restart:

```toml
[mcp]
enabled = true
allow_writes = false
allow_snapshots = false
allow_camera_device_writes = false
allow_camera_debugging = false
allow_data_management = false
allow_destructive_data_writes = false
debug_camera_ids = []
data_camera_ids = []
max_concurrent_requests = 4
max_response_bytes = 65536
request_timeout_seconds = 15
max_snapshot_bytes = 262144
max_snapshot_dimension = 1280
snapshot_min_interval_seconds = 5
max_timeline_sample_frames = 8
max_debug_capture_bytes = 67108864
max_debug_storage_bytes = 536870912
```

| Field                                          | Type                   | Default     | Allowed range                     | Meaning                                                                                                                                                                           |
| ---------------------------------------------- | ---------------------- | ----------- | --------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `enabled`                                      | `bool`                 | `false`     | `true`/`false`                    | Enables `POST /mcp` and loopback `/mcp/secret-entry`. Toggle live via Web UI or `disable_mcp_access`.                                                                             |
| `enabled_at_unix_secs`                         | Optional `u64`         | Absent      | `1..=i64::MAX`                    | Server-managed Unix timestamp set when `enabled` becomes `true`. Drives the 7-day warning and clears when disabled.                                                               |
| `long_enabled_warning_silenced`                | `bool`                 | `false`     | `true`/`false`                    | Human Administrator flag silencing the 7-day enabled MCP warning for the current stretch. Clears when disabled.                                                                   |
| `camera_debugging_warning_silenced_ids`        | Optional `Vec<String>` | Absent      | `0..=256` IDs (`1..=128` B ASCII) | Snapshot of `debug_camera_ids` acknowledged when silencing the camera-debugging warning (`[]` means all cameras). Resets if scope expands or `allow_camera_debugging` re-enables. |
| `data_management_warning_silenced_ids`         | Optional `Vec<String>` | Absent      | `0..=256` IDs (`1..=128` B ASCII) | Snapshot of `data_camera_ids` acknowledged when silencing the data-management warning (`[]` means all cameras). Resets if scope expands or `allow_data_management` re-enables.    |
| `destructive_data_writes_warning_silenced_ids` | Optional `Vec<String>` | Absent      | `0..=256` IDs (`1..=128` B ASCII) | Snapshot of `data_camera_ids` acknowledged when silencing the destructive-writes warning (`[]` means all cameras). Resets if scope expands or flag re-enables.                    |
| `allow_writes`                                 | `bool`                 | `false`     | `true`/`false`                    | Permits Administrator KeepPeek configuration write tools after explicit approval.                                                                                                 |
| `allow_camera_device_writes`                   | `bool`                 | `false`     | `true`/`false`                    | Permits live on-camera hardware writes via `update_camera_device_settings` (`dry_run: false`).                                                                                    |
| `allow_snapshots`                              | `bool`                 | `false`     | `true`/`false`                    | Permits privacy-gated single-frame snapshots and timeline frame sampling.                                                                                                         |
| `allow_camera_debugging`                       | `bool`                 | `false`     | `true`/`false`                    | Developer opt-in for raw packet/bitstream capture (`camera_debugging`). See [MCP debugging guide](https://github.com/xnorpx/keeppeek/blob/main/docs/mcp-debugging.md).            |
| `allow_data_management`                        | `bool`                 | `false`     | `true`/`false`                    | Administrator opt-in for non-destructive data tools such as `manage_saved_searches`, exports, triage, bookmarks, and retention pins.                                              |
| `allow_destructive_data_writes`                | `bool`                 | `false`     | `true`/`false`                    | Administrator opt-in for irreversible plan-then-confirm recording and event history deletion.                                                                                     |
| `max_concurrent_requests`                      | `usize`                | `4`         | `1..=32`                          | Maximum simultaneous in-flight MCP requests.                                                                                                                                      |
| `max_response_bytes`                           | `usize`                | `65536`     | `4096..=262144`                   | Maximum serialized JSON-RPC response size in bytes (`get_camera_snapshot` and `get_event_snapshot` use `max_snapshot_bytes`).                                                     |
| `request_timeout_seconds`                      | `u64`                  | `15`        | `1..=60`                          | Server-side deadline per MCP request, in seconds.                                                                                                                                 |
| `max_snapshot_bytes`                           | `usize`                | `262144`    | `16384..=1048576`                 | Maximum encoded JPEG size for `get_camera_snapshot` and `get_event_snapshot`, in bytes (plus base64 and metadata overhead).                                                       |
| `max_snapshot_dimension`                       | `u32`                  | `1280`      | `160..=1920`                      | Maximum width or height of returned snapshot frames, in pixels.                                                                                                                   |
| `snapshot_min_interval_seconds`                | `u64`                  | `5`         | `1..=300`                         | Minimum interval between snapshot captures per camera, in seconds.                                                                                                                |
| `max_timeline_sample_frames`                   | `u32`                  | `8`         | `1..=16`                          | Maximum frames returned per timeline frame-sampling call.                                                                                                                         |
| `max_debug_capture_bytes`                      | `usize`                | `67108864`  | `1048576..=268435456`             | Maximum byte budget for one camera debug capture session (`64 MiB` default, `1 MiB`–`256 MiB`).                                                                                   |
| `max_debug_storage_bytes`                      | `u64`                  | `536870912` | `16777216..=4294967296`           | Maximum retained disk storage budget for camera debug captures (`512 MiB` default, `16 MiB`–`4 GiB`).                                                                             |
| `debug_camera_ids`                             | `Vec<String>`          | `[]`        | `0..=256` IDs (`1..=128` B ASCII) | Optional allowlist of camera IDs permitted for MCP camera debugging. Empty list permits all cameras.                                                                              |
| `data_camera_ids`                              | `Vec<String>`          | `[]`        | `0..=256` IDs (`1..=128` B ASCII) | Optional allowlist of camera IDs permitted for MCP data management and destructive data writes. Empty list permits all cameras.                                                   |

### Human-only enable, agent self-disable, and 7-day warning

MCP access serves as a temporary maintenance surface rather than a permanent open door:

- **Agent self-disable (`disable_mcp_access`):** An Administrator agent can turn off MCP by calling `disable_mcp_access` with `{ "confirm": true }` and an optional `reason`. This works even when `[mcp].allow_writes = false`, unless `--read-only` or `X-KeepPeek-MCP-Read-Only: true` blocks it. KeepPeek persists `[mcp].enabled = false` (failing safe live if persistence fails), drops pending `/mcp/secret-entry` handoffs, and switches `/mcp` to `404` immediately.
- **Human-only enable and warning silence:** No MCP tool can enable MCP, raise data-access flags, or silence warnings. Enabling MCP, raising `allow_data_management` or `allow_destructive_data_writes`, or silencing warnings over WebRTC (`keeppeek.mcp-access.v1`) requires a **human Administrator** (trusted local network or interactive OIDC/identity-proxy browser session). KeepPeek rejects Bearer keys with `403`.
- **Bearer restore boundaries:** Bearer-authenticated `POST /config/apply` calls return `403` if they try to enable `[mcp]`, silence warnings, reset `enabled_at_unix_secs`, raise `[mcp]` capability flags or `max_timeline_sample_frames`, expand `debug_camera_ids` or `data_camera_ids`, or change `[access]`, `[external_auth]`, or `[external_identities]` policy.
- **7-day, debugging, and data-access warnings:** KeepPeek raises an Administrator warning (`scope: "mcp"`) in health and the Web UI when `[mcp].enabled` stays `true` for `>= 7` days unsilenced. It also raises this warning when `allow_camera_debugging`, `allow_data_management`, or `allow_destructive_data_writes` stays unsilenced for the active scope. Use **Disable MCP**, **Disable data access**, or **Silence warning** directly in the banner or panel. Disabling and re-enabling MCP resets the timer and clears silence records.

See [Configuration reference](./configuration-reference.md#mcp-server) for complete `[mcp]` serialization and validation details.

## Connect an MCP client

Create a dedicated named credential in **Settings → Access** for each MCP client so audit logs track it separately. Separate credentials also let you rotate or revoke each client independently. Use **User** for camera-scoped read-only monitoring, or **Administrator** for diagnostics, onboarding, hardware tuning, and configuration management. See [Authentication and access control](./authentication.md).

Ready-to-adapt client templates (`examples/integrations/mcp/claude_desktop_config.json`, `examples/integrations/mcp/cursor-mcp.json`, and `examples/integrations/mcp/README.md`) live in the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples).

### Install the multi-client agent plugin

Install the MIT-licensed plugin bundle from [`xnorpx/keeppeek-agent-plugin`](https://github.com/xnorpx/keeppeek-agent-plugin). KeepPeek distributes this bundle directly from GitHub without third-party store submissions. It bundles the local `keeppeek mcp` stdio bridge with both canonical KeepPeek skills (`keeppeek-mcp` and `keeppeek-camera-debug`).

| Client                    | Direct install from GitHub                                                                                                                                                  |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Antigravity**           | `agy plugin install https://github.com/xnorpx/keeppeek-agent-plugin` (or clone into `~/.gemini/config/plugins/keeppeek` or `%USERPROFILE%\.gemini\config\plugins\keeppeek`) |
| **Claude Code**           | `/plugin marketplace add xnorpx/keeppeek-agent-plugin`, then `/plugin install keeppeek@keeppeek`                                                                            |
| **OpenAI Codex**          | `codex plugin marketplace add https://github.com/xnorpx/keeppeek-agent-plugin`, then install `keeppeek`                                                                     |
| **Cursor**                | Add `xnorpx/keeppeek-agent-plugin` in Cursor plugin marketplace settings, or clone it locally                                                                               |
| **VS Code / Copilot CLI** | `copilot plugin marketplace add xnorpx/keeppeek-agent-plugin`, then `copilot plugin install keeppeek@keeppeek`                                                              |
| **Gemini CLI**            | `gemini extensions install https://github.com/xnorpx/keeppeek-agent-plugin`                                                                                                 |

#### Skill source of truth and daily sync

Skill authoring stays in `xnorpx/keeppeek`, while client packaging lives in `xnorpx/keeppeek-agent-plugin`:

1. **Author skills only in `xnorpx/keeppeek`:** Both canonical skills live in `.agents/skills/keeppeek-mcp/` and `.agents/skills/keeppeek-camera-debug/` under the MIT License (`LICENSE` in each directory plus `license: MIT` frontmatter). Never edit `skills/` directly in the plugin repository.
2. **Automated daily sync (`06:17 UTC`):** The `sync-skills.yml` workflow in `xnorpx/keeppeek-agent-plugin` pulls only those two MIT directories from `xnorpx/keeppeek` (`main`) once per day. Its sync script rejects missing MIT licenses, symlinks, and oversized files before replacing `skills/` atomically.
3. **Pre-push validation:** The sync workflow runs `scripts/validate_plugin.py` and `tests/test_scripts.py` (validating all client manifests, MCP configs, SVG bounds, synced MIT skills, and secrets) before committing. It pushes to `main` only when synced skill files change.
4. **On-demand sync and manifest updates:** Run `gh workflow run sync-skills.yml --repo xnorpx/keeppeek-agent-plugin` to pull a merged skill update immediately. Update client manifests, MCP configs, or branding assets directly in `xnorpx/keeppeek-agent-plugin`.

### Local `stdio` bridge

Most desktop AI assistants run MCP servers over `stdio`. KeepPeek ships a built-in `stdio` JSON-RPC bridge over `POST /mcp` (requires `[mcp].enabled = true`):

```sh
keeppeek mcp [--server <URL>] [--config <PATH>] [--credential-file <PATH>] [--read-only]
```

- `--server <URL>`: targets a KeepPeek server origin (such as `http://127.0.0.1:8081` or `https://keeppeek.example.net`).
- `--config <PATH>`: selects an alternate `config.toml` when resolving local server settings.
- `--credential-file <PATH>`: reads the Bearer access key from an owner-only file instead of an environment variable.
- `--read-only`: sends `X-KeepPeek-MCP-Read-Only: true` to block all config and camera hardware write tools, even when `[mcp].allow_writes` or `[mcp].allow_camera_device_writes` is `true`.
- In `stdio` mode, `stdout` carries only newline-delimited JSON-RPC frames. KeepPeek writes warnings and logs to `stderr`.

Example MCP client config (Claude Desktop, Cursor, or other `mcpServers` clients) using an environment variable:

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

Example using an owner-only credential file (`chmod 600` on Unix) so the access key stays out of the client JSON file:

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

Remove `"--read-only"` only when you intend to let the assistant apply approved changes against a server with `[mcp].allow_writes = true` or `[mcp].allow_camera_device_writes = true`.

### Remote Streamable HTTP (`POST /mcp`)

Clients supporting MCP Streamable HTTP can send JSON-RPC requests directly to `POST /mcp` after you enable MCP live in **Settings → Integrations → MCP server** or restart with `[mcp].enabled = true`:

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

Omit `X-KeepPeek-MCP-Read-Only` when the client calls approved write tools and the server enables `[mcp].allow_writes = true` or `[mcp].allow_camera_device_writes = true`. Beyond loopback, keep `[access].require_secure_remote = true` and serve HTTPS through a reverse proxy listed in `[access].trusted_proxies`, or connect over a private VPN. KeepPeek rejects direct remote plain HTTP with `426`.

## Manage secrets without plaintext chat (`keeppeek secret` and loopback UI handoff)

KeepPeek rejects raw camera passwords and webhook secrets in MCP tool arguments, and assistants must never ask for passwords in chat. Store secrets in `secrets.toml` out-of-band using the CLI or loopback handoff, then reference them as `{secret:KEY}` or `{secret:KEY|url}`.

### `keeppeek secret` CLI

Manage `secrets.toml` entries from a local shell without putting secret values in command-line arguments:

```sh
keeppeek secret set <KEY> [--config <PATH>] [--server <URL>] [--stdin]
keeppeek secret list [--config <PATH>]
keeppeek secret remove <KEY> [--config <PATH>]
```

- Keys must match `^[A-Z_][A-Z0-9_]*$` (1–128 bytes). Values must be non-empty, at most 4 KiB, and contain no NUL bytes.
- `keeppeek secret set` reads values only from a no-echo terminal prompt or `--stdin`, never from positional arguments or flags.
- `keeppeek secret list` prints sorted key names only and never prints values.
- Writes enforce owner-only permissions (`0600` on Unix, owner-only DACL on Windows), atomic replacement under the config lock, and zeroized temporary buffers.
- A running KeepPeek server detects `secrets.toml` updates automatically so new keys work in `probe_camera_streams` and `manage_camera` without restarting.

### Loopback-only secret-entry UI handoff (`GET` / `POST /mcp/secret-entry`)

When an assistant sees a missing key in `list_secret_keys`, it calls `request_secret_entry` to create a single-use handoff (`60..=300` s, default 180 s, cap 16 pending handoffs). KeepPeek returns a loopback URL:

```text
http://127.0.0.1:<port>/mcp/secret-entry?token=<256-bit-single-use-token>
```

- Open the link locally on the recorder host, enter the values in the HTML form, and submit. KeepPeek writes `secrets.toml` atomically, reloads secrets live without restarting, invalidates the token, logs a value-free audit event, and never echoes secret values.
- The assistant polls `get_secret_entry_status`, which returns only `status` (`"pending"`, `"completed"`, `"expired"`, or `"failed"`), `configured_keys`, and `expires_at_ms`.
- `/mcp/secret-entry` accepts loopback peers only. KeepPeek rejects non-loopback connections, proxy-forwarded requests, non-loopback `Host` headers, and cross-origin `POST` calls with `403`. When `[mcp].enabled = false`, it returns `404`.
- Form responses enforce `Cache-Control: no-store`, `Referrer-Policy: same-origin`, `X-Frame-Options: DENY`, and a strict Content Security Policy.

## Available MCP tools (72 total) and resources

KeepPeek also exposes three read-only MCP resources via `resources/list` and `resources/read`: `keeppeek://health`, `keeppeek://config/summary` (Administrator), and `keeppeek://logs/recent` (Administrator). All pass through `SecretRedactor`.

### Read-only, dry-run, onboarding, and secret-handoff tools (33)

These tools never change persisted KeepPeek configuration or on-camera hardware settings. `plan_configuration_change` and `plan_config_patch` always run as dry-run previews and stay available when `allow_writes = false`.

| Tool                         | Minimum role  | Purpose                                                                                                                                                                   |
| ---------------------------- | ------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `get_server_health`          | User          | Recorder status, stream health, and disk pressure (filtered to permitted cameras for Users).                                                                              |
| `search_events`              | User          | Search stored events with object-class, zone, confidence, origin, workflow, and HMAC-sealed pagination filters (max 100 per page).                                        |
| `get_activity_summary`       | User          | Compute bounded hourly, daily, or weekly event analytics, camera and type breakdowns, and period comparisons over permitted cameras.                                      |
| `list_saved_searches`        | User          | List owner-scoped saved event searches from `[saved_event_searches]`.                                                                                                     |
| `get_recording_coverage`     | User          | Inspect paginated recorded intervals and coverage gaps for permitted cameras over a bounded time window (`page_token` supported).                                         |
| `list_recording_segments`    | User          | List paginated catalog recording segments for one permitted camera with size, active/finalized, protected, pinned, archive, and optional codec fields.                    |
| `list_exports`               | User          | List media export jobs owned by the caller across permitted cameras.                                                                                                      |
| `get_export_status`          | User          | Inspect status, progress, file name, and SHA-256 provenance for one owned export job.                                                                                     |
| `search_logs`                | Administrator | Query redacted server logs filtered by level, target, camera, time, and limit.                                                                                            |
| `get_logging_settings`       | Administrator | Inspect active logging destination and diagnostic filter settings.                                                                                                        |
| `get_configuration`          | Administrator | Read current configuration with `{secret:KEY}` references preserved and raw secrets redacted.                                                                             |
| `list_secret_keys`           | Administrator | Return sorted key names from `secrets.toml` without ever returning secret values.                                                                                         |
| `plan_configuration_change`  | Administrator | Test a proposed camera or default configuration change (including `tapo`, `events`, audio, and `name`) and return `plan_id`, revision, redacted diff, and impact.         |
| `plan_config_patch`          | Administrator | Dry-run an RFC 6902 JSON Patch or RFC 7396 JSON Merge Patch against `config.toml` while enforcing protected fields, `{secret:KEY}` references, and loopback anti-lockout. |
| `get_storage_status`         | Administrator | Inspect storage configuration, disk pressure, named volumes, archive status, and maintenance state.                                                                       |
| `get_notification_status`    | Administrator | Summarize notification rules, cloud push status, and MQTT delivery health without raw secrets.                                                                            |
| `get_homekit_status`         | Administrator | Inspect sanitized Apple HomeKit export settings, revision, Bonjour mDNS health, and per-camera status (no PIN/QR).                                                        |
| `discover_cameras`           | Administrator | Run a bounded LAN camera discovery probe.                                                                                                                                 |
| `search_camera_catalog`      | Administrator | Search KeepPeek's embedded camera catalog (`limit` `1..=25`) and attach credential-free RTSP `stream_hints` by IP.                                                        |
| `probe_camera_streams`       | Administrator | Probe ONVIF/RTSP streams using single `{secret:KEY}` refs or `credential_candidates` (max 5), returning refs only.                                                        |
| `request_secret_entry`       | Administrator | Create a single-use loopback `/mcp/secret-entry` handoff URL and CLI instructions for missing secret keys.                                                                |
| `get_secret_entry_status`    | Administrator | Read whether a secret-entry handoff is `pending`, `completed`, `expired`, or `failed` (never returns values).                                                             |
| `get_camera_device_settings` | Administrator | Read live on-camera hardware settings and supported/unsupported sections for one configured camera.                                                                       |
| `get_runtime_configuration`  | Administrator | Read runtime storage, retention, and listener settings and revision.                                                                                                      |
| `list_runtime_profiles`      | Administrator | List saved runtime profiles and active selection.                                                                                                                         |
| `get_metrics_snapshot`       | Administrator | Read parsed server, camera, and storage Prometheus metrics as structured JSON (`generated_at_ms`).                                                                        |
| `inspect_camera_pipeline`    | Administrator | Read live camera ingest backend, stream, health, and profile summary without enabling `[mcp].allow_camera_debugging`.                                                     |
| `get_access_audit`           | Administrator | Inspect redacted access, credential, and MCP audit log entries.                                                                                                           |
| `list_operational_events`    | Administrator | List bounded system and camera operational events without raw credentials.                                                                                                |
| `get_restore_status`         | Administrator | Read active `POST /config/apply` restore journal status if available.                                                                                                     |
| `get_privacy_status`         | User          | Inspect per-camera privacy schedule and temporary override state without exposing secrets.                                                                                |
| `get_maintenance_job`        | Administrator | Inspect status, scope, and per-recording objects for one recording maintenance job owned by the calling Administrator.                                                    |
| `list_maintenance_jobs`      | Administrator | List recent recording maintenance jobs owned by the calling Administrator.                                                                                                |

### Opt-in KeepPeek configuration and device control write tools (18)

Configuration and live camera control write tools require `[mcp].allow_writes = true`, an **Administrator** credential (or trusted-local Administrator access), and neither `--read-only` nor `X-KeepPeek-MCP-Read-Only: true`:

| Tool                            | Minimum role  | Purpose                                                                                                                                                                                                                                                                                                                                                           |
| ------------------------------- | ------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `apply_configuration_plan`      | Administrator | Apply a previously reviewed `plan_configuration_change` plan with revision guard.                                                                                                                                                                                                                                                                                 |
| `apply_config_patch`            | Administrator | Atomically apply a previously reviewed `plan_config_patch` plan when `expected_configuration_revision` still matches.                                                                                                                                                                                                                                             |
| `manage_camera`                 | Administrator | Add, update, or remove a camera by IP address (including `tapo`, `events`, audio, and `name`) using `{secret:KEY}` or `{secret:KEY\|url}` references only.                                                                                                                                                                                                        |
| `update_runtime_configuration`  | Administrator | Update runtime host, port, or storage settings (`profile`, `short_term_max_bytes`, limits) and sync `named_volumes` and catalog volume bindings.                                                                                                                                                                                                                  |
| `manage_storage_volumes`        | Administrator | Configure `[[storage.named_volumes.volumes]]`, placement rules, and `[storage.archive]` with `{secret:KEY}` credential validation.                                                                                                                                                                                                                                |
| `manage_notification_rule`      | Administrator | List, draft, publish, enable, disable, or delete `[[notifications.rules]]` with `{secret:KEY}` validation on non-browser destinations.                                                                                                                                                                                                                            |
| `manage_mqtt_forwarder`         | Administrator | Configure `[event_forwarder.mqtt]` broker, topic, QoS, outbox, Home Assistant discovery, and `{secret:KEY}` password references.                                                                                                                                                                                                                                  |
| `manage_camera_ingest`          | Administrator | Configure `[camera_ingest.ftp]`, `[camera_ingest.smtp]`, and `[[camera_ingest.sources]]` (`password` requires `{secret:KEY}`).                                                                                                                                                                                                                                    |
| `manage_privacy`                | Administrator | Configure `[privacy]` default and per-camera schedules and reload live privacy policy.                                                                                                                                                                                                                                                                            |
| `manage_peek_layouts`           | Administrator | Read or replace `[peek_layouts]` shared and per-user dashboard layouts with revision checks.                                                                                                                                                                                                                                                                      |
| `manage_configuration_template` | Administrator | List, create, update, or delete reusable camera configuration templates.                                                                                                                                                                                                                                                                                          |
| `update_system_settings`        | Administrator | Update non-secret system sections (`[server]`, `[webrtc]`, `[analytics]`, `[battery_wake]`, `[cloud_notifications]` booleans, `[direct_card]`, `[logging].service`, `[operational_events]`, `[remote_relay]` `enabled`/`keepalive_secs`, `[sharing]`, `[updates]`, `[usage_reporting]`, `[access]` with loopback anti-lockout, and non-privilege `[mcp]` limits). |
| `restart_server`                | Administrator | Request a clean supervised restart (`confirm: true`) when `restart_required` is `true` and KeepPeek runs under `keeppeek-supervisor`.                                                                                                                                                                                                                             |
| `manage_homekit`                | Administrator | Configure Apple HomeKit export (`expected_revision`) or reset a camera's pairings (`confirm: true`) without returning setup codes or QR payloads.                                                                                                                                                                                                                 |
| `set_runtime_profile`           | Administrator | Activate or update runtime profile selection.                                                                                                                                                                                                                                                                                                                     |
| `set_logging_filter`            | Administrator | Update the live diagnostic log filter atomically (bounded to 512 bytes).                                                                                                                                                                                                                                                                                          |
| `control_camera_ptz`            | Administrator | Inspect PTZ capabilities/presets (`status`, `list_presets`) or drive movement (`move`, `stop`, `goto_preset`) with non-blocking stop timer.                                                                                                                                                                                                                       |
| `restart_camera_ingress`        | Administrator | Request an immediate restart of one camera's live ingest worker.                                                                                                                                                                                                                                                                                                  |

### Opt-in data management, destructive maintenance, hardware write, snapshot, debug, and governance tools (21)

| Tool                            | Minimum role                        | Gate & purpose                                                                                                                                                                                                                    |
| ------------------------------- | ----------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `manage_saved_searches`         | Administrator                       | Create, update, or remove owner-scoped saved searches when `[mcp].allow_data_management = true`, within `data_camera_ids` scope, and without `--read-only`.                                                                       |
| `triage_events`                 | Administrator                       | Bulk-mark 1 to 128 events `reviewed` or `dismissed` with revision guards when `[mcp].allow_data_management = true`, within `data_camera_ids` scope, and without `--read-only`.                                                    |
| `manage_event_bookmarks`        | User (list) / Administrator (write) | List shared event bookmarks for permitted cameras (read-only), or `set`/`delete` notes when `[mcp].allow_data_management = true`, within `data_camera_ids` scope, and without `--read-only`.                                      |
| `manage_retention_pins`         | User (list) / Administrator (write) | List retention pins for permitted cameras (read-only), or `create`/`delete` pins protecting windows from cleanup when `[mcp].allow_data_management = true`, within `data_camera_ids` scope, and without `--read-only`.            |
| `create_clip_export`            | Administrator                       | Start a standalone MP4 clip export for a camera window when `[mcp].allow_data_management = true`, within `data_camera_ids` scope, and without `--read-only`.                                                                      |
| `create_timelapse_export`       | Administrator                       | Preview (`preview_only: true`) or build a silent timelapse MP4 export when `[mcp].allow_data_management = true` and within `data_camera_ids` scope (`preview_only: false` also requires writable MCP).                            |
| `cancel_export`                 | Administrator                       | Cancel a running owned export job when `[mcp].allow_data_management = true`, within `data_camera_ids` scope, and without `--read-only`.                                                                                           |
| `delete_export`                 | Administrator                       | Remove a completed, failed, or cancelled unshared export job when `[mcp].allow_data_management = true`, within `data_camera_ids` scope, and without `--read-only`.                                                                |
| `read_export_chunk`             | Administrator                       | Read bounded base64 byte chunks (`1..=131072` B) of a ready export MP4 or timelapse manifest when `[mcp].allow_data_management = true` and within `data_camera_ids` scope. Used by `keeppeek mcp pull-export`.                    |
| `preview_recording_deletion`    | Administrator                       | Prepare a nonce- and revision-guarded preview for irreversible recording deletion when `[mcp].allow_destructive_data_writes = true`, within `data_camera_ids` scope, and without `--read-only`.                                   |
| `confirm_recording_deletion`    | Administrator                       | Confirm a prepared recording deletion job with nonce, confirmation text, and revision when `[mcp].allow_destructive_data_writes = true`, within `data_camera_ids` scope, and without `--read-only`.                               |
| `cancel_maintenance_job`        | Administrator                       | Cancel a prepared or pending recording deletion job when `[mcp].allow_destructive_data_writes = true`, within `data_camera_ids` scope, and without `--read-only`.                                                                 |
| `preview_event_deletion`        | Administrator                       | Snapshot up to 1,000 matching events (excluding retention-pinned and unrequested bookmarked events) into a guarded deletion plan when `[mcp].allow_destructive_data_writes = true`, within `data_camera_ids`, and writable MCP.   |
| `confirm_event_deletion`        | Administrator                       | Permanently delete events from a prepared plan in 250-event transactions, reconcile analytics rollups, unlink unreferenced thumbnails, and log `event_delete` when `[mcp].allow_destructive_data_writes = true` and writable MCP. |
| `update_camera_device_settings` | Administrator                       | Defaults to `dry_run: true` (redacted diff). Live writes (`dry_run: false`) need `[mcp].allow_camera_device_writes = true` and no `--read-only`. Always rejects firmware, reboot, network, and password writes (`403`).           |
| `get_camera_snapshot`           | User                                | Capture one privacy-gated, downscaled JPEG frame for a permitted camera when `[mcp].allow_snapshots = true`.                                                                                                                      |
| `get_timeline_frame`            | User                                | Extract one privacy-gated, downscaled JPEG frame from recorded `main` or `sub` footage near `timestamp_ms` when `[mcp].allow_snapshots = true`.                                                                                   |
| `sample_timeline_frames`        | User                                | Sample up to `[mcp].max_timeline_sample_frames` evenly spaced recorded JPEG frames over a 24-hour max window when `[mcp].allow_snapshots = true`.                                                                                 |
| `get_event_snapshot`            | User                                | Return one privacy-gated, single-frame JPEG still for an authorized event when `[mcp].allow_snapshots = true`.                                                                                                                    |
| `camera_debugging`              | Administrator                       | Developer packet/bitstream capture and sanitized repro-fixture export when `[mcp].allow_camera_debugging = true`. See [MCP debugging guide](https://github.com/xnorpx/keeppeek/blob/main/docs/mcp-debugging.md).                  |
| `disable_mcp_access`            | Administrator                       | Self-disable governance tool (`{"confirm": true}`). Persists `[mcp].enabled = false` and turns `/mcp` off live even when `allow_writes = false`.                                                                                  |

To download a completed clip or timelapse export with streaming SHA-256 verification without exceeding JSON-RPC payload caps, run:

```sh
keeppeek mcp --server <URL> pull-export <EXPORT_ID> --output <PATH> [--artifact media|manifest]
```

## Multi-candidate stream probing and on-camera hardware support

### Pre-populated `secrets.toml` multi-candidate probing

When a site stores known camera credential pairs in `secrets.toml`, an assistant can pass up to **5** `{secret:KEY}` pairs in `probe_camera_streams.credential_candidates`:

- KeepPeek rejects raw credential fields and inline RTSP userinfo or query-string credentials.
- Targets enforce SSRF bounds: KeepPeek blocks unspecified, multicast, broadcast, link-local (`169.254.0.0/16`), public IPs, unconfigured loopback addresses, and mismatched RTSP URL hosts.
- Probing stops immediately on the first matching credential pair, a camera lockout, HTTP `429`, or an unreachable host.
- Responses return only `matched_credentials` (`{secret:KEY}` references), `failed_candidates` indexes, `recommended_backend`, proven RTSP URLs, and redacted diagnostics.

### Honest on-camera hardware capability matrix

`get_camera_device_settings` and `update_camera_device_settings` normalize hardware controls into seven sections (`encoder`, `imaging`, `lighting`, `motion`, `osd`, `time`, `ptz`) and report unsupported sections per protocol:

| Camera protocol | Supported sections and capabilities                                                                                                                                                                                                         |
| --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Reolink         | `encoder` (read), `imaging` (brightness, contrast, saturation, sharpness, day/night, HDR), `lighting` (IR mode, white LED), `motion` (MD & AI sensitivity), `osd` (channel name, max 32 chars), `time` (clock/NTP), `ptz` (presets, guard). |
| Hikvision ISAPI | `encoder` (stream resolution, bitrate, framerate), `motion` (motion + smart rules: `line`, `field`, `region_entrance`, `region_exit`), `time` (`manual`/`ntp`), `ptz` (`store_preset` 1–300).                                               |
| Dahua           | `encoder`, `imaging`, `lighting`, `motion`, `osd`, `time`, `ptz` (normalized capability probe and settings apply via camera CGI/ONVIF).                                                                                                     |
| TP-Link Tapo    | Normalized capability probe and writable settings across supported Tapo sections (`imaging`, `lighting`, `motion`, `osd`, `time`, `ptz`).                                                                                                   |
| ONVIF           | `encoder` (video encoder settings bounded by camera `GetVideoEncoderConfigurationOptions`), `osd` (plain-text OSD up to 64 chars).                                                                                                          |
| RTSP-only       | None (`supported_sections: []`, all 7 sections in `unsupported_sections`). Live writes return `501`.                                                                                                                                        |

## Safe configuration workflow

KeepPeek enforces plan-before-apply so an assistant never changes cameras, hardware settings, or storage blindly:

1. Inspect current config (`get_configuration`) and available secret key names (`list_secret_keys`).
2. Add missing passwords out-of-band via `keeppeek secret set <KEY>`, `request_secret_entry`, or `KEEPPEEK_SECRET_<KEY>`. Reference them as `{secret:KEY}` or `{secret:KEY|url}`, and never paste raw passwords into chat.
3. Run `discover_cameras` and `search_camera_catalog` for new cameras, test streams with `probe_camera_streams`, then run `plan_configuration_change`.
4. Review the redacted diff, errors, revision, and live-apply versus restart summary.
5. Approve the plan explicitly, then let the assistant call `apply_configuration_plan` or the approved `manage_camera` write.
6. For on-camera hardware edits, inspect with `get_camera_device_settings`, preview with `update_camera_device_settings` (`dry_run: true`), approve explicitly, and apply with `dry_run: false` (requires `[mcp].allow_camera_device_writes = true`).
7. Inspect `get_server_health` and `search_logs` to confirm activation, or restart KeepPeek if the plan requires a restart.

See [Visual configuration management](./configuration-management.md) for revision conflicts, inheritance, and template rules.

## Protocol debugging and local supervisor development

Developer workflows cover decrypted PCAPNG and elementary bitstream capture (`camera_debugging`), remote log streaming (`keeppeek mcp logs --follow`), capture downloads (`keeppeek mcp pull-capture`), sanitized `keeppeek.camera-repro.v1` replay fixtures, and `--allow-local` supervised hot-swaps. See [MCP camera protocol debugging and local supervisor development](https://github.com/xnorpx/keeppeek/blob/main/docs/mcp-debugging.md).

## Security, privacy, and resource boundaries

- **Authentication, RBAC, and audit:** `POST /mcp` reuses `[access]` authentication and authorization. **User** credentials can call only read-only camera-scoped tools (`get_server_health`, `search_events`, `get_activity_summary`, `list_saved_searches`, `get_recording_coverage`, `list_recording_segments`, `list_exports`, `get_export_status`, `list_operational_events`, `get_privacy_status`, list actions on `manage_event_bookmarks` and `manage_retention_pins`, and snapshot/timeline-frame tools when enabled) on granted cameras. **Administrator** credentials cover logs, config, secret handoffs, discovery, probing, hardware settings, data management, destructive maintenance, and writes. Narrow `[access].local_networks` if a local client must stay restricted to **User**.
- **Secret redaction:** `SecretRedactor` scrubs every MCP response, diff, probe diagnostic, log result, and error. It strips `secrets.toml` values (including URL-encoded forms), credential-like fields, URL userinfo, and sensitive query parameters while preserving `{secret:KEY}` references.
- **DNS rebinding and cross-origin protection:** KeepPeek allows non-browser MCP clients that omit `Origin`. Unauthenticated trusted-local requests require `Host` of `localhost`, `127.0.0.1`, or `[::1]` (`403` otherwise). Browser `Origin` requests must match `[direct_card].allowed_origins` and send `Authorization: Bearer <key>`. `/mcp/secret-entry` allows loopback peers only and rejects proxy-forwarded headers.
- **Fail-closed privacy and snapshot limits:** `get_camera_snapshot` and `get_event_snapshot` require `[mcp].allow_snapshots = true`, camera view permission, `snapshot_min_interval_seconds`, and inactive camera privacy (`[privacy]` schedules and runtime profiles). Both tools fail closed if KeepPeek cannot confirm privacy state.
- **Concurrency and payload caps:** Simultaneous calls cap at `max_concurrent_requests`, enforce `request_timeout_seconds`, and reject responses above `max_response_bytes`. Automated assistants cannot starve camera ingest, recording, or live playback.

## Troubleshooting

| Symptom                                                                  | What to inspect                                                                                                                                                                           |
| ------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `POST /mcp` or `/mcp/secret-entry` returns `404`                         | Confirm a human Administrator enabled MCP in **Settings → Integrations → MCP server**, or set `[mcp].enabled = true` in `config.toml` and restarted.                                      |
| `POST /mcp` returns HTTP `403` (Origin/Host) or JSON-RPC `-32001` (RBAC) | Inspect `[direct_card].allowed_origins` for missing `Origin`, confirm `Host` is local for local trust, or look for `-32001` on HTTP `200` when a User token called an Administrator tool. |
| `/mcp/secret-entry` returns `403` or `410`                               | Open the link directly from loopback without a reverse proxy, and confirm the single-use token stays valid and unused.                                                                    |
| `POST /mcp` returns `426`                                                | `[access].require_secure_remote = true` blocks remote plain HTTP. Use HTTPS via a trusted proxy or a private VPN.                                                                         |
| Configuration write tool denied                                          | Confirm `[mcp].allow_writes = true`, an Administrator credential, and no `--read-only` flag.                                                                                              |
| On-camera hardware write denied (`403`)                                  | Confirm `[mcp].allow_camera_device_writes = true`, no `--read-only` flag, and no excluded security field in the request.                                                                  |
| `probe_camera_streams` rejects input                                     | Replace raw passwords or inline RTSP credentials with `{secret:KEY}` refs and keep `credential_candidates` to at most 5.                                                                  |
| `get_camera_snapshot` or `get_event_snapshot` denied                     | Confirm `[mcp].allow_snapshots = true`, camera view permission, inactive privacy mode, and `snapshot_min_interval_seconds`.                                                               |
| `camera_debugging` denied                                                | Confirm `[mcp].allow_camera_debugging = true`, an Administrator credential, `debug_camera_ids` scope, and no `--read-only` flag for capture or removal actions.                           |
| Request returns `429` or `503` or times out                              | Too many simultaneous MCP calls (`max_concurrent_requests`), camera rate-limit/lockout, or slow probe exceeding `request_timeout_seconds`.                                                |
| `apply_configuration_plan` fails conflict                                | Config changed after plan creation. Call `get_configuration` and generate a fresh plan.                                                                                                   |
| `keeppeek mcp` fails to connect remotely                                 | Confirm `KEEPPEEK_ACCESS_KEY` or `--credential-file` is readable, and confirm `--server` targets the HTTPS origin.                                                                        |
