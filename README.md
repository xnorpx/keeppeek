<div align="center">
	<img src="assets/readme_logo.jpeg" alt="KeepPeek — local-first NVR" width="640">
</div>

<div align="center">

[![Videos][videos-badge]][videos-url] [![Docs][docs-badge]][docs-url] [![Website][website-badge]][website-url] [![Discord][discord-badge]][discord-url]

</div>

<div align="center">
	<a href="https://xnorpx.github.io/keeppeek/">
		<img
			src="assets/readme_hero.jpg"
			alt="KeepPeek 9-camera live wall — click to watch the KeepPeek introduction video"
			width="100%"
		>
	</a>
	<br>
	<sub><em>Note: The camera feed images shown inside this UI rendering are AI-generated.</em></sub>
</div>

> **Status:** KeepPeek is pre-`1.0.0`, so the API and configuration can introduce breaking changes
> in minor releases.

KeepPeek is a local-first network video recorder (NVR) and Media Gateway for IP cameras. Written in
memory-safe Rust for low memory usage and reliable 24/7 operation, it streams live video over WebRTC
and records camera-native H.264/H.265 directly to standard MP4 files with zero video transcoding.

- **Low memory usage & safety:** Built in Rust for memory safety and predictable, low-memory
  operation without video transcoding overhead.
- **Camera motion & AI events, plus low-latency external AI:** Uses native motion and AI events
  directly from your cameras, and provides a low-latency stream and event interface for external AI
  services.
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
- **[Discord Community](https://discord.gg/sNxh3qJweK)** — Chat about setup, camera brands, MCP
  camera debugging, integrations, and development.
- **[Releases](https://github.com/xnorpx/keeppeek/releases)** — Prebuilt binaries and checksums.

## License

Copyright (C) 2026 Marcus Asteborg.

KeepPeek is licensed under the [GNU Affero General Public License version 3](LICENSE) only
(`AGPL-3.0-only`).

The KeepPeek server, first-party viewer, and other original KeepPeek code use this license. Public
API definitions and documentation under [`api/`](api/README.md), plus bindings generated solely from
them, use the [MIT License](api/LICENSE). The bundled agent skills
[`keeppeek-mcp`](.agents/skills/keeppeek-mcp/LICENSE) and
[`keeppeek-camera-debug`](.agents/skills/keeppeek-camera-debug/LICENSE) also use the MIT License so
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
