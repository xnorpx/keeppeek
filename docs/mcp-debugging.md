# MCP camera protocol debugging and local supervisor development

This engineering guide documents KeepPeek's opt-in `camera_debugging` MCP tool, remote diagnostic CLI utilities (`keeppeek mcp logs` and `keeppeek mcp pull-capture`), offline sanitized fixture replay, and the `--allow-local` live binary hot-swap loop for developers.

For operator setup, authentication, secret handoff, and the standard MCP tool catalog, see [MCP server and LLM configuration](../book/src/mcp.md).

## Security warning and opt-in gate

Setting `[mcp].allow_camera_debugging = true` in `config.toml` grants Administrator MCP clients and AI assistants **full raw access to live video bitstreams, audio streams, decrypted network captures (PCAPNG), and camera protocol transcripts** for `debug_camera_ids` (or all configured cameras when empty).

- KeepPeek emits a prominent `tracing::warn!` on startup and adds an Administrator-only `warning` issue (`scope: "mcp"`) to `ServerHealthResponse` and the Web UI whenever both `enabled` and `allow_camera_debugging` are `true` until silenced via **Silence warning**.
- `camera_debugging_warning_silenced_ids` records the acknowledged `debug_camera_ids` scope separately from `long_enabled_warning_silenced`, so enabling `allow_camera_debugging` or expanding `debug_camera_ids` in `config.toml` across restarts automatically re-arms the warning.
- `camera_debugging` fails closed unless `[mcp].allow_camera_debugging = true`. Mutating and capture actions (`capture`, `compare_transports`, `delete_capture`) reject `--read-only` sessions (`X-KeepPeek-MCP-Read-Only: true`).
- `include_raw_auth` defaults to `false` across `capture`, `compare_transports`, and `inspect_pipeline`; `read_artifact` always passes through `SecretRedactor` (`bypass_redaction = false`) and blocks raw video artifacts (`muxed.mp4`, `*.h264`, `*.h265`) over MCP; and `export_repro_fixture` keeps `strip_credentials: true` by default while rejecting `keep_raw_frames`.
- Enable `allow_camera_debugging` only during active protocol debugging and set `allow_camera_debugging = false` afterward.

## Bundled debugging skill

Export `skills/keeppeek-camera-debug/SKILL.md` from any installed binary:

```sh
keeppeek mcp skill camera-debug
keeppeek mcp skill camera-debug --output ./skills/keeppeek-camera-debug
```

## Remote diagnostic CLI utilities

Top-level options (`--server`, `--config`, `--credential-file`, `--read-only`) must appear **before** `logs` or `pull-capture`:

```sh
keeppeek mcp [--server <URL>] [--credential-file <PATH>] logs [--level <LEVEL>] [--target <SUBSTR>] [--camera <ID>] [--query <SUBSTR>] [--filter <DIRECTIVE>] [--follow] [--limit <N>]
keeppeek mcp [--server <URL>] [--credential-file <PATH>] pull-capture <CAPTURE_ID> --output <DIR> [--artifact <NAME>...]
```

- `keeppeek mcp logs` queries MCP `search_logs` (default `--limit 100`, or polls incrementally with `--follow` using the server log `sequence` cursor and `generation` epoch, `tail` `1..=1000`), filtering by `--level` (`trace | debug | info | warn | error`), `--target`, `--camera`, and `--query`, and printing compact JSONL `LogEntry` lines to `stdout`. Passing `--filter <DIRECTIVE>` temporarily applies an `EnvFilter` via `get_logging_settings` + `set_logging_filter` (requires Administrator + `[mcp].allow_writes = true`, without `--read-only`) and restores the server's unboosted `base_filter` (falling back to `active_filter`) automatically on exit or `Ctrl-C` so concurrent `TraceFilterGuard` boosts are not persisted on disk.
- `keeppeek mcp pull-capture` downloads every artifact (or specific `--artifact <NAME>` files) from `camera_debugging` (`list_captures` + chunked `read_artifact`), writes files atomically inside `--output <DIR>`, verifies SHA-256 digests, and prints `<artifact>\t<bytes>\t<sha256>` to `stdout`.

