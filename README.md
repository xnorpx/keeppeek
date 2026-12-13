<div align="center">
	<img src="assets/readme_logo.jpeg" alt="KeepPeek logo" width="480">
</div>

> **Status:** KeepPeek is in Alpha qualification and is not yet production-ready.
> The active [Alpha gate](https://github.com/xnorpx/keeppeek/issues/145) tracks the remaining
> early-adopter, recovery, and feature-freeze evidence.

KeepPeek is a local-first network video recorder (NVR) and Media Gateway for IP cameras. Built in
Rust, it records camera-native H.264/H.265 streams directly to standard MP4 files on hardware you
control—with zero video transcoding, zero monthly subscriptions, and zero cloud lock-in.

## Watch KeepPeek in Action

[![KeepPeek — Own Your Cameras (Hero Movie)](book/src/images/screens/01-live-wall-dark.png)](https://xnorpx.github.io/keeppeek/)

**[Watch the interactive Hero Tour on GitHub Pages →](https://xnorpx.github.io/keeppeek/)**

Direct links:
[Hero Movie MP4 (`overview.desktop.keeppeek-tour.mp4`)](https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/overview.desktop.keeppeek-tour.mp4)
|
[English captions (VTT)](https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/overview.desktop.keeppeek-tour.vtt)
| [All narrated workflow walkthroughs](https://xnorpx.github.io/keeppeek/demo-videos.html)

## Quickstart (60 Seconds)

Run KeepPeek with Docker as non-root UID `65532` and open `http://localhost:8081`:

```sh
mkdir -p keeppeek-data && sudo chown 65532:65532 keeppeek-data
docker run --rm --name keeppeek -p 8081:8081 -v "$(pwd)/keeppeek-data:/config" ghcr.io/xnorpx/keeppeek:latest
# Open http://localhost:8081 → Cameras → Add camera → Free public demo cameras (zero hardware needed)
```

Prefer a native install? Download checksum-verified builds for Linux (`x86_64`, `aarch64`), macOS
Apple Silicon (`.dmg`), Windows Unified Installer & Service, and KeepPeek Desktop from
[GitHub Releases](https://github.com/xnorpx/keeppeek/releases). Running `keeppeek` in an
interactive terminal opens a read-only live health dashboard (`q` returns to plain logs while
recording continues); see the
[getting started guide](book/src/get-started.md#foreground-terminal-dashboard-tui) for startup
modes, native installs, and TUI controls.

| Capability             | Supported out of the box                                                                                                                 |
| ---------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| **Platforms**          | Linux (`x86_64`, `aarch64`), Docker (`amd64`, `arm64`), macOS Apple Silicon (`KeepPeek.app`), Windows Installer & Service, Desktop App   |
| **Cameras & ingest**   | Reolink (`reo-proto`), ONVIF/RTSP (Retina), Hikvision/Annke (ISAPI/SADP), Dahua/EmpireTech, TP-Link Tapo, Battery FTP/SMTP push ingest   |
| **Zero-hardware demo** | One-click **Free public demo cameras** in `/cameras/new` to light up a live WebRTC wall before connecting local hardware                 |
| **Recording & review** | Zero-re-encode fragmented MP4 storage, UTC day timelines, synchronized swimlanes, 8× digital zoom, SHA-256 exports, `/share` guest links |
| **Ecosystem & AI**     | Direct Home Assistant WebRTC Lovelace card, pure-Rust Apple HomeKit export, MQTT 5, Prometheus `/metrics`, MCP server, MIT-licensed API  |

## Explore KeepPeek

Every screenshot below is captured reproducibly from KeepPeek's UI with CC-BY-4.0 camera footage.
Select any caption to open its chapter in **The KeepPeek Book**.

|                                                                                                                                                                                                        |                                                                                                                                                                                                                |                                                                                                                                                                                                                    |
| :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------: | :------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------: | :----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------: |
|      ![Multi-camera live wall in dark theme](book/src/images/screens/01-live-wall-dark.png)<br>[**Live Wall (Dark)**](https://xnorpx.github.io/keeppeek/live-wall.html)<br>Multi-cam WebRTC wall       |      ![Multi-camera live wall in light theme](book/src/images/screens/02-live-wall-light.png)<br>[**Light Theme Wall**](https://xnorpx.github.io/keeppeek/live-wall.html)<br>Dark video surface contrast       |     ![Focused viewer with digital zoom](book/src/images/screens/03-viewer-digital-zoom.png)<br>[**Viewer & 8× Digital Zoom**](https://xnorpx.github.io/keeppeek/digital-zoom.html)<br>Browser-side pan & zoom      |
| ![Keep UTC timeline and coverage](book/src/images/screens/04-keep-timeline-export.png)<br>[**Keep UTC Timeline**](https://xnorpx.github.io/keeppeek/recording-and-evidence.html)<br>Gaps & SHA-256 MP4 | ![Events search and detail drawer](book/src/images/screens/05-events-detail-activity.png)<br>[**Events & Detail Drawer**](https://xnorpx.github.io/keeppeek/events-and-activity.html)<br>Bounding boxes & tags |  ![Add camera wizard with catalog](book/src/images/screens/06-camera-wizard-catalog.png)<br>[**Add Camera Wizard**](https://xnorpx.github.io/keeppeek/camera-controls.html)<br>Discovery & embedded CCTV catalog   |
|     ![Camera details and PTZ controls](book/src/images/screens/07-camera-controls-ptz.png)<br>[**PTZ & Talk**](https://xnorpx.github.io/keeppeek/camera-controls.html)<br>Presets, motion & audio      | ![System health and diagnosis](book/src/images/screens/08-system-health-diagnosis.png)<br>[**Fleet Health & Diagnosis**](https://xnorpx.github.io/keeppeek/camera-health.html)<br>Server-authoritative triage  | ![Home Assistant Lovelace card](book/src/images/screens/09-home-assistant-and-integrations.png)<br>[**Home Assistant Card**](https://xnorpx.github.io/keeppeek/home-assistant.html)<br>Direct WebRTC & live editor |

## Documentation, Examples & Public API

- **[The KeepPeek Book (GitHub Pages)](https://xnorpx.github.io/keeppeek/)** — Primary user &
  operator guide (installation, camera setup, live wall, Keep timelines, Home Assistant, HomeKit,
  MCP, backups, and full configuration reference). Also mirrored to the
  [KeepPeek Wiki](https://github.com/xnorpx/keeppeek/wiki); edit source Markdown under `book/src/`
  and `docs/` via pull request.
- **[Starter Configs, Deploy Templates & Examples](examples/README.md)** — Ready-to-run starter
  `config.toml` packs, Docker Compose, systemd, reverse proxies, Prometheus alerts, Home Assistant
  automations, MCP configs, and the reference Python YOLO external detector.
- **[Public Protocol & API (`api/`)](api/README.md)** — MIT-licensed HTTP, WebRTC, protobuf, and
  SDP contracts for building independent viewers, AI detectors, transcoders, and bridges.
- **Engineering guides:** [Evidence exports](docs/evidence-exports.md) ·
  [Recording integrity](docs/recording-integrity.md) ·
  [Backup and restore](docs/backup-and-restore.md) ·
  [Home Assistant card](docs/home-assistant.md)

## License

Copyright (C) 2026 Marcus Asteborg.

KeepPeek is licensed under the [GNU Affero General Public License version 3](LICENSE) only
(`AGPL-3.0-only`).

The KeepPeek server, first-party viewer, and other original KeepPeek code use this license. Public
API definitions and documentation under [`api/`](api/README.md), plus bindings generated solely
from them, are licensed under the [MIT License](api/LICENSE). Forked crates under
[`crates/`](crates/README.md) retain their original upstream licenses. Sample camera frames in
visual tests and screenshots derive from Intel's `intel-iot-devkit/sample-videos` under
[CC-BY-4.0](ui/visual-harness/assets/sample-frames/LICENSE-INTEL-CC-BY-4.0.txt). See the book's
[open-source and licensing chapter](https://xnorpx.github.io/keeppeek/open-source-and-licensing.html)
for details.
