<div align="center">
	<img src="assets/readme_logo.jpeg" alt="KeepPeek — local-first NVR" width="640">
	<p>
		<strong>Local-first Rust NVR and WebRTC media gateway for IP cameras.</strong><br>
		Custom Reolink protocol. Built-in Apple HomeKit on any OS. Built-in MCP server for easy setup.
	</p>
</div>

<div align="center">

[![Videos][videos-badge]][videos-url] [![Docs][docs-badge]][docs-url] [![Website][website-badge]][website-url] [![Discord][discord-badge]][discord-url]

</div>

<div align="center">
	<a href="https://xnorpx.github.io/keeppeek/">
		<img src="assets/readme_hero.jpg" alt="KeepPeek 9-camera live wall" width="100%">
	</a>
	<br>
	<sub><em>Note: Camera feed images in this UI rendering are AI-generated.</em></sub>
</div>

> **Status:** KeepPeek is pre-`1.0.0`, so the API and configuration can introduce breaking changes
> in minor releases. See [Release readiness and known limitations](https://xnorpx.github.io/keeppeek/release-readiness.html) before relying on a build.

KeepPeek records camera-native H.264 and H.265 video directly to standard fragmented MP4 files with
zero video transcoding. It streams live and recorded video straight to your browser over WebRTC with
no viewer app to install. It runs natively on Linux, macOS, and Windows with unlimited cameras and
zero cloud lock-in.

## Try KeepPeek in 60 seconds (no cameras required)

Start KeepPeek in Docker and load two built-in free public H.264 demo cameras before connecting
your own hardware.

```sh
mkdir -p keeppeek-data
sudo chown 65532:65532 keeppeek-data
docker run --rm --name keeppeek -p 8081:8081 \
  -v "$(pwd)/keeppeek-data:/config" \
  ghcr.io/xnorpx/keeppeek:latest
```

1. Open `http://localhost:8081` and complete `/setup`.
2. Open **Cameras → Add camera** (`/cameras/new`) and select **Add 2 free demo cameras**.
3. Open **Dashboard** (`/`) to watch the live multi-camera WebRTC wall.

Prefer a native package? Download signed Windows (`x86_64`, `aarch64`) installers, Apple Silicon
macOS `.dmg` builds, or Linux (`x86_64`, `aarch64`) archives from [Releases](https://github.com/xnorpx/keeppeek/releases).

## Easy camera setup with built-in MCP

Setting up IP cameras usually means hunting for RTSP URLs, ONVIF profiles, substreams, and YAML
syntax. KeepPeek ships a built-in, human-gated **MCP server** (`keeppeek mcp` and opt-in
`POST /mcp`) with bundled MIT-licensed agent skills. Connect **Claude, Codex, Cursor, or Gemini** to
handle setup for you.

```sh
keeppeek mcp skill --output ./skills/keeppeek-mcp
```

- **Guided discovery and verification:** Your agent finds cameras on your LAN, tests streams and
  keyframes, configures storage and integrations, and inspects live health.
- **No passwords in LLM chat:** KeepPeek collects credentials out-of-band through a single-use
  loopback page (`/mcp/secret-entry`) or `keeppeek secret` and stores `{secret:KEY}` references.
- **Human-approved diffs only:** Every write stages a redacted plan (`plan_configuration_change`)
  for your review before anything applies. MCP network access and writes default to off.

See [MCP server and LLM configuration](https://xnorpx.github.io/keeppeek/mcp.html) or install the
multi-client skill pack from [`xnorpx/keeppeek-agent-plugin`](https://github.com/xnorpx/keeppeek-agent-plugin).

## Custom native Reolink protocol (`reo-proto`)

Many NVRs rely on Reolink's RTSP or ONVIF endpoints, which often drop frames or miss camera
features. KeepPeek implements Reolink's binary **Baichuan** protocol in pure Rust
([`crates/reo-proto`](crates/reo-proto/README.md)) over both TCP (port `9000`) and UDP.

- **Complete frames instead of RTP fragmentation:** Baichuan delivers self-contained video and audio
  frames directly from the camera.
- **Native Reolink AI events:** Ingest `person`, `vehicle`, `animal`, `package`, `doorbell_press`,
  and optional `motion` alarms without running a separate AI server.
- **PTZ and browser Talk:** Control supported PTZ cameras and use two-way browser **Talk** on
  verified Reolink speakers.
- **Battery and solar cameras:** Capture clips and snapshots from sleeping battery cameras through
  local FTP and SMTP push ingest with `sleep_when_idle`.

## Built-in Apple HomeKit export on any OS

Export selected cameras directly to **Apple Home** with no separate bridge container, no Mac, and
no FFmpeg. KeepPeek ships a pure-Rust HomeKit Accessory Protocol stack
([`crates/hap-video`](crates/hap-video/)) with SRTP and in-process Opus audio transcoding.

- **Runs on Linux, Docker, macOS, and Windows:** Linux, Docker (`--network host`), and Windows use a
  built-in multi-NIC mDNS responder with no Avahi or Bonjour install. macOS registers natively with
  `mDNSResponder`.
- **Zero video transcoding:** KeepPeek forwards H.264 frames directly from its existing camera
  ingest without opening a second camera session.
- **Scan and pair in seconds:** Opt in cameras under **Settings → Integrations → Apple HomeKit**.
  Reveal the 60-second QR code or 8-digit PIN, then scan it in Apple Home. Remote viewing works
  through your Apple Home Hub with zero third-party cloud relay.

See [Apple HomeKit camera export](https://xnorpx.github.io/keeppeek/homekit.html) for setup and
codec details.

## Why KeepPeek

- **Zero video transcoding, standard MP4 files:** KeepPeek writes camera-native H.264 and H.265
  directly to fragmented ISO MP4 segments. Play recordings directly in VLC or `ffprobe` without
  KeepPeek installed.
- **Browser-only live wall over WebRTC:** KeepPeek embeds its Svelte 5 web UI and streams live and
  recorded video straight to your browser. Any browser plays H.264 directly. For H.265 over WebRTC,
  use Google Chrome with hardware HEVC decode enabled ([browser setup](https://xnorpx.github.io/keeppeek/get-started.html#browser-requirements-and-h265-hevc-playback)).
- **Direct Home Assistant card and MQTT 5:** Install `custom:keeppeek-card` via HACS so your browser
  connects directly to KeepPeek over WebRTC. It needs no media proxy or backend integration. Forward
  normalized event metadata over MQTT 5.
- **Decoupled AI with zero recording impact:** Use camera-native motion and AI events directly. Run
  free, inference-only Linux Docker GPU object detection (no viewer, web GUI) with
  **[KeepPeek+](https://github.com/xnorpx/keeppeek-plus)** on supported NVIDIA, Intel, and AMD GPUs.
  KeepPeek+ on other platforms requires a subscription and includes a native GUI, viewer, and inference built in.
  You can also attach external detectors (Python, CodeProject.AI, Blue Onyx, or custom services)
  over the MIT-licensed WebRTC and protobuf API ([`api/`](api/README.md)). Stopping a detector drops
  zero recorded frames.
- **Unlimited cameras, zero lock-in:** Add as many cameras as your hardware and disk support. Keep
  footage in standard MP4 files, metadata in SQLite, and settings in `config.toml` and
  `secrets.toml`.
- **Built-in TUI and Prometheus telemetry:** Monitor camera, stream, and storage health in the web
  UI, foreground terminal dashboard (`--tui auto`), or Prometheus `GET /metrics`.

## At a glance

| Area                   | Typical cloud or legacy NVR                       | KeepPeek                                                                                                                                                                                                            |
| ---------------------- | ------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Camera setup**       | Manual RTSP URL hunting and YAML edits            | Guided wizard, 60s demo cameras, and built-in MCP server (no secrets in chat)                                                                                                                                       |
| **Reolink cameras**    | RTSP/ONVIF workarounds and missing AI alarms      | Custom Rust Baichuan protocol (TCP/UDP), native AI events, PTZ, and browser Talk                                                                                                                                    |
| **Apple HomeKit**      | Separate bridge container, FFmpeg, or cloud relay | Built-in pure-Rust HAP, mDNS, SRTP, and Opus on Linux, Docker, macOS, and Windows                                                                                                                                   |
| **Home Assistant**     | Proxied streams through the hub                   | Direct browser-to-KeepPeek WebRTC card (`custom:keeppeek-card`) via HACS                                                                                                                                            |
| **Recording format**   | Proprietary container or CPU re-encoding          | Camera-native H.264/H.265 in standard fragmented MP4                                                                                                                                                                |
| **Viewer client**      | Dedicated desktop app or vendor portal            | Embedded Svelte 5 web UI in your browser                                                                                                                                                                            |
| **Object detection**   | Forced bundled models or paid cloud tiers         | Camera-native AI events, free inference-only Linux Docker ([KeepPeek+](https://github.com/xnorpx/keeppeek-plus)), subscription native GUI viewer + inference on other platforms, or custom external AI over MIT API |
| **Limits and pricing** | Per-camera fees or subscriptions                  | Unlimited cameras, `AGPL-3.0-only` server, `MIT` public API                                                                                                                                                         |

## Supported camera protocols

KeepPeek connects mixed-vendor camera fleets without vendor SDK binaries or cloud accounts:

- **Reolink:** Custom `reo-proto` Baichuan over TCP or UDP, native AI events, PTZ, verified-speaker
  browser **Talk**, and local FTP/SMTP push ingest for battery and solar cameras.
- **TP-Link Tapo:** Local RTSP/ONVIF plus pure-Rust `crates/tapo` support for HTTPS, KLAP, TCP
  `8800`, and H100/H200 hubs without cloud credentials.
- **Dahua / EmpireTech:** ONVIF/RTSP media plus a pure-Rust HTTP CGI adapter for capabilities,
  events, PTZ, and talkback.
- **Hikvision / Annke:** SADP discovery, ONVIF/RTSP media, and a pure-Rust ISAPI event worker.
- **Generic ONVIF / RTSP:** Standards-based ingest through Retina, manual RTSP URLs, and an embedded
  CCTV Camera Database (`v2.8.0`).

## Documentation & Resources

- **[The KeepPeek Book](https://xnorpx.github.io/keeppeek/)** — Installation, browser H.265 setup,
  60-second demo tryout, live walls, Keep timelines, HomeKit, Home Assistant, MCP setup, and full
  configuration reference.
- **[Demo Videos](https://xnorpx.github.io/keeppeek/demo-videos.html)** — Narrated walkthroughs of
  the live wall, public demo wizard, HomeKit export, Home Assistant card, external Python AI, and
  MCP setup.
- **[KeepPeek Wiki](https://github.com/xnorpx/keeppeek/wiki)** — Mirrored book and engineering
  guides.
- **[Examples & Starter Configs](examples/README.md)** — Ready-to-run `config.toml` packs, Docker
  Compose, `systemd`, reverse proxies, integrations, and the reference Python AI detector.
- **[Public API (`api/`)](api/README.md)** — MIT-licensed WebRTC, protobuf, and HTTP contracts.
- **[Performance Benchmarks](docs/performance.md)** — Workload measurements and reproducible
  benchmark commands.
- **[Discord Community](https://discord.gg/sNxh3qJweK)** — Chat about setup, camera brands, MCP
  camera debugging, integrations, and development.
- **[KeepPeek+ (Free Linux GPU Inference)](https://github.com/xnorpx/keeppeek-plus)** — Free,
  inference-only Linux Docker containers (`ghcr.io/xnorpx/keeppeek-plus`, web GUI, no viewer) for
  NVIDIA, Intel, and AMD GPUs. Includes the [hardware compatibility matrix](https://xnorpx.github.io/keeppeek-plus/hardware-support.html),
  [KeepPeek+ Book](https://xnorpx.github.io/keeppeek-plus/), and issue tracker. Other platforms
  require a subscription and include a native GUI, viewer, and inference built in.
- **[Releases](https://github.com/xnorpx/keeppeek/releases)** — Prebuilt binaries and checksums.

## License

Copyright (C) 2026 Marcus Asteborg.

KeepPeek uses the [GNU Affero General Public License version 3](LICENSE) only (`AGPL-3.0-only`).

The KeepPeek server, first-party viewer, and other original KeepPeek code use this license. Public
API definitions and documentation under [`api/`](api/README.md), plus bindings generated solely from
them, use the [MIT License](api/LICENSE). The bundled agent skills
[`keeppeek-mcp`](.agents/skills/keeppeek-mcp/LICENSE),
[`keeppeek-camera-debug`](.agents/skills/keeppeek-camera-debug/LICENSE), and
[`keeppeek-camera-share`](.agents/skills/keeppeek-camera-share/LICENSE) also use the MIT License so
multi-client plugins can distribute them directly. Forked crates under [`crates/`](crates/README.md)
retain their original upstream licenses. See the
[licensing chapter](https://xnorpx.github.io/keeppeek/open-source-and-licensing.html) for full
details.

[videos-badge]: https://img.shields.io/badge/%E2%96%B6_Videos-BE4B12?style=flat-square
[videos-url]: https://xnorpx.github.io/keeppeek/demo-videos.html
[docs-badge]: https://img.shields.io/badge/Docs-1E8A58?style=flat-square&logo=mdbook&logoColor=white
[docs-url]: https://xnorpx.github.io/keeppeek/
[website-badge]: https://img.shields.io/badge/keeppeek.app-3C424E?style=flat-square
[website-url]: https://keeppeek.app
[discord-badge]: https://img.shields.io/badge/Discord-5865F2?style=flat-square&logo=discord&logoColor=white
[discord-url]: https://discord.gg/sNxh3qJweK
