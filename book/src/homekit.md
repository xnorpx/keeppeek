# Apple HomeKit camera export

Export selected KeepPeek cameras to Apple Home over local HomeKit Accessory Protocol (HAP over IP) and Bonjour mDNS (`_hap._tcp.local`). Export needs **no cloud relay and no FFmpeg**. Configuring HomeKit requires **Administrator** access (**Settings → Integrations → Apple HomeKit** or `config.toml`). Media streams over your LAN between KeepPeek and Apple devices, or through your Apple Home Hub for remote viewing.

## Supported hosts (macOS, Linux, Windows, Docker)

Any host running KeepPeek can export cameras to Apple Home, not only a Mac. KeepPeek implements its HAP stack (`crates/hap-video`), SRTP encryption, JPEG snapshot resizing, and H.264 stream forwarding in pure Rust with zero Apple-only runtime dependencies.

| Host platform           | mDNS / Bonjour discovery                                                             | Requirements & notes                                                                                   |
| ----------------------- | ------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------ |
| **macOS**               | Native registration with Apple's `mDNSResponder` via `/usr/bin/dns-sd`               | Works natively across active LAN interfaces (Ethernet and Wi-Fi).                                      |
| **Linux (x86 / ARM)**   | Built-in pure-Rust multi-NIC UDP mDNS responder (`224.0.0.251:5353`)                 | Needs no Avahi or external mDNS daemon. Runs on x86 servers and Raspberry Pi hosts.                    |
| **Docker (Linux host)** | Built-in pure-Rust mDNS responder with `network_mode: host` (`--network host`)       | Requires host networking so multicast UDP `5353` and direct LAN SRTP reach Apple devices.              |
| **Windows**             | Built-in pure-Rust multi-NIC UDP mDNS responder (`224.0.0.251:5353`)                 | Needs no Bonjour Print Services install. Allow KeepPeek through Windows Defender Firewall on your LAN. |
| **Docker Desktop**      | **Not recommended** (macOS / Windows VM bridge isolates physical LAN mDNS multicast) | Run KeepPeek natively on macOS or Windows instead of Docker Desktop when exporting to HomeKit.         |

Only the pairing or viewing device needs to be an Apple device (iPhone, iPad, Mac, Apple TV, or HomePod). Local viewing streams directly from KeepPeek over your LAN. Remote viewing outside your home requires an Apple Home Hub (Apple TV or HomePod) on the same LAN.

## Setup walkthrough

Watch pure-Rust Apple HomeKit (**HAP**) setup in three steps. Enable HAP and opt in cameras, reveal the 60-second QR and 8-digit PIN, and scan in Apple Home for direct H.264/Opus live view:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.homekit.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.homekit.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.homekit.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/integrations.desktop.homekit.mp4">Download the Apple HomeKit export walkthrough</a>.
</video>

1. Open **Settings → Integrations → Apple HomeKit** as an Administrator.
2. Select **Edit HomeKit settings**:
   - Turn on **Enable Apple HomeKit export**.
   - Keep **Transport profile** on **Legacy H.264/Opus RTP (Recommended)**.
   - Check **Bind IP** (`0.0.0.0` by default, or one LAN IPv4 on multi-homed hosts) and **Port pool** (`32000–32063` by default).
   - Under **Per-Camera Opt-In**, enable only the cameras to export, then select **Save HomeKit settings**. Enabling HomeKit globally never exposes opted-out cameras.
3. On each exported camera card, select **Reveal Setup Code & QR** to view the QR code and 8-digit PIN (`XXX-XX-XXX`).
4. On an iPhone or iPad on the same LAN, open **Home**, tap **+ → Add Accessory**, and scan the QR code. You can also tap **More options…** to enter the 8-digit code. Choose **Add Anyway** when prompted for a local uncertified HAP accessory.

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

