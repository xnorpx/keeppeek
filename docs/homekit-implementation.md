# Apple HomeKit Camera Export

KeepPeek exports explicitly selected cameras directly to Apple Home over local HomeKit Accessory
Protocol (HAP over IP) and Bonjour mDNS (`_hap._tcp.local`). Media flows directly on your local
network between KeepPeek and Apple devices (or your Apple Home Hub for remote viewing) with no
third-party media relay.

## Architecture

Each opted-in camera runs as an independent HAP IP camera accessory with its own TCP listener,
stable accessory identity, and Bonjour service advertisement. This avoids the single-bridge
bottleneck for camera RTP/SRTP streams and keeps pairing resets isolated per camera.

```mermaid
flowchart LR
    Cam[KeepPeek Camera Publisher] -->|Zero-FFmpeg H.264 passthrough| Media[HAP RTP/SRTP Media]
    Events[KeepPeek Motion Events] --> Motion[HAP Motion Sensor Service]
    Media --> HAP[Per-Camera HAP IP Accessory]
    Motion --> HAP
    MDNS[mDNS Responder UDP 5353] -->|PTR/SRV/TXT/A/AAAA| Apple[Apple Home / Home Hub]
    HAP <-->|SRP/Ed25519 + Encrypted HTTP + SRTP| Apple
    State[(homekit.db 0600 SQLite)] <--> HAP
```

Key components:

- **Configuration (`src/homekit/config.rs`):** Persisted in `config.toml` under `[homekit]` and
  `[homekit.cameras."<profile_identity>"]`. Optimistic concurrency (`revision`) prevents stale
  Settings writes.
- **Durable pairing store (`src/homekit/state.rs`):** Dedicated `0600` Turso SQLite database
  (`homekit.db`) under `storage.long_term_path`. Stores per-camera accessory IDs, Ed25519 signing
  seeds, setup codes, setup IDs, allocated TCP ports, configuration numbers (`c#`), lockout
  counters, and up to `16` paired controller public keys per accessory (`256` accessories max).
  Fails closed on symlinks, unsupported schema versions, or corrupt files.
- **mDNS responder (`src/homekit/mdns.rs`):** On macOS, registers `_hap._tcp.local` directly with
  Apple's system `mDNSResponder` via `/usr/bin/dns-sd` across all active LAN interfaces; on Linux
  and Windows, uses a pure-Rust synchronous RFC 6762 / RFC 6763 UDP responder across every
  advertised IPv4 interface with `TTL=0` goodbye packets on removal and shutdown.
- **Zero-FFmpeg media pipeline (`src/homekit/media.rs`, `crates/audio-transcode`):** Pure-Rust H.264
  direct passthrough for video and in-process pure-Rust audio transcoding (`crates/aac-lc`,
  `crates/g711`, `crates/opus-rs`) converting AAC-LC, G.711 μ-law/A-law, and PCM into Opus over
  SRTP—without spawning `ffmpeg` or any external media subprocesses. Camera URLs and credentials
  never leave KeepPeek's in-process ingest.
- **Control plane:** Managed over the authenticated WebRTC control channel via `StateStoreCommand`
  under namespace `keeppeek.integrations.homekit` (capability `keeppeek.homekit.v1`), and via
  KeepPeek's Administrator MCP tools `get_homekit_status` and `manage_homekit` (`configure` /
  `reset_pairings`, excluding setup codes and QR payloads from MCP responses). Requires an
  Administrator session; no public HTTP endpoints are added.

## Setup walkthrough

1. Open **Settings → Integrations → Apple HomeKit** as an Administrator.
2. Click **Edit HomeKit settings**:
   - Check **Enable Apple HomeKit export**.
   - Keep **Transport profile** on **Legacy H.264/Opus RTP (Recommended)**.
   - Verify **Bind IP** (`0.0.0.0` by default) and **Port pool** (`32000–32063` by default).
   - Under **Per-Camera Opt-In**, enable only the cameras you want to expose in Apple Home.
     Optionally set a custom Apple Home display name, stream preference (`Auto`, `Main`, or `Sub`),
     audio toggle, and motion sensor toggle.
   - Save settings.
