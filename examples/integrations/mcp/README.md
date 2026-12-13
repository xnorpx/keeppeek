<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# MCP client templates (Claude Desktop & Cursor)

Starter Model Context Protocol (MCP) client configurations for connecting Claude Desktop, Cursor, or any `mcpServers`-compatible assistant to KeepPeek through the built-in `keeppeek mcp` stdio bridge.

Both templates pass `--read-only` by default. This sends `X-KeepPeek-MCP-Read-Only: true` and blocks every configuration and hardware write tool even if `[mcp].allow_writes` is enabled on the server.

## Files in this directory

| File                                                     | Target                                                                |
| -------------------------------------------------------- | --------------------------------------------------------------------- |
| [claude_desktop_config.json](claude_desktop_config.json) | Remote HTTPS KeepPeek server using an owner-only `--credential-file`. |
| [cursor-mcp.json](cursor-mcp.json)                       | Local loopback KeepPeek server (`http://127.0.0.1:8081`, read-only).  |

## Quick setup

1. Enable MCP access in KeepPeek from a trusted-local browser at **Settings → Integrations → MCP server** (or set `[mcp].enabled = true` in `config.toml` and restart).
2. For remote access, create a dedicated named credential in **Settings → Access** (**User** role for camera-scoped read-only inspection, or **Administrator** for full health, log, and storage diagnostics) and store only the UUID in an owner-only file:
   ```sh
   umask 077
   printf '%s\n' '<paste-your-uuid-here>' > "$HOME/.config/keeppeek/keeppeek-mcp.key"
   ```
3. Copy the matching JSON snippet into your client configuration file, replacing `https://keeppeek.home.example` and `/path/to/keeppeek-mcp.key` with your real values:
   - **Claude Desktop (macOS):** `~/Library/Application Support/Claude/claude_desktop_config.json`
   - **Claude Desktop (Windows):** `%APPDATA%\Claude\claude_desktop_config.json`
   - **Cursor:** `.cursor/mcp.json` (project) or `~/.cursor/mcp.json` (global)
4. Export KeepPeek's bundled agent skill so your assistant follows KeepPeek's secret-hygiene and dry-run workflows:
   ```sh
   keeppeek mcp skill --output ./skills/keeppeek-mcp
   ```
5. Remove `--read-only` only when you intentionally allow the assistant to propose and apply approved configuration changes against a server with `[mcp].allow_writes = true`.

## Example prompts

- _"Check KeepPeek server health and list any cameras with stale frames or recording gaps in the last 24 hours."_
- _"Summarize storage usage, effective retention days per camera, and whether any cleanup pressure warnings are active."_
- _"Search today's events for `person` detections on the front door camera with confidence above 0.8."_
- _"Inspect the effective configuration for `192.0.2.10` without revealing any secrets and check whether pre-roll is enabled."_
- _"Plan a configuration change to add a 5-second pre-roll to `front_door` and show me the exact diff before applying anything."_
- _"Disable MCP access now that diagnostics are finished (`disable_mcp_access`)."_

## Related documentation

- [MCP server and LLM configuration](../../../book/src/mcp.md)
- [Configuration reference — MCP server](../../../book/src/configuration-reference.md#mcp-server)
