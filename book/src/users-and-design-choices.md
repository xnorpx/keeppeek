# Users and design choices

KeepPeek is a local-first network video recorder and WebRTC media gateway with a narrow core. It ingests camera media, writes standard MP4 recordings, serves live and recorded streams, and exposes a stable boundary for camera-native or external events.

Inference frameworks, models, accelerators, and licenses change faster than a recorder should. KeepPeek therefore exposes an open protocol instead of forcing one AI stack into every deployment. See [Feature guide and navigation](./feature-guide.md) for screen availability, [How KeepPeek works](./how-it-works.md) for runtime behavior, and [Release readiness and known limitations](./release-readiness.md) for pre-`1.0.0` boundaries.

## Target users

| User                                        | Starting point                                                             | Primary priority                                 | KeepPeek's role                                                             |
| ------------------------------------------- | -------------------------------------------------------------------------- | ------------------------------------------------ | --------------------------------------------------------------------------- |
| **Software Consumer**                       | [Common cameras](#cameras-brands-and-protocols) and a home monitoring goal | Sensible defaults and dependable playback        | Complete first-party recording, live wall, and review experience            |
| **Small Business Security**                 | Shop, office, workshop, or yard with domain-specific risks                 | Relevant alerts and portable evidence            | Stable recorder core plus open boundary for tailored inference              |
| **Open Source Enthusiast**                  | Existing self-hosted tools and reusable components                         | Inspectability and replaceable parts             | Composable open core (AGPL server, MIT API) without vendor lock-in          |
| **Home Automation Enthusiast**              | Home Assistant, MQTT, HAP, and household automations                       | Local orchestration and stable device identities | Camera and event source without proxying video through the hub              |
| **Residential Sysadmin**                    | Home server, NAS, container host, or monitoring stack                      | Predictable operations and clear diagnostics     | Native service with reason codes, bounded logs, and `/metrics`              |
| **Residential Power Optimization Engineer** | Mixed cameras and compute hosts with power/heat limits                     | Deliberate workload placement and efficiency     | Low-overhead media plane that feeds whichever host should decode or analyze |

### Software Consumer

> _I just want it to work._

![A relaxed capybara using a simple KeepPeek live and recording interface.](./images/users/software-consumer.svg)

- **Workflow:** Install KeepPeek and run guided camera setup with safe defaults. Watch live or recorded video in the Svelte web UI and act on clear diagnoses rather than raw protocol errors.
- **Product implication:** Optional subsystems stay out of the way until needed. Core recording works without a cloud account, AI subscription, or accelerator setup. Start with [Get started](./get-started.md), then verify [camera health](./camera-health.md) and [recording coverage](./recording-and-evidence.md).

### Small Business Security

> _Custom detection for the way the business actually works._

![A fox monitoring a small business with a tailored security event dashboard.](./images/users/small-business-security.svg)

- **Workflow:** Run KeepPeek for local recording and portable MP4 evidence. Attach an external inference service tuned to business-specific objects, zones, and schedules over WebRTC. Route those events into timelines, notifications, MQTT, or webhooks.
- **Product implication:** Custom logic lives in an external protocol plugin instead of a private recorder fork. KeepPeek keeps camera credentials and storage ownership, while recording stays independent of model changes. Contact KeepPeek to discuss a tailored deployment or custom inference integration.

### Open Source Enthusiast

> _Because someone else already wrote it._

![A crow assembling KeepPeek from reusable open protocol and software components.](./images/users/open-source-enthusiast.svg)

- **Workflow:** Deploy KeepPeek alongside existing self-hosted software and inspect the wire contract and generated bindings. Attach or swap independent detectors, transcoders, forwarders, or viewers.
- **Product implication:** The [licensing model](./open-source-and-licensing.md#licensing-model) (AGPL server, MIT API and skills) protects server improvements while letting external clients, plugins, and services pick their own licenses.

### Home Automation Enthusiast

> _Because the porch light should have opinions._

![A gecko connecting camera events to lights, MQTT, Home Assistant, and HAP.](./images/users/home-automation-enthusiast.svg)

- **Workflow:** Embed direct WebRTC views in Home Assistant and trigger automations from normalized MQTT events or webhooks. Optionally expose cameras to Apple Home via local HomeKit (HAP) export, and monitor health with Prometheus.
- **Product implication:** KeepPeek maintains stable source IDs, normalized event semantics, direct browser media, and explicit integration boundaries without replacing an automation hub.

### Residential Sysadmin

> _Unnecessarily professional._

![An owl monitoring a home server and KeepPeek health dashboard.](./images/users/residential-sysadmin.svg)

- **Workflow:** Run one native service or container and verify every camera before trusting it. Monitor server, storage, stream, and WebRTC health evidence plus bounded logs to separate transport failures from storage issues.
- **Product implication:** KeepPeek exposes stable health reason codes, structured logs, Prometheus metrics, and verified configuration and backup workflows in one predictable Rust binary.

### Residential Power Optimization Engineer

> _Every watt has a job._

![A beaver balancing camera recording, edge compute, and household power usage.](./images/users/residential-power-optimization-engineer.svg)

- **Workflow:** Place KeepPeek near cameras and disks and record camera-native encoded streams without local inference overhead. Subscribe to WebRTC media from whichever GPU box, desktop, or edge device should decode or analyze it.
- **Product implication:** The core stays observable and lightweight. Its media boundary never assumes decoding or inference runs on the recording host.

## Cameras, brands, and protocols

Mixed-vendor fleets are normal in homes and small businesses. KeepPeek defines compatibility through verified protocols and media, never by a brand logo alone. A discovered device is a candidate, not proof that authentication, streaming, controls, or events work.

### Brand integration paths

| Camera family                               | Integration path                                                                                                                                                                  | Current meaning                                                                                                                                                                                                                                                                  |
| ------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Reolink**                                 | Dedicated `reo-proto` backend for Baichuan over TCP or UDP, with ONVIF and RTSP fallbacks                                                                                         | First-class discovery, authentication, main/sub media, supported controls (including verified-speaker **Talk**), and native camera events.                                                                                                                                       |
| **Dahua and compatible OEM/rebrand models** | ONVIF discovery and profiles, Retina RTSP media, and a plain-Rust Dahua HTTP CGI adapter for capabilities, controls, talkback, and events                                         | Supports Dahua-family cameras (including verified EmpireTech models) with H.264/H.265/AAC/G.711 media, CGI events, PTZ, and capability-gated talkback. Verify each OEM model and firmware. See [Dahua HTTP CGI](https://github.com/xnorpx/keeppeek/blob/main/docs/dahua-cgi.md). |
| **TP-Link Tapo**                            | Plain-Rust `crates/tapo` (HTTPS `443`, KLAP v1/v2 `80`, TCP `8800` media/talkback/`sdvod`, H100/H200 hubs, `stream6`/`stream7`, TLS pinning), ONVIF `2020`, and Retina RTSP `554` | First-class local support for wired RTSP models (C121, C225, C200) without cloud credentials, optional `[cameras.<id>.tapo]`, `tapo-8800` battery/hub streams, and talkback. See [TP-Link Tapo](https://github.com/xnorpx/keeppeek/blob/main/docs/tapo.md).                      |
| **Hikvision / Annke**                       | SADP discovery, ONVIF/RTSP media, and a plain-Rust ISAPI event worker                                                                                                             | Native event support depends on model, firmware, channel mapping, and enabled device rules. See [Hikvision ISAPI](https://github.com/xnorpx/keeppeek/blob/main/docs/hikvision-isapi.md).                                                                                         |
| **Other ONVIF cameras**                     | ONVIF discovery and device/profile queries, then RTSP media                                                                                                                       | Support depends on the camera's standards behavior. Verify each model individually.                                                                                                                                                                                              |
| **Generic or unknown cameras**              | Explicit main and/or sub RTSP URLs                                                                                                                                                | Recording works without a recognized brand. Discovery, controls, metadata, and native events may be unavailable.                                                                                                                                                                 |

### Pragmatic support tiers

KeepPeek targets deep support for a well-known set of protocols rather than claiming universal compatibility with every cloud-only or non-standard camera. Maintainers add new vendor support from measured evidence and maintainable protocol paths, not one-off hacks:

1. **Supported vendor and model:** Documented firmware and config pass discovery or manual setup, authentication, main/sub streaming, keyframe detection, finalized MP4 recording, and independent playback verification.
2. **Protocol-compatible camera:** Exposes usable ONVIF/RTSP behavior, but the exact model has no maintained compatibility claim yet.
3. **Manual RTSP camera:** Records a verified explicit stream URL even without discovery, controls, metadata, or native events.

### Protocol responsibilities and media policy

| Responsibility                  | Protocol or component                                                                                                                   | Role in KeepPeek                                                                             |
| ------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------- |
| **Discovery**                   | ONVIF WS-Discovery, Reolink discovery, Hikvision SADP, bounded local port probes                                                        | Find candidate devices and collect safe identity hints                                       |
| **Device queries and control**  | ONVIF SOAP plus supported Reolink HTTP/Baichuan, Hikvision ISAPI, Dahua HTTP CGI, and Tapo HTTPS/KLAP/8800 commands                     | Read device info, profiles, capabilities, imaging state, PTZ, and supported speaker talkback |
| **Generic media ingest**        | RTSP/RTP through Retina (TCP or UDP)                                                                                                    | Receive standards-based media, including explicit main/sub URLs                              |
| **Reolink / Tapo media ingest** | Baichuan through `reo-proto` (TCP or UDP) and Tapo TCP `8800` (`tapo-8800`)                                                             | Receive complete Reolink or non-RTSP Tapo battery/hub video and audio frames without RTSP    |
| **Native camera events**        | Reolink Baichuan, Hikvision/Annke ISAPI, Dahua HTTP CGI, Tapo (`searchDetectionList` / UDP `20005`), ONVIF PullPoint, and RTSP metadata | Normalize camera alarms into stored and live events using explicit event evidence            |
| **Viewer and service delivery** | WebRTC (RTP/UDP + SCTP data channels)                                                                                                   | Deliver live and recorded media, protobuf control, and events without camera credentials     |

KeepPeek accepts H.264 and H.265 video plus AAC, G.711 A-law, G.711 mu-law, and ADPCM audio. It records camera-native main and sub streams without re-encoding. Automatic backend selection picks `reo-proto` for Reolink and Retina otherwise. TCP is the default, UDP works when verified, and explicit RTSP URLs override ONVIF-discovered URLs. Camera setup verifies credentials, keyframes, finalized MP4 output, and independent decode before recommending a live config.

## Key design choices

### Keep inference outside the server

KeepPeek does not bundle object detection, face recognition, license-plate recognition, or model management. Each deployment picks one of three independent modes:

- **Recording only:** No analytics.
- **Camera-native analytics:** Device alarms stored alongside media.
- **External analytics:** A separate service subscribes over WebRTC and publishes normalized events.

The repository's [Python object-detection example](https://github.com/xnorpx/keeppeek/tree/main/examples/object_detection_service) demonstrates the external path with `aiortc` and a host-installed FFmpeg binary as a CI reference, not a supported detector product.

KeepPeek forwards **encoded streams rather than per-frame inference JPEGs**:

```text
Snapshot polling (rejected):  camera -> KeepPeek decode -> JPEG encode -> HTTP upload -> detector decode -> model
KeepPeek media gateway:       camera -> KeepPeek encoded forwarding -> detector decode & sample -> model
```

Skipping snapshot polling removes video decoding, pixel conversion, JPEG allocation, and extra decode/encode hops from the core recorder. External detectors keep one hardware-appropriate decoder beside the model, choose their own sampling rate, and drop stale frames. JPEG remains strictly post-inference evidence attached to a durable event.

### Keep recording and media routing at the center

KeepPeek owns slow-changing, durable responsibilities: ingest, MP4 recording, stable source identities, timelines, health evidence, authorization, and event enforcement. External inference and transcoding services consume media through the gateway instead of opening camera sessions or reading SQLite and recording directories directly. Recording continues even when optional services stall or go offline.

### Use WebRTC as the client and service gateway

```mermaid
flowchart LR
  C1[Supported camera] -->|Encoded stream| K[KeepPeek<br/>Record, route, validate]
  C2[Supported camera] -->|Encoded stream| K
  K -->|MP4| S[(Recording storage)]
  K -->|WebRTC media| B[Browser or viewer]
  K -->|WebRTC media| I[Inference service]
  I -->|Events| K
  K -->|Normalized events| A[Home automation]
```

WebRTC is the downstream gateway protocol, not a camera requirement. Browsers support WebRTC natively, and major service languages offer interoperable libraries: Rust ([str0m](https://github.com/algesten/str0m), used by KeepPeek), Python ([aiortc](https://github.com/aiortc/aiortc)), C++ ([libwebrtc](https://webrtc.googlesource.com/src/)), and Node/TypeScript ([werift](https://github.com/shinyoshiaki/werift-webrtc)). Clients and detectors pick their own stack and host (server, GPU box, or edge device) without receiving camera credentials. Inside one session, **RTP over UDP** carries low-latency media while **SCTP data channels** carry ordered protobuf control and binary payloads.

### Fit into home automation instead of replacing it

| Integration        | Connection boundary                                                                     | Status and role                                                                                                                              |
| ------------------ | --------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------- |
| **Home Assistant** | Lovelace card connects the browser directly to KeepPeek over WebRTC                     | **Shipped card** for live cameras without proxying video through Home Assistant. Optional entity integration stays separate.                 |
| **MQTT**           | Built-in metadata-only MQTT 5 event forwarder configured in **Settings → Integrations** | **Shipped.** Publishes normalized JSON event metadata and attachment descriptors (never image bytes) to an existing broker without decoding. |
| **Prometheus**     | Monitoring stack scrapes `GET /metrics`                                                 | **Shipped.** Exposes server, storage, camera, stream, recording, and WebRTC telemetry.                                                       |
| **HomeKit (HAP)**  | Built-in opt-in local HAP IP camera accessories in **Settings → Integrations**          | **Shipped.** Uses pure-Rust `crates/hap-video` and zero-FFmpeg audio (`aac-lc`, `g711`, `opus-rs`, `rubato`) with no cloud relay.            |

### Store recordings as standard MP4

Recordings use fragmented ISO MP4 (`.mp4.active` while recording, finalized to `.mp4` without remuxing). Initialization metadata followed by keyframe-aligned fragments allows safe flushing, exact byte-range timeline seeks, and direct playback in VLC, FFmpeg, and `ffprobe` without KeepPeek installed. The SQLite catalog indexes metadata and fragments for fast lookup while encoded footage stays in ordinary disk files. MP4 is a container, not a codec: playing an H.265 `.mp4` still needs an H.265-capable player.

### Keep video transcoding out of core: use pure-Rust audio transcoding only where needed

KeepPeek never bundles FFmpeg or video encoders/decoders in its live-streaming or recording paths:

- **Video (passthrough only):** KeepPeek parses H.264/H.265 framing, decoder metadata, and keyframes without decoding or re-encoding video. Excluding video codec packs avoids patent issues, large native C attack surfaces, and unnecessary CPU and memory overhead. The Svelte UI queries browser codec support and picks a compatible stream. For H.265 cameras, use **Google Chrome** with H.265 hardware decoding enabled (automatic on macOS, see [Browser requirements and H.265 (HEVC) playback](./get-started.md#browser-requirements-and-h265-hevc-playback) for Windows and Linux). Keep an H.264 substream for universal playback and legacy HomeKit live view, or attach an external transcoding service ([`docs/transcoding.md`](https://github.com/xnorpx/keeppeek/blob/main/docs/transcoding.md)). Optional silent MP4 timelapse export stays capability-gated on a host-installed `ffmpeg` binary outside the live and recording paths.
- **Recordings (never re-encoded):** Fragmented ISO MP4 recordings keep the camera's original encoded video and audio tracks untouched.
- **Audio (zero-FFmpeg pure-Rust pipeline):** Apple HomeKit needs **Opus** (or AAC-ELD), and browsers cannot play AAC directly over WebRTC RTP. KeepPeek therefore ships a `#![forbid(unsafe_code)]` pure-Rust audio pipeline (`crates/aac-lc`, `crates/g711`, `crates/opus-rs`, and `crates/audio-transcode`) with no FFmpeg or C dependencies:
  - **G.711 (PCMU / PCMA) to WebRTC browsers:** Forwarded directly over RTP with zero transcoding.
  - **AAC-LC / G.711 / PCM to Opus (HomeKit and Opus consumers):** Decodes baseline **AAC-LC** (core patents expired, `MPL-2.0` pure-Rust Symphonia fork) and ITU-T **G.711** in-process. Encodes royalty-free **Opus** (`BSD-3-Clause` pure-Rust fork of `opus-rs`).
  - **Sample-rate policy (`rubato` only when needed):** Opus supports `8`, `12`, `16`, `24`, and `48` kHz natively. When the camera matches the target Opus rate, KeepPeek bypasses resampling (`PassThrough`). When a camera uses `11.025`, `22.05`, `32`, or `44.1` kHz, or negotiates another rate (such as `8 kHz → 16/24 kHz` for HomeKit), KeepPeek resamples with `rubato` (`MIT OR Apache-2.0`, anti-aliased FFT/sinc).

### Core stack, footprint, and cross-platform packaging

| Decision                | Rationale                                                                                                             | Trade-off / boundary                                                                                                                                                                                                  |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Rust server**         | Memory-safe, GC-free concurrent parsing of untrusted network and media streams across Linux, macOS, and Windows.      | Steeper contribution curve and longer compile times accepted for runtime reliability.                                                                                                                                 |
| **Small, focused core** | Keeps inference runtimes, weights, codec packs, and an Electron browser out of the server binary.                     | Baseline RAM stays modest. The configurable **encoded pre-event cache** scales with stream count, bitrates, profiles, and pre-event duration. KeepPeek publishes no hard total-RAM cap without workload measurements. |
| **Svelte 5 static UI**  | Compiled reactivity and generated TypeScript protobuf bindings without a second web server.                           | Adds a frontend toolchain, but isolates UI work from the media process and runs identically across host OSes.                                                                                                         |
| **AI-assistable setup** | Structured config, stable reason codes, and the repo's Camera Setup Skill make discovery and verification scriptable. | Running the recorder never requires AI. Setup skills keep secrets out of chat, stage config, verify MP4s, and require human approval before changing camera settings.                                                 |

KeepPeek maintains identical core behavior across platforms while packaging natively for each OS:

| Platform    | First-class distribution                                                                                                                                                                              |
| ----------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Linux**   | Multi-arch GHCR Docker image (`linux/amd64`, `linux/arm64`) with a persistent configuration volume (primary Linux path), plus native `linux-x86_64` and `linux-aarch64` archives.                     |
| **macOS**   | Apple Silicon (`aarch64`) `KeepPeek.app` DMG with a per-user `launchd` service. Signed with Developer ID and notarized when the release workflow has Apple signing and notarization secrets.          |
| **Windows** | Authenticode-signed, RFC 3161 timestamped `x86_64` and `aarch64` binaries (`keeppeek.exe`, `keeppeek-service.exe`, `keeppeek-supervisor.exe`) and a signed NSIS installer managing `KeepPeekService`. |

## Connecting users to choices

| User                                        | Most relevant choices                                                                       | What those choices enable                                                               |
| ------------------------------------------- | ------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------- |
| **Software Consumer**                       | Svelte web UI, common camera paths, MP4, browser decoding, setup Skill                      | Install, record, review, and diagnose without assembling an integration stack           |
| **Small Business Security**                 | Stable recording core, encoded-stream inference, open API, external plugins                 | Commission tailored analytics and workflows without making evidence depend on the model |
| **Open Source Enthusiast**                  | AGPL server, MIT API, standard WebRTC, replaceable external services                        | Reuse, inspect, replace, and improve each component independently                       |
| **Home Automation Enthusiast**              | Stable identities, normalized events, Home Assistant card, MQTT 5, HAP boundary, `/metrics` | Connect cameras to dashboards, alerts, and automations without proxying video           |
| **Residential Sysadmin**                    | Rust, compact core, native packages/Docker, health evidence, standard MP4                   | Operate and recover a predictable service with standard infrastructure tools            |
| **Residential Power Optimization Engineer** | Encoded forwarding, external inference, browser decoding, flexible placement                | Put storage, decoding, inference, and integrations on the best host for power and heat  |

## Boundaries and non-goals

- KeepPeek is not a model host, training environment, detector marketplace, or GPU manager.
- KeepPeek does not expose periodic server-generated JPEGs as its inference API.
- Camera-native analytics must work without an external AI service. Recording and viewing never require camera AI, external AI, or cloud services.
- External services and plugins never receive camera credentials or direct access to SQLite databases or recording directories.
- The core service does not bundle a video decoder, encoder, codec pack, or packaged browser runtime.
- MP4 storage guarantees container portability, not that every player can decode every camera codec.
- KeepPeek promises no fixed total-RAM limit before representative workload benchmarks. Total memory includes the configured encoded pre-event cache.
- The MIT-licensed API permits independent commercial clients and services. It does not exempt private changes to the AGPL server.
- KeepPeek does not replace Home Assistant, an MQTT broker, HomeKit, or a monitoring system.
- AI-assisted setup must stay reproducible by a person, protect secrets, and never change camera settings silently.