See the [Apple HomeKit export configuration reference](./configuration-reference.md#apple-homekit-export) for every field, limit, and default. See [MCP server and LLM configuration](./mcp.md) for the Administrator MCP tools (`get_homekit_status` and `manage_homekit`).

## Zero-FFmpeg media pipeline and codecs

KeepPeek does **not** depend on or invoke `ffmpeg` for Apple HomeKit export. Live video forwarding passes frames directly from KeepPeek's existing camera ingest without opening duplicate camera connections.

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
- **Automatic stream selection (`stream_preference = "auto"`):** Prefers a native H.264 stream when available, such as an H.264 sub stream on a camera with an H.265 main stream. Set `stream_preference = "main"` or `"sub"` to pin one stream.
- **H.265-only streams:** KeepPeek has no FFmpeg transcoder, so picking an H.265-only stream under `profile = "legacy"` reports an explicit error instead of spawning a subprocess. Configure an H.264 stream on the camera, or use `stream_preference = "auto"` when an H.264 sub stream exists.

### Audio codecs (legacy HAP vs newer Apple HomeKit protocols)

IP cameras commonly send **AAC-LC** or **G.711 (PCMU / PCMA)** audio, which creates a protocol boundary with Apple Home:

| Apple HomeKit protocol                                                         | Video codecs           | Live audio codecs accepted by Apple Home                                                                  |
| ------------------------------------------------------------------------------ | ---------------------- | --------------------------------------------------------------------------------------------------------- |
| **Legacy HAP RTP** (`CameraRTPStreamManagement`, `profile = "legacy"`)         | H.264                  | **Opus** or **AAC-ELD**. iOS Home does not negotiate AAC-LC or G.711 PCMU/PCMA for live camera streaming. |
| **Modern WebRTC HAP** (`camera-webrtc-stream-management`, UUID `8033` / HKSV3) | H.265 (HEVC) and H.264 | **Opus** at 48 kHz for live WebRTC audio. Apple Home uses AAC-LC only in fMP4/CMAF recording, not live.   |

KeepPeek runs a pure-Rust, zero-FFmpeg audio pipeline (`crates/aac-lc`, `crates/g711`, `crates/opus-rs`, and `crates/audio-transcode`) with `#![forbid(unsafe_code)]` and no external binaries. It decodes **AAC-LC**, **G.711 μ-law (PCMU)**, **G.711 A-law (PCMA)**, and **PCM S16LE** in-process and encodes **Opus** RTP/SRTP directly. Native Opus sample rates pass unchanged, while rates such as `11.025`, `22.05`, `32`, or `44.1 kHz` resample with `rubato`. Set `audio_enabled = false` for silent cameras.

### Snapshots and motion sensor

- **Snapshots:** Apple Home requests JPEG snapshots over encrypted HAP for Home grid tiles. KeepPeek produces bounded, aspect-preserving JPEGs in pure Rust from the camera's live stream.
- **Motion sensor (`motion_enabled`, default `true`):** Exposes a standard HAP Motion Sensor service on each exported camera accessory. KeepPeek updates it from camera motion events so Apple Home shows motion state and runs HomeKit automations.

## Networking and firewalls

| Protocol / Port                     | Direction                 | Purpose                                              |
| ----------------------------------- | ------------------------- | ---------------------------------------------------- |
| UDP `5353` (`224.0.0.251`)          | Bidirectional (multicast) | Bonjour mDNS discovery (`_hap._tcp.local`)           |
| TCP `32000–32063` (or pinned ports) | Apple devices → KeepPeek  | HAP HTTP pairing, snapshots, and session negotiation |
| Ephemeral UDP ports                 | Bidirectional (unicast)   | Encrypted SRTP/SRTCP live video and audio streams    |

- On multi-NIC hosts (VPNs, Docker bridges, or secondary adapters), set `[homekit].bind` to the LAN IPv4 address reachable by Apple devices instead of `0.0.0.0`.
- Multicast mDNS does not cross VLAN routers by default. Configure an mDNS reflector and allow unicast TCP (HAP ports) and UDP (SRTP) between the KeepPeek subnet and your Apple devices or Home Hub.

## Security, pairing resets, and backups

- **Explicit reveal only:** Routine status reads and MCP responses never return setup PINs, setup URIs, QR SVGs, or Ed25519 keys. Setup codes appear only when an Administrator selects **Reveal Setup Code & QR** and hide automatically after `60` seconds.
- **Durable pairing database (`homekit.db`):** KeepPeek stores accessory identities, Ed25519 keys, setup codes, ports, and paired controller public keys in a `0600` SQLite database (`homekit.db`) under `storage.long_term_path`. This database lives separately from `config.toml` and `secrets.toml`.
- **Backups:** Back up `homekit.db` alongside `config.toml` so existing Apple Home pairings survive a host migration or rebuild.
- **Resetting pairings:** Use **Reset Pairings** on a camera card, or `manage_homekit` (`action: "reset_pairings"`, `confirm: true`), to clear paired controllers and make the camera pairable again. Remove the stale tile from Apple Home before pairing again.
- **HomeKit Secure Video (HKSV):** KeepPeek does **not** upload recordings to iCloud or implement HKSV recording. KeepPeek's local NVR archive, timeline, and event search stay the system of record.

For protocol internals and developer architecture, see [docs/homekit-implementation.md](https://github.com/xnorpx/keeppeek/blob/main/docs/homekit-implementation.md) and KeepPeek's [transcoding boundaries](./users-and-design-choices.md#keep-video-transcoding-out-of-core-use-pure-rust-audio-transcoding-only-where-needed). For a Docker host-networking Compose profile (`examples/deploy/docker-compose.yml`) and an opt-in HomeKit starter config (`examples/configs/04-small-business-rbac/`), see the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples).