3. On each exported camera card, click **Reveal Setup Code & QR**.
4. Open the **Apple Home** app on iPhone or iPad, tap **+ → Add Accessory**, and either scan the
   QR code or select **More options** to enter the 8-digit setup code (`XXX-XX-XXX`) manually.
   Because KeepPeek accessories are uncertified local HAP accessories, Apple Home displays an
   "Uncertified Accessory" prompt—choose **Add Anyway** to complete pairing.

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

Enabling `[homekit].enabled = true` never exports cameras that do not have an explicit per-camera
`enabled = true` entry.

## QR and PIN security model

- **No passive secret exposure:** Ordinary configuration reads (`GET configuration`) return status
  and settings only—never setup PINs, setup URIs, QR payloads, or Ed25519 keys.
- **Explicit Administrator reveal:** Setup codes and QR SVGs are fetched only when an Administrator
  explicitly clicks **Reveal Setup Code & QR** (`PUT reveal-setup`).
- **Auto-hide and safe rendering:** The Settings UI renders the QR SVG through a validated
  `data:image/svg+xml` image URI (never raw HTML injection), shows a countdown, and clears the
  setup code from view automatically after `60` seconds or immediately when **Hide** is clicked.
- **Hidden once paired:** Once an accessory is paired, Apple Home ignores new pairing attempts
  until the accessory is reset. The UI warns if you reveal a code for an already-paired camera.
- **Strong code generation & storage:** Generated PINs exclude all 12 HAP R2 banned codes
  (`000-00-000` through `999-99-999`, `123-45-678`, `876-54-321`). `homekit.db` is created with
  `0600` permissions on Unix and never written into `config.toml` or `secrets.toml`.

## Reset, backup, and identity stability

- **Resetting pairings:** Click **Reset Pairings** on a camera card and confirm inline. KeepPeek
  clears all paired controller records for that camera, drops active HAP sessions, and makes the
  accessory pairable again. Remove the stale tile from Apple Home before re-pairing.
- **What lives where:**
  - `config.toml` holds operator-editable HomeKit preferences (`[homekit]` and
    `[homekit.cameras."<profile_identity>"]`).
  - `homekit.db` (inside `storage.long_term_path`) holds cryptographic accessory identities,
    setup codes, allocated ports, and paired controllers.
- **Backups and restores:** Back up `homekit.db` alongside `config.toml` if you want existing
  Apple Home pairings to survive a host rebuild. Restoring `config.toml` without `homekit.db`
  generates fresh accessory identities, requiring you to remove and re-pair cameras in Apple Home.
- **Network and host changes:** Changing `[homekit].bind`, changing a camera's pinned `port`, or
  moving KeepPeek to a different LAN subnet can disconnect paired Apple Home controllers and
  require restarting KeepPeek or re-pairing affected accessories.

## Networking, firewalls, and Docker

Apple Home discovery and streaming require local LAN reachability across three traffic classes:

| Protocol / Port                     | Direction                 | Purpose                                              |
| ----------------------------------- | ------------------------- | ---------------------------------------------------- |
| UDP `5353` (`224.0.0.251`)          | Bidirectional (multicast) | Bonjour mDNS discovery (`_hap._tcp.local`)           |
| TCP `32000–32063` (or pinned ports) | Apple devices → KeepPeek  | HAP HTTP pairing, snapshots, and session negotiation |
| Ephemeral UDP ports                 | Bidirectional (unicast)   | Encrypted SRTP/SRTCP live video and audio streams    |

### Firewall and VLAN notes

- Allow inbound UDP `5353` (multicast `224.0.0.251`), the configured TCP port pool
  (`port_start..=port_end` plus any explicit per-camera ports), and UDP return traffic for SRTP
  media on your host firewall.
- If KeepPeek and your Apple devices (or Apple Home Hub) reside on different VLANs, mDNS
  multicast does not cross router boundaries by default. Configure an mDNS reflector/repeater
  between those VLANs and allow unicast TCP (HAP ports) and UDP (SRTP) between the subnets.
- If the host has multiple network interfaces (such as Docker bridges, VPN tunnels, or secondary
  NICs), set `[homekit].bind` to the specific LAN IPv4 address reachable by Apple devices rather
  than `0.0.0.0`.

### Docker networking

- **Use host networking (`network_mode: host` on Linux):** Bridge networking isolates multicast
  UDP `5353` and rewrites source addresses, which breaks Bonjour discovery and SRTP negotiation.
