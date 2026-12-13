# Apple HomeKit camera export

Export selected KeepPeek cameras directly to Apple Home over local HomeKit Accessory Protocol (HAP over IP) and Bonjour mDNS (`_hap._tcp.local`)—with **no cloud relay and no FFmpeg dependency**. Configuring HomeKit requires **Administrator** access (**Settings → Integrations → Apple HomeKit** or `config.toml`), and media streams directly over your LAN between KeepPeek and Apple devices (or your Apple Home Hub for remote viewing).

## Supported hosts (macOS, Linux, Windows, Docker)

Any machine that runs KeepPeek can forward cameras to Apple Home—not only a Mac. KeepPeek's HAP protocol stack (`crates/hap-video`), SRTP encryption, JPEG snapshot resizing, and H.264 stream forwarding are implemented in pure Rust with zero Apple-only runtime dependencies.

| Host platform           | mDNS / Bonjour discovery                                                             | Requirements & notes                                                                                  |
| ----------------------- | ------------------------------------------------------------------------------------ | ----------------------------------------------------------------------------------------------------- |
| **macOS**               | Native registration with Apple's `mDNSResponder` via `/usr/bin/dns-sd`               | Works natively across active LAN interfaces (Ethernet and Wi-Fi).                                     |
| **Linux (x86 / ARM)**   | Built-in pure-Rust multi-NIC UDP mDNS responder (`224.0.0.251:5353`)                 | No Avahi or external mDNS daemon required. Suitable for x86 servers and Raspberry Pi hosts.           |
| **Docker (Linux host)** | Built-in pure-Rust mDNS responder with `network_mode: host` (`--network host`)       | Host networking is required so multicast UDP `5353` and direct LAN SRTP reach your Apple devices.     |
| **Windows**             | Built-in pure-Rust multi-NIC UDP mDNS responder (`224.0.0.251:5353`)                 | No Bonjour Print Services install required; allow KeepPeek through Windows Defender Firewall on LAN.  |
| **Docker Desktop**      | **Not recommended** (macOS / Windows VM bridge isolates physical LAN mDNS multicast) | Run KeepPeek natively on macOS or Windows instead of inside Docker Desktop when exporting to HomeKit. |

Only the pairing/viewing device needs to be an Apple device (iPhone, iPad, Mac, Apple TV, or HomePod). Local viewing streams directly from KeepPeek over the LAN; remote viewing outside your home requires an Apple Home Hub (Apple TV or HomePod) on the same LAN as KeepPeek.

## Setup walkthrough

Watch setting up pure-Rust Apple HomeKit (**HAP**) in three simple steps—enable HAP and opt in specific cameras, reveal the 60-second setup QR and 8-digit PIN, and scan in Apple Home for direct LAN H.264/Opus live view with zero FFmpeg:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.homekit.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.homekit.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.homekit.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.homekit.mp4">Download the Apple HomeKit export walkthrough</a>.
</video>

1. Open **Settings → Integrations → Apple HomeKit** as an Administrator.
2. Select **Edit HomeKit settings**:
   - Turn on **Enable Apple HomeKit export**.
   - Keep **Transport profile** on **Legacy H.264/Opus RTP (Recommended)**.
   - Confirm **Bind IP** (`0.0.0.0` by default, or your specific LAN IPv4 address on multi-homed hosts) and **Port pool** (`32000–32063` by default).
   - Under **Per-Camera Opt-In**, toggle on only the cameras you want to appear in Apple Home, then select **Save HomeKit settings**. Enabling HomeKit globally never exposes cameras that stay opted out.
3. On each exported camera card, select **Reveal Setup Code & QR** to display the QR code and 8-digit setup PIN (`XXX-XX-XXX`).
4. On your iPhone or iPad (on the same LAN), open the **Home** app, tap **+ → Add Accessory**, and scan the QR code (or choose **More options…** to enter the 8-digit code). Because KeepPeek runs local uncertified HAP accessories, choose **Add Anyway** when prompted.

Equivalent `config.toml` snippet:

```toml
[homekit]
enabled = true
bind = "0.0.0.0"
port_start = 32000
port_end = 32063
profile = "legacy"

[homekit.cameras."<camera-profile-identity>"]
enabled = true
name = "Front Door"
stream_preference = "auto"
audio_enabled = true
motion_enabled = true
```