## `camera_debugging` tool actions

| Action                 | Read-only allowed? | Behavior and bounds                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| ---------------------- | ------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `inspect_pipeline`     | Yes                | Inspect active camera backend, stream state, health, and profile configuration from live `ServerState`.                                                                                                                                                                                                                                                                                                                                                                                                                              |
| `capture`              | No                 | Run a bounded capture (`duration_seconds` `1..=60`, `max_bytes` `65536..=268435456`, `stream`: `"main" \| "sub" \| "both"`) across requested `artifacts` (`"pcapng"`, `"video_bitstream"`, `"audio_bitstream"`, `"muxed_mp4"`, `"protocol_transcript"`, `"traces"`; all six enabled when omitted) and `protocols` (`"rtsp"`, `"audio"`, `"onvif"`, `"isapi"`, `"reolink_http"`, `"reo_proto"`). Optional `trace_filter` (`1..=512` B `EnvFilter`) boosts tracing under an RAII guard and restores the previous filter on completion. |
| `compare_transports`   | No                 | Compare `mode: "media_transports"` or `mode: "event_channels"` side-by-side for a camera; uses `CaptureArtifacts::default()` (`traces: true`, recording `traces.jsonl`) and accepts optional `trace_filter`.                                                                                                                                                                                                                                                                                                                         |
| `read_artifact`        | Yes                | Read any saved capture artifact in bounded chunks (`capture_id`, single-segment `artifact` filename `<= 128` B, `offset` default `0`, `length` `1..=131072` default `65536`, `encoding`: `"auto" \| "base64" \| "utf8"`), returning `total_bytes`, full-file `sha256`, `eof`, `next_offset`, `encoding`, and `data`. Raises JSON-RPC cap to `max_response_bytes.max(524_288)` (`512 KiB`, with `384 KiB` UTF-8 JSON clamping and `base64` fallback).                                                                                 |
| `export_repro_fixture` | Yes                | Export a `keeppeek.camera-repro.v1` JSON fixture (`strip_credentials` default `true`, `anonymize_network` default `true`, `trim_media`: `"headers_and_minimal_failing_slice" \| "synthetic_payloads" \| "keep_raw_frames"`) with a `sharing_safety_report`.                                                                                                                                                                                                                                                                          |
| `list_captures`        | Yes                | List saved captures under `<config-dir>/camera-debug/<capture-id>/` with byte sizes, filenames, and `created_at_unix_secs` timestamps (prunes 24-hour TTL entries).                                                                                                                                                                                                                                                                                                                                                                  |
| `delete_capture`       | No                 | Delete one `capture_id` or all saved captures (`delete_all: true`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |

## Deep camera protocol debugging and offline replay

Remote HTTPS servers and local servers use the exact same workflow:

1. **Stream live traces over SSE (optional):** Run `keeppeek mcp --server <URL> logs --follow --camera <id> --filter "info,keeppeek=debug,retina=debug,reo_proto=debug,onvif=debug"` to observe real-time span-correlated events (`camera_id`, `stream`) and auto-restore the filter on exit.
2. **Capture on the running server:** Run `camera_debugging` (`inspect_pipeline` → `capture` → `compare_transports`). KeepPeek writes bounded artifacts under `<config-dir>/camera-debug/<capture-id>/` (`capture.pcapng` with Ethernet/IP/TCP/UDP framing around decrypted payloads, raw `.h264`/`.h265` and audio elementary streams, `rtp_packets.bin` when raw RTP dump is enabled, `muxed.mp4`, `sdp.txt`, `protocol_transcript.json`, capture-correlated `traces.jsonl` up to `1 MiB`, and atomically written `capture.json`) with a 24-hour TTL and FIFO eviction at `max_debug_storage_bytes`.
3. **Pull artifacts and triage locally:** Download via `keeppeek mcp --server <URL> pull-capture <capture-id> --output ./debug-out` (with automatic SHA-256 verification; pure-MCP agents without CLI access can loop `camera_debugging` `action: "read_artifact"` chunks). Inspect `capture.pcapng` with `tshark` (`-Y "rtsp || rtp || http || xml"`, `-z follow,tcp,ascii,0`, `-T fields -e rtp.seq -e rtp.timestamp -e h264.nal_unit_type`), `ffprobe -show_packets -show_frames muxed.mp4`, `ffmpeg -v error -i video.h264 -f null -`, and `traces.jsonl`.

| Filter tier | Directive                                                                                                                                                                                                                           | Scope                                                                                                        |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------ |
| `INFO`      | `info,keeppeek=info`                                                                                                                                                                                                                | Sparse connect/disconnect, negotiated stream summary, failover, warnings/errors.                             |
| `DEBUG`     | `info,keeppeek=debug,retina=debug,reo_proto=debug,onvif=debug`                                                                                                                                                                      | Resolves ~75% of issues (auth retries, capability/profile selection, SDP, SPS/PPS/VPS, RTP gaps, A/V drift). |
| `TRACE`     | `retina=trace,reo_proto=trace,onvif=trace,keeppeek::rtsp=trace,keeppeek::reolink=trace,keeppeek::isapi=trace,keeppeek::cameras=trace,keeppeek::camera_events=trace,keeppeek::media_time=trace,keeppeek::storage::medium_term=trace` | Resolves 100% of protocol/depacketizer/muxer issues (RTSP/RTCP, FU-A/STAP-A, Baichuan headers, ISAPI, SOAP). |

4. **Export a sanitized fixture and reproduce offline:** Call `camera_debugging` (`action: "export_repro_fixture"`, `strip_credentials: true`, `anonymize_network: true`) and verify `sharing_safety_report.safe_to_share_publicly` is `true` (RFC 5737 `192.0.2.x` addresses and stripped credentials). Reproduce deterministically using `ReplayCameraServer` in `crates/test-camera/src/replay.rs` (`keeppeek.camera-repro.v1`) or interactively via `keeppeek-camera replay --fixture <PATH> [--bind 127.0.0.1:0] [--once | --loop]`.
5. **Clean up and re-lock:** Delete server captures with `camera_debugging` (`action: "delete_capture"`), reset `set_logging_filter` if changed manually, stop KeepPeek, set `allow_camera_debugging = false` in `config.toml`, restart KeepPeek, and optionally call `disable_mcp_access` (`{"confirm": true}`) to disable `/mcp` live.

## Fast local development and agentic MCP loop

Because `POST /mcp` is stateless, AI agents testing local KeepPeek changes can stay connected across live supervised binary swaps without restarting the agent or editing MCP client config:

1. Start the supervised host once with local channel opt-in and a short probation window:

   ```sh
   # Standalone CLI supervisor
   keeppeek-supervisor run --root <dev-supervisor-root> --config <path/to/config.toml> --allow-local --probation-ms 500
   # Windows service (pass --allow-local via Windows SCM binPath arguments; see docs/windows-service.md):
   sc.exe config KeepPeekService binPath= "\"C:\path\to\keeppeek-service.exe\" --allow-local"
   # Or KeepPeek Desktop dev host:
   keeppeek-desktop --manage-local-server --allow-local
   ```

2. Point the MCP client directly at Streamable HTTP (`http://127.0.0.1:8081/mcp`). On Windows, prefer Streamable HTTP (or a copied `keeppeek.exe` outside `target/`) over running `target/debug/keeppeek.exe mcp` directly so Cargo can relink `target/debug/keeppeek.exe` without a file lock.
3. After editing Rust code, rebuild and hot-swap the running child in one command (use `target/debug/keeppeek.exe` on Windows):

   ```sh
   cargo build --bin keeppeek
   keeppeek-supervisor update --root <dev-supervisor-root> --channel local --binary target/debug/keeppeek --apply --wait --json
   ```

4. Confirm the new child PID/executable via `get_server_health` (`system.process.pid` and `system.process.executable`) or `keeppeek-supervisor status --root <dev-supervisor-root> --json`. If the new binary crashes or fails probation, the supervisor automatically rolls back to the previous working slot: `keeppeek-supervisor update --apply --wait` exits non-zero with a rollback error, and `keeppeek-supervisor status --root <dev-supervisor-root> --json` reports `live.core.last_control_rolled_back: true`.
