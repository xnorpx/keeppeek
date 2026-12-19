<div align="center">
	<img src="assets/readme_logo.jpeg" alt="KeepPeek logo" width="480">
</div>

<div align="center">
	<a href="https://github.com/xnorpx/keeppeek/actions/workflows/ci.yml">
		<img
			src="https://img.shields.io/github/actions/workflow/status/xnorpx/keeppeek/ci.yml?branch=main&style=for-the-badge&logo=githubactions&logoColor=white&label=CI"
			alt="CI status"
		>
	</a>
	<a href="https://keeppeek.app">
		<img
			src="https://img.shields.io/badge/Website-keeppeek.app-B45309?style=for-the-badge"
			alt="KeepPeek website"
		>
	</a>
	<a href="https://xnorpx.github.io/keeppeek/">
		<img
			src="https://img.shields.io/badge/Docs-KeepPeek_Book-0F766E?style=for-the-badge&logo=mdbook&logoColor=white"
			alt="The KeepPeek Book documentation"
		>
	</a>
	<a href="https://discord.gg/sNxh3qJweK">
		<img
			src="https://img.shields.io/badge/Discord-Join_Server-5865F2?style=for-the-badge&logo=discord&logoColor=white"
			alt="Join the KeepPeek Discord"
		>
	</a>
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

**[▶ Watch the introduction video](https://xnorpx.github.io/keeppeek/)** · [More walkthrough videos](https://xnorpx.github.io/keeppeek/demo-videos.html) · [Homepage](https://keeppeek.app) · [Join Discord](https://discord.gg/sNxh3qJweK)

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

- **[KeepPeek Homepage](https://keeppeek.app)** — Project overview and links.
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