See the [Apple HomeKit export configuration reference](./configuration-reference.md#apple-homekit-export) for every field, limit, and default, and [MCP server and LLM configuration](./mcp.md) for the Administrator MCP tools (`get_homekit_status` and `manage_homekit`).

## Zero-FFmpeg media pipeline and codecs

KeepPeek does **not** depend on or shell out to `ffmpeg` for Apple HomeKit export. All live video forwarding uses direct passthrough from KeepPeek's existing camera ingest without opening duplicate connections to your cameras.

```mermaid
flowchart LR
    CAM["IP camera (H.264 + AAC-LC / G.711)"] --> ING["KeepPeek shared ingest"]
    ING -->|"H.264 NAL passthrough (zero video transcode)"| HAP["crates/hap-video (HAP HTTP, mDNS, SRTP)"]
    ING -->|"Audio frames"| DEC["Pure-Rust decoder (crates/aac-lc, crates/g711)"]
    DEC -->|"Optional rate match (rubato)"| ENC["Pure-Rust Opus encoder (crates/opus-rs)"]
    ENC --> HAP
    HAP -->|"Local LAN SRTP + JPEG snapshots"| HOME["Apple Home / Home Hub"]
```

### Video codecs

- **Legacy HAP RTP (`profile = "legacy"`):** Apple Home's standard `CameraRTPStreamManagement` live view requires **H.264** video over SRTP. KeepPeek forwards H.264 NAL units directly into SRTP with near-zero CPU overhead.
- **Automatic stream selection (`stream_preference = "auto"`):** Prefers a native H.264 stream when available (for example, automatically picking an H.264 sub stream on a camera whose main stream is H.265). Set `stream_preference = "main"` or `"sub"` to pin a specific stream explicitly.
- **H.265-only streams:** Because KeepPeek has no in-process FFmpeg transcoder, selecting an H.265-only stream under `profile = "legacy"` reports an explicit error rather than spawning a transcoder subprocess. Configure an H.264 stream on the camera (or use `stream_preference = "auto"` when an H.264 sub stream exists).

### Audio codecs (legacy HAP vs newer Apple HomeKit protocols)

IP cameras commonly send **AAC-LC** or **G.711 (PCMU / PCMA)** audio, which creates an important protocol boundary with Apple Home:

| Apple HomeKit protocol                                                         | Video codecs           | Live audio codecs accepted by Apple Home                                                                                  |
| ------------------------------------------------------------------------------ | ---------------------- | ------------------------------------------------------------------------------------------------------------------------- |
| **Legacy HAP RTP** (`CameraRTPStreamManagement`, `profile = "legacy"`)         | H.264                  | **Opus** or **AAC-ELD** (iOS Home does not negotiate AAC-LC or G.711 PCMU/PCMA for live camera streaming)                 |
| **Modern WebRTC HAP** (`camera-webrtc-stream-management`, UUID `8033` / HKSV3) | H.265 (HEVC) and H.264 | **Opus** (mandatory real-time WebRTC audio codec at 48 kHz transmission; AAC-LC is used in fMP4/CMAF recording, not live) |

KeepPeek includes a pure-Rust, zero-FFmpeg in-process audio transcoding pipeline (`crates/aac-lc`, `crates/g711`, `crates/opus-rs`, and `crates/audio-transcode`) that decodes camera **AAC-LC**, **G.711 μ-law (PCMU)**, **G.711 A-law (PCMA)**, and **PCM S16LE** audio in-process, passes native Opus sample rates through without resampling (or resamples non-Opus rates such as `11.025`, `22.05`, `32`, or `44.1 kHz` with `rubato`), and encodes **Opus** RTP/SRTP directly—with `#![forbid(unsafe_code)]` and no external binaries. Set `audio_enabled = false` for silent cameras.

### Snapshots and motion sensor

- **Snapshots:** Apple Home fetches JPEG snapshots over the encrypted HAP connection for Home grid tiles. KeepPeek generates bounded, aspect-preserving JPEGs in pure Rust from the camera's live stream.
- **Motion sensor (`motion_enabled`, default `true`):** Exposes a standard HAP Motion Sensor service on each exported camera accessory, updated from KeepPeek's camera motion events so Apple Home can display motion state and trigger HomeKit automations.

## Networking and firewalls

| Protocol / Port                     | Direction                 | Purpose                                              |
| ----------------------------------- | ------------------------- | ---------------------------------------------------- |
| UDP `5353` (`224.0.0.251`)          | Bidirectional (multicast) | Bonjour mDNS discovery (`_hap._tcp.local`)           |
| TCP `32000–32063` (or pinned ports) | Apple devices → KeepPeek  | HAP HTTP pairing, snapshots, and session negotiation |
| Ephemeral UDP ports                 | Bidirectional (unicast)   | Encrypted SRTP/SRTCP live video and audio streams    |

- On multi-NIC hosts (VPNs, Docker bridges, secondary adapters), set `[homekit].bind` to the specific LAN IPv4 address reachable by your Apple devices rather than `0.0.0.0`.
- Across VLANs, multicast mDNS does not cross routers by default; configure an mDNS reflector/repeater and allow unicast TCP (HAP ports) and UDP (SRTP) between the camera host subnet and your Apple devices / Home Hub.

## Security, pairing resets, and backups

- **Explicit reveal only:** Routine status reads and MCP tool responses never return setup PINs, setup URIs, QR SVGs, or Ed25519 keys. Setup codes appear only when an Administrator clicks **Reveal Setup Code & QR** and auto-hide after `60` seconds.
- **Durable pairing database (`homekit.db`):** Per-camera accessory identities, Ed25519 keys, setup codes, allocated ports, and paired controller public keys live in a `0600` SQLite database (`homekit.db`) under `storage.long_term_path`, separate from `config.toml` and `secrets.toml`.
- **Backups:** Back up `homekit.db` alongside `config.toml` if you want existing Apple Home pairings to survive a host migration or rebuild.
- **Resetting pairings:** Click **Reset Pairings** on a camera card (or run `manage_homekit` with `action: "reset_pairings"` and `confirm: true`) to clear paired controllers and make the camera pairable again, then remove the stale tile from Apple Home before re-pairing.
- **HomeKit Secure Video (HKSV):** KeepPeek does **not** upload recordings to iCloud or implement HKSV recording. KeepPeek's own local NVR recording, timeline, and event search remain the system of record.

For protocol internals and developer architecture, see [docs/homekit-implementation.md](https://github.com/xnorpx/keeppeek/blob/main/docs/homekit-implementation.md) and KeepPeek's [transcoding boundaries](./users-and-design-choices.md#keep-video-transcoding-out-of-core-use-pure-rust-audio-transcoding-only-where-needed). For a Docker host-networking Compose profile (`examples/deploy/docker-compose.yml`) and an opt-in HomeKit starter config (`examples/configs/04-small-business-rbac/`), see the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples).
