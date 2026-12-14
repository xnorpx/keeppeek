<div align="center">
	<img src="assets/readme_logo.jpeg" alt="KeepPeek logo" width="480">
</div>

<div align="center">
	<a href="https://xnorpx.github.io/keeppeek/">
		<img
			src="assets/readme_hero.jpg"
			alt="KeepPeek 9-camera live wall frontpage — click to watch the KeepPeek Hero Tour in the Book"
			width="100%"
		>
	</a>
	<br>
	<sub><em>Note: The camera feed images shown inside this UI rendering are AI-generated.</em></sub>
</div>

**[▶ Watch the KeepPeek Hero Tour in the Book](https://xnorpx.github.io/keeppeek/)**
·
[Direct MP4](https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/overview.desktop.keeppeek-tour.mp4)
·
[Captions (VTT)](https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/overview.desktop.keeppeek-tour.vtt)
· [All 25 walkthrough videos](https://xnorpx.github.io/keeppeek/demo-videos.html)

> **Status:** KeepPeek is pre-`1.0.0`, so the API and configuration can introduce breaking changes
> in minor releases.

KeepPeek is a local-first network video recorder (NVR) and Media Gateway for IP cameras. Written in
Rust, it streams live video over WebRTC and records camera-native H.264/H.265 directly to standard
MP4 files with zero video transcoding.

- **Unlimited cameras:** Add as many cameras as your hardware and disk support — no per-camera fees,
  no artificial limits, no subscriptions.
- **You own it all:** Footage, metadata, and configuration stay on your own machine in standard MP4
  files, SQLite, and `config.toml` / `secrets.toml` — zero cloud lock-in.
- **Open API for your own services:** The public protocol under [`api/`](api/README.md) is
  MIT-licensed, so anyone can build supplemental services — AI detectors, custom analytics, PTZ
  controllers, viewers, or automation bridges — under any license they choose.

## Documentation & Resources

- **[The KeepPeek Book](https://xnorpx.github.io/keeppeek/)** — Installation (Linux, Docker, macOS,
  Windows), browser H.265 setup, 60-second public demo tryout, live wall, Keep timelines, Apple HomeKit (HAP),
  Home Assistant, MCP agent setup, external AI, and full configuration reference.
- **[KeepPeek Wiki](https://github.com/xnorpx/keeppeek/wiki)** — Mirrored book and engineering
  guides.
- **[Examples & Starter Configs](examples/README.md)** — Ready-to-run `config.toml` packs, Docker
  Compose, `systemd`, reverse proxies, integrations, and the reference Python AI detector.
- **[Public API (`api/`)](api/README.md)** — MIT-licensed WebRTC, protobuf, and HTTP contracts.
- **[Releases](https://github.com/xnorpx/keeppeek/releases)** — Prebuilt binaries and checksums.

## License

Copyright (C) 2026 Marcus Asteborg.

KeepPeek is licensed under the [GNU Affero General Public License version 3](LICENSE) only
(`AGPL-3.0-only`).

The KeepPeek server, first-party viewer, and other original KeepPeek code use this license. Public
API definitions and documentation under [`api/`](api/README.md), plus bindings generated solely from
them, are licensed under the [MIT License](api/LICENSE). Forked crates under
[`crates/`](crates/README.md) retain their original upstream licenses. See the
[licensing chapter](https://xnorpx.github.io/keeppeek/open-source-and-licensing.html) for full
details.
