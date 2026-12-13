<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# 01 — Home starter configuration

A minimal two-camera setup for a residential network with wired H.264/RTSP cameras, `event-boost` recording, 5-second pre-roll, and bounded disk safety thresholds.

## What this pack configures

- **Shared defaults (`[camera_defaults]`):** Shared camera credentials from `secrets.toml`, TCP transport, `event-boost` recording (continuous low-bitrate sub stream with automatic main-stream promotion during events), 5-second encoded pre-roll, and 60-second event windows.
- **Storage safety (`[storage]`):** A 250 GiB long-term recording budget, 90% filesystem usage ceiling, 20 GiB warning / 10 GiB critical free-space floors, and bounded pre-roll memory caps.
- **Two wired cameras (`[cameras.*]`):** `front_door` (`192.0.2.10`) inheriting shared credentials, and `driveway` (`192.0.2.11`) overriding its password via `{secret:DRIVEWAY_CAMERA_PASSWORD}`.

## How to use it

1. Copy `config.toml` and `secrets.toml.example` into your KeepPeek configuration directory:
   - Linux: `~/.config/keeppeek/`
   - macOS: `~/Library/Application Support/keeppeek/`
   - Windows: `%APPDATA%\keeppeek\`
   - Docker: `./keeppeek-data/keeppeek/` (mounted at `/config`)
2. Rename `secrets.toml.example` to `secrets.toml`, restrict permissions (`chmod 600 secrets.toml` on Unix), and replace the placeholder values.
3. Replace the RFC 5737 documentation IPs (`192.0.2.10`, `192.0.2.11`) in `config.toml` with your camera IPv4 addresses.
4. Start KeepPeek and open `http://localhost:8081/setup` from a local browser to verify storage write proof and retrieve your generated initial Administrator key.

## Related documentation

- [Get started](../../../book/src/get-started.md)
- [Configuration reference](../../../book/src/configuration-reference.md)
- [Recording and evidence](../../../book/src/recording-and-evidence.md)