- **macOS / Windows Docker Desktop:** Docker Desktop runs containers inside a Linux VM where
  `network_mode: host` does not bridge LAN mDNS multicast directly to the physical network. Run
  KeepPeek natively on macOS or Windows when exporting cameras to Apple Home.

## Video pipeline: zero-FFmpeg H.264 passthrough

Classic Apple HomeKit camera live view (`CameraRTPStreamManagement`) requires H.264 video over SRTP.
KeepPeek has **zero FFmpeg dependencies** and never spawns external transcoding subprocesses.

- **Native H.264 passthrough (zero transcoding overhead):** When the selected camera stream is
  already H.264, KeepPeek forwards encoded NAL units directly into SRTP. The Settings UI reports
  **H.264 passthrough** while a live view is active.
- **Automatic stream selection (`stream_preference = "auto"`):** Prefers a compatible H.264
  stream when available so H.265-main / H.264-sub cameras work seamlessly without transcoding. Set
  `stream_preference = "main"` or `"sub"` to pin a specific stream explicitly.
- **H.265-only streams:** When the selected stream is H.265 (HEVC) under `profile = "legacy"`,
  KeepPeek reports a clear error instructing the operator to configure an H.264 stream or use
  `stream_preference = "auto"`.

## Audio codecs and motion sensor

- **Audio (`audio_enabled`, default `true`):** Legacy HAP `CameraRTPStreamManagement` negotiates
  **Opus** or **AAC-ELD** with Apple Home (iOS Home does not accept AAC-LC or G.711 PCMU/PCMA for
  live camera audio). Apple's newer WebRTC camera path (`camera-webrtc-stream-management`, UUID
  `8033`) adds native H.265 video alongside H.264 while standardizing live audio on **Opus** (AAC-LC
  is used for fMP4/CMAF recording rather than live WebRTC). KeepPeek converts camera AAC-LC,
  G.711 μ-law/A-law, and PCM audio into Opus in-process using its pure-Rust workspace codec crates
  (`aac-lc`, `g711`, `opus-rs`, and `audio-transcode`) with zero FFmpeg dependencies. Disable
  `audio_enabled` for silent cameras.
- **Motion sensor (`motion_enabled`, default `true`):** Exposes a standard HAP Motion Sensor
  service on the same camera accessory, updated from KeepPeek's camera motion events so Apple Home
  can display motion state and trigger HomeKit automations or notifications.

## Apple OS, iPhone, iPad, Mac, and Home Hub notes

- **Pairing:** Pairing via QR code or setup PIN is performed from the Apple Home app on iPhone or
  iPad (or macOS Home app where supported by your macOS release). Keep the Apple device on the
  same LAN as KeepPeek during initial pairing.
- **Local vs remote viewing:** Local iPhones, iPads, Macs, and Apple TVs stream directly from
  KeepPeek over the LAN. Remote viewing outside your home network requires an Apple Home Hub
  (Apple TV or HomePod) on the same LAN as KeepPeek; the Home Hub connects to KeepPeek locally
  and relays encrypted video to your Apple devices through Apple's HomeKit infrastructure.
- **Snapshots and tile previews:** Apple Home periodically fetches JPEG snapshots over the
  encrypted HAP connection for Home grid tiles and opens an SRTP live stream when you tap a camera.

## Live view vs Experimental 2026 preview and HKSV

| Capability                        | `profile = "legacy"` (Recommended) | `profile = "experimental_2026"` (Preview) |
| --------------------------------- | ---------------------------------- | ----------------------------------------- |
| Apple Home live view (H.264/SRTP) | Supported                          | Opt-in preview transport gate             |
| Snapshots & Motion Sensor         | Supported                          | Opt-in preview transport gate             |
| HomeKit Secure Video (HKSV)       | **Not implemented**                | **Not implemented**                       |

- **`legacy` (default):** Standard HAP R2 camera live view (H.264 video + Opus audio over SRTP,
  JPEG snapshots, and Motion Sensor). Use this profile for everyday operation.
- **`experimental_2026`:** Opt-in preview profile reserved for testing experimental 2026 camera
  transport negotiation. Compatibility across Apple OS versions is not guaranteed.
- **HomeKit Secure Video (HKSV):** KeepPeek does **not** implement HKSV iCloud video recording,
  Apple-side face/package/animal analysis, or iCloud storage upload. KeepPeek's own local NVR
  recording, timeline, and event search remain the system of record for stored footage.
