# TP-Link Tapo integration notes

## Status and scope

KeepPeek provides first-class local support for TP-Link Tapo cameras, hubs, and
doorbells through a [plain-Rust Tapo crate](../crates/tapo/src/lib.rs)
(`crates/tapo`), configuration and read-only enrichment under
`[cameras.<id>.tapo]`, ONVIF PTZ/PullPoint alignment, and Retina RTSP support
for Tapo's mixed-case SDP quirk (`s=Session streamed by "TP-Link RTSP Server"`
and trailing origin token).

- **Third-party / community-documented protocols:** Tapo Legacy HTTPS (`443`),
  KLAP v1/v2 (`80`), and TCP `8800` stream/talkback/`sdvod` protocols are
  community-documented local interfaces rather than an official TP-Link SDK. No
  TP-Link SDK binary, Python interpreter, or JavaScript runtime is required.
- **No cloud dependency:** Once a camera is provisioned on your LAN (and, where
  required, its Camera Account is enabled in the Tapo app), KeepPeek operates
  entirely on the local network with no runtime dependency on TP-Link Cloud
  servers.
- **Read-only local diagnostics vs. `sdvod`:** Startup enrichment and read-only
  probes query device identity, capabilities, storage status, and stream profiles
  without mutating camera detector rules, schedules, regions, or passwords.
  Device SD-card/hub playback and download (`sdvod` over TCP `8800`) is
  separately bounded (`SDVOD_DOWNLOAD_BYTES_MAX = 64 MiB` per transfer) and
  performs at most one `user_id` refresh on `-71103` / `-71105` expiration.
- **AEC-free backchannel talkback:** Two-way audio talkback over TCP `8800`
  opens a backchannel-only session (`"talk": { "mode": "aec" }` on the wire
  without opening a concurrent preview stream on that socket). KeepPeek does not
  perform client-side acoustic echo cancellation (AEC) or capture microphone
  hardware directly; callers supply already-encoded audio frames in a confirmed
  codec (`pcma` 8 kHz, `pcmu` 16 kHz, `aac`, or `opus`).

All deterministic protocol and application tests run offline against the
loopback-only `crates/test-tapo` (`FakeTapo`) server and `crates/test-camera`
facade.

## Credential model: two separate Tapo credentials

Tapo cameras split local authentication across two completely separate accounts.
Mixing them up is the most common setup error.

| Credential                   | Where configured                                                                 | Services authenticated                                                                                                   | Notes                                                                                                                                        |
| ---------------------------- | -------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------- |
| **1. Camera Account**        | Tapo mobile app: **Device Settings → Advanced Settings → Camera Account**        | **RTSP** (`554`), **ONVIF** (`2020`, including ONVIF PTZ & PullPoint events), **TCP `8800`** media/talkback              | Configured via `account_username` / `account_password` (falls back to camera `username` / `password`). Works even without cloud credentials. |
| **2. TP-Link Cloud Account** | Your TP-Link / Tapo app password (`cloud_password`, plus `cloud_email` for KLAP) | **Legacy HTTPS** (`443`, username `"admin"` + `cloud_password`), **KLAP v1/v2** (`80`, `cloud_email` + `cloud_password`) | Required only for Tapo HTTPS/KLAP device control, H100/H200 hub `controlChild`, `searchDetectionList`, and `sdvod`.                          |

### Camera Account (`account_username` / `account_password`)

For wired Tapo cameras that expose ONVIF (`2020`) and RTSP (`554`)—such as the
Tapo C121, C225, and C200—the **Camera Account** alone is enough for:

- Live video and continuous/event recording over Retina RTSP (`554`).
- Native camera events over ONVIF PullPoint (`2020`).
- Pan/tilt control and presets over ONVIF PTZ (`ver20/ptz/wsdl`) on PTZ-capable
  models such as the C225 and C200.
- TCP `8800` HTTP Digest authentication (`realm="TP-Link IP-Camera"`, `qop="auth"`,
  MD5/SHA-256) for `tapo-8800` media, talkback, and `sdvod`.

Per CVE-2022-37255 hardening, `crates/tapo` and KeepPeek reject empty usernames
and the `"none"` username.

### TP-Link Cloud Account (`cloud_password` / `cloud_email`) and `-40404` lockout risk

Port `443` (Legacy HTTPS) validates username `"admin"` with your **TP-Link Cloud
Account password** (`cloud_password` alone suffices; `cloud_email` is not sent),
whereas port `80` (KLAP) requires both `cloud_email` and `cloud_password` — neither
uses the Camera Account.

> **Warning — `-40404` lockout risk:** Tapo firmware enforces strict per-device
> failed-login counters (`max_time`, typically `10` attempts) and suspends
> authentication with error `-40404` (`retry_after_secs`) when attempts fail.
> On live firmware (observed on Tapo C225 returning `-40413` / `data.code = -40401`),
> even unauthenticated initial `login` probes on port `443` decrement the
> remaining `time` budget (`9 -> 8 -> 7 -> 6`).

To avoid locking out cameras on your LAN:

1. **No unauthenticated port `443` discovery probing:** KeepPeek never hammers
   port `443` or `80` during unconfigured subnet discovery. Port `443`/`80`
   control endpoints are contacted only when `[cameras.<id>.tapo]` (or cloud
   credentials / an explicit probe) is configured.
2. **Serialized per-device control pool:** KeepPeek routes all Legacy HTTPS and
   KLAP requests for a physical `(host, control_port, protocol)` endpoint through
   a single serialized `ControlClient` worker (`CONTROL_QUEUE_MAX = 32`) so `seq`
   numbers remain strictly monotonic across concurrent callers and H200 hub
   children, lockout deadlines (`Suspended { retry_after_secs }`) are respected,
   and only `IdempotentRead` operations retry once after session expiry (writes
   are never replayed automatically).
3. **Graceful fallback when cloud credentials are omitted or wrong:** If port
   `443` control fails while Camera Account ONVIF/RTSP succeeds, KeepPeek records
   a warning diagnostic without breaking RTSP streaming, recording, ONVIF
   PullPoint events, or ONVIF PTZ.

## Supported camera families and verified hardware matrix

### Verified live hardware matrix

Live hardware verification (`tests/tapo_hardware.rs`, gated behind
`KEEPPEEK_TAPO_HW_TEST=1`) and 20-second `keeppeek-camera test` sustained
stream/MP4 checks were executed against all three LAN Tapo cameras on
`2026-12-06`–`2026-12-07`:

| Model     | Firmware / HW rev                       | Open TCP ports               | Sustained 20s RTSP (`/stream1`, `/stream2` via Retina)                                                                                                           | ONVIF capabilities (`2020`)                                                                                                                                                                      | HTTPS (`443`) TLS & TCP `8800`                                                                               | Live Verification                                                                                                                                             |
| --------- | --------------------------------------- | ---------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Tapo C121 | `1.9.4 Build 260813 Rel.79754n` / `1.0` | `443, 554, 2020, 8800`       | `/stream1` H.264 `2560x1440@20.0fps` (`598 kbps`, 398f) + PCMA 8 kHz; `/stream2` H.264 `640x360@19.9fps` (`77 kbps`, 397f, FFmpeg 0 warn) (`/stream6`/`7` `404`) | No PTZ (`OnvifPtzInfo = None`); audio `16000` Hz; PullPoint (`max_pull_points=10`, 5 topics normalizing to `motion`, `person`, `line_crossing`, `tamper`)                                        | TLS 1.3 (`X.509 v3`), `PinnedSha256` ok / wrong pin -> `TlsMismatch`; `8800` `HTTP/1.0 401 Streamd`          | **PASS** — ONVIF ID/topics/monotonic RTP, 0 Retina warnings, `/stream2` MP4 0 FFmpeg warnings (note `/stream1` emits Tapo fw SEI 764 quirk), TLS pin + `8800` |
| Tapo C225 | `1.3.2 Build 260811 Rel.84955n` / `2.0` | `443, 554, 2020, 8443, 8800` | `/stream1` H.264 `2688x1520@25.0fps` (`98 kbps`, 496f, FFmpeg 0 warn) + PCMA 8 kHz; `/stream2` H.264 `1280x720@25.0fps` (`32 kbps`, 497f, FFmpeg 0 warn)         | ONVIF PTZ (`ver20/ptz/wsdl`, `profile_1`/`PTZNODETOKEN`); audio `16000` Hz; PullPoint (`max_pull_points=10`, 5 topics normalizing to `motion`, `person`, `line_crossing`, `tamper`)              | **TLS 1.2 (`X.509 v1`, 1024-bit RSA)**, `PinnedSha256` ok / wrong pin -> `TlsMismatch`; `8800` `401 Streamd` | **PASS** — ONVIF ID/topics/PTZ `ContinuousMove`+`Stop`, 0 Retina warnings, both main+sub MP4s 0 FFmpeg warnings, TLS v1 pin + `8800`                          |
| Tapo C200 | `1.4.6 Build 260709 Rel.27675n` / `5.0` | `443, 554, 2020, 8800`       | `/stream1` H.264 `1920x1080@15.0fps` (`1443 kbps`, 299f, FFmpeg 0 warn) + PCMA 8 kHz; `/stream2` H.264 `1280x720@11.9fps` (`303 kbps`, 239f, FFmpeg 0 warn)      | ONVIF PTZ (`ver20/ptz/wsdl`, `profile_1`/`PTZNODETOKEN`); audio `16000` Hz; PullPoint (`max_pull_points=10`, 6 topics normalizing to `motion`, `person`, `line_crossing`, `intrusion`, `tamper`) | TLS 1.3 (`X.509 v3`), `PinnedSha256` ok / wrong pin -> `TlsMismatch`; `8800` `HTTP/1.0 401 Streamd`          | **PASS** — ONVIF ID/topics/PTZ `ContinuousMove`+`Stop`, 0 Retina warnings, both main+sub MP4s 0 FFmpeg warnings, TLS pin + `8800`                             |

**Observed firmware quirks handled by KeepPeek:**

- **Mixed-case RTSP SDP & RTCP SSRC (`crates/retina`):** Tapo C121, C225, and C200 emit
  `o=- <id> <ver> 1 IN IP4 <ip>`, `s=Session streamed by "TP-Link RTSP Server"`
  (mixed-case `"TP-Link"`), and initial RTCP Sender Reports whose SSRC differs
  from the RTP media stream. KeepPeek routes Tapo RTSP sessions with
  `UnknownRtcpSsrcPolicy::DropPackets` and lowers handled Tapo H.264 `00 00 00 <stray>`
  trailer logs to `debug`, achieving zero Retina warnings across all 6 streams.
- **C121 fw `1.9.4` `SEI type 764` (`IPC-DETECTED-BOX`):** On `/stream1`, Tapo
  C121 firmware emits proprietary `nal_unit_type = 6` SEI messages where its
  declared `payloadSize` (`66`/`82`/`50`) counts EBSP `0x03` emulation-prevention
  bytes, leaving 1–2 fewer RBSP bytes after `0x03` unescaping (`FFmpeg` logs
  `SEI type 764 size 66 truncated at 65`). Retina passes these SEI bytes through
  verbatim without truncating the bitstream.
- **JPEG profile deduplication (`src/keeppeek.rs`):** Tapo ONVIF advertises a
  third `jpegStream` profile (`/stream8` MJPEG at up to `113 fps` / `24 Mbps`).
  `add_rtsp_camera` skips `VideoEncoding::JPEG`-only profiles and never spawns
  duplicate `StreamKind::Sub` loops, eliminating sub-stream DTS collisions.
- **ONVIF `GetProfiles`, `PullPoint` topics, duration, and audio sample rate (`crates/onvif`, `src/cameras/mod.rs`):**
  Tapo C121 (`1.9.4`) emits trailing empty `<tt:AnalyticsModule />` and
  `<tt:Rule />` elements inside `<tt:VideoAnalyticsConfiguration>`, Tapo
  PullPoint rejects `.000S` (`PT60S` emitted instead), Tapo reports
  `SampleRate = 16000` in Hz directly, and Tapo PullPoint AI topics (`RuleEngine/PeopleDetector/People`,
  `LineCrossDetector/LineCross`, `IntrusionDetector/Intrusion`,
  `TamperDetector/Tamper`, `TPSmartEventDetector/TPSmartEvent`) normalize directly
  into KeepPeek event kinds alongside `motion`.
- **On-camera AI & motion controls (`mcp_device_settings`):** `CameraProtocol::Tapo`
  supports read, dry-run, write, and readback for `motion.enabled`, `motion.alarm`,
  and `motion.ai_detection` (`people`, `vehicle`, `pet`, `package`, `line_crossing`,
  `tamper`, `baby_cry`) via TP-Link Cloud credentials (`cloud_password` on port `443`,
  or `cloud_email` + `cloud_password` on port `80`).
- **X.509 v1 1024-bit RSA TLS 1.2 certificates (Tapo C225):** See [TLS pinning guide](#tls-pinning-guide).

### Camera family caveats

- **Battery and solar non-RTSP models (`media_backend = "tapo-8800"`):**
  Battery-powered and solar Tapo cameras (standalone or hub-paired) typically
  do not expose RTSP (`554`) or ONVIF (`2020`). Configure
  `media_backend = "tapo-8800"` to ingest encrypted MPEG-TS streams over TCP
  `8800` (`Key-Exchange` AES-128-CBC). Battery devices can sleep between wake
  windows (`AsleepOrOffline`); wired cameras retain `media_backend = "rtsp"`
  (Retina RTSP) by default unless `tapo-8800` is explicitly requested or RTSP is
  unavailable.
- **H200 / H100 hubs (`child_device_id`):** Hub-paired cameras and chimes share
  one physical hub IP and control port (`443` Legacy HTTPS or `80` KLAP v1/v2).
  Set `child_device_id` on each logical camera entry under the hub:
  - KeepPeek shares one serialized `TapoControlPool` client across all children
    of the same hub `(host, control_port, protocol)` so `seq` never races.
  - Control commands wrap subrequests in `controlChild` and preserve existing
    child detector fields such as `digital_sensitivity` on read-modify-write.
  - Logical child identity keys strictly on `child.device_id` (alongside parent
    MAC/serial and `Tapo_index`), remaining stable even if `getChildDeviceList`
    reorders its array.
  - TCP `8800` media requests append `deviceId=<child_device_id>` and
    `type=video`.
- **Dual-lens models (`dual_lens = true`):** Dual-lens Tapo cameras expose
  secondary streams on `/stream6` and `/stream7` and channel-indexed control
  maps (`chn_id`, `*_chn`). Because single-lens cameras return `404 Stream Not
Found` on `/stream6` and `/stream7`, KeepPeek probes those paths only when
  `dual_lens = true` (default `false`) and RTSP `DESCRIBE` returns `200 OK`.
- **Doorbells (`doorbell_listen_udp`):** Standalone doorbells (such as
  D235-class models with Opus audio) support normal RTSP/ONVIF or TCP `8800`
  operation and optional UDP `20005` ring detection.

  > **Security and reliability warning — `doorbell_listen_udp`:** Enabling
  > `doorbell_listen_udp = true` (default `false`) listens on UDP port `20005`
  > for doorbell ring datagrams. That UDP signal is **unauthenticated and
  > best-effort**: any host on the LAN can spoof a ring packet without
  > credentials, and UDP packets can be dropped over Wi-Fi or across routed
  > VLANs. Leave `doorbell_listen_udp = false` unless needed, and enable it only
  > on trusted, segmented camera VLANs.

## TLS pinning guide

Tapo cameras serve self-signed leaf certificates on HTTPS port `443`. KeepPeek
never disables TLS verification silently; `tls_mode` enforces one of three
explicit policies:

| `tls_mode`         | Default when                                 | Behavior                                                                                                                   |
| ------------------ | -------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------- |
| `"strict"`         | `tls_sha256` is unset and `tls_mode` omitted | Validates certificate chain and hostname against Mozilla WebPKI roots. Rejects self-signed camera certificates.            |
| `"pinned_sha256"`  | `tls_sha256` is set and `tls_mode` omitted   | Verifies the exact 64-hex SHA-256 digest of the camera's leaf DER certificate in constant time (`subtle::ConstantTimeEq`). |
| `"insecure_local"` | Must be configured explicitly                | Accepts any leaf certificate on a trusted LAN while still verifying the TLS handshake signature against the leaf SPKI.     |

### Why Tapo C225 needs direct SPKI verification (`X.509 v1` over TLS 1.2)

Live Tapo C225 firmware serves **TLS 1.2** (`TLS_ECDHE_RSA_WITH_AES_128_GCM_SHA256`)
with an **X.509 v1** leaf certificate (omitting the ASN.1 `[0] version` tag) and
a **1024-bit RSA** key (`RSA_PKCS1_SHA512`). Standard `webpki` v3 certificate
parsing inside `rustls::crypto::verify_tls12_signature` rejects X.509 v1
certificates with `UnsupportedCertVersion` and rejects RSA keys under 2048 bits.

`crates/tapo` (`TlsPolicy::PinnedSha256` and `TlsPolicy::InsecureLocal`) parses
the leaf certificate's SubjectPublicKeyInfo (`SPKI`) directly and verifies TLS
1.2/1.3 handshake signatures against that key (including legacy 1024-bit RSA TLS
1.2 signatures when the leaf cert is pinned or explicitly trusted on LAN), so
**X.509 v1, v2, and v3** certificates work securely under `pinned_sha256`
without weakening `strict` WebPKI verification.

### How to obtain and pin `tls_sha256`

Inspect the camera's port `443` leaf certificate on a trusted LAN workstation and
compute its lowercase 64-character SHA-256 hex digest (without colons):

```sh
openssl s_client -connect 192.0.2.20:443 -servername 192.0.2.20 </dev/null 2>/dev/null \
  | openssl x509 -outform DER \
  | sha256sum
```

Copy only the 64-hex digest into `tls_sha256` in `config.toml` (leaving `tls_mode`
unset or `"pinned_sha256"`). If a firmware update rotates the camera's device
certificate, `crates/tapo` fails closed with `ErrorKind::TlsMismatch` until you
update `tls_sha256`.

## Configuration and `{secret:KEY}` examples

Store all passwords and TP-Link Cloud credentials in `secrets.toml` and
reference them with `{secret:KEY}` in `config.toml`—never place literal
passwords in `config.toml`, logs, or source control. See
[Secrets configuration](secrets.md) and the
[Tapo configuration reference](../book/src/configuration-reference.md#tapo-camera-settings).

### Example `secrets.toml` (replace placeholders locally)

```toml
TAPO_CAM_USER = "replace-with-camera-account-user"
TAPO_CAM_PASS = "replace-with-camera-account-password"
TPLINK_CLOUD_EMAIL = "replace-with-tplink-cloud-email"
TPLINK_CLOUD_PASS = "replace-with-tplink-cloud-password"
```

### 1. Wired Tapo camera using Camera Account only (RTSP + ONVIF PTZ/PullPoint)

```toml
[cameras.living_room_c225]
ip = "192.0.2.20"
display_name = "Living Room C225"
username = "{secret:TAPO_CAM_USER}"
password = "{secret:TAPO_CAM_PASS}"
onvif_port = 2020
```

No `cloud_email` or `cloud_password` is needed when ONVIF (`2020`) and RTSP
(`554`) provide video, PullPoint events, and ONVIF PTZ.

### 2. Wired Tapo camera with TLS-pinned Legacy HTTPS control (`[cameras.<id>.tapo]`)

```toml
[cameras.living_room_c225]
ip = "192.0.2.20"
display_name = "Living Room C225"
username = "{secret:TAPO_CAM_USER}"
password = "{secret:TAPO_CAM_PASS}"
onvif_port = 2020

[cameras.living_room_c225.tapo]
protocol = "legacy_https"
control_port = 443
media_port = 8800
media_backend = "rtsp"
cloud_password = "{secret:TPLINK_CLOUD_PASS}" # optional cloud_email not needed on port 443
tls_mode = "pinned_sha256"
tls_sha256 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
event_poll_interval_secs = 30
ptz_step_ms = 250
```

### 3. H200 Hub child / battery camera (`tapo-8800` + `child_device_id`)

```toml
[cameras.yard_battery]
ip = "192.0.2.30" # H200 hub IP
display_name = "Yard Battery"
username = "{secret:TAPO_CAM_USER}"
password = "{secret:TAPO_CAM_PASS}"

[cameras.yard_battery.tapo]
protocol = "klap_auto"
control_port = 80
media_port = 8800
media_backend = "tapo-8800"
cloud_email = "{secret:TPLINK_CLOUD_EMAIL}"
cloud_password = "{secret:TPLINK_CLOUD_PASS}"
child_device_id = "80220000000000000000000000000000"
```

### 4. Dual-lens camera and doorbell options

```toml
[cameras.driveway_dual.tapo]
dual_lens = true

[cameras.front_doorbell.tapo]
# Enable only on a trusted LAN; UDP 20005 ring packets are unauthenticated and best-effort.
doorbell_listen_udp = true
```

## Protocol bounds, testing, and non-goals

### Enforced protocol bounds (`crates/tapo`)

- **Timeouts and retries:** `CONNECT_TIMEOUT = 5s`, `REQUEST_TIMEOUT = 10s`,
  `AUTH_ATTEMPTS_MAX = 3` (TCP `8800` Digest), `CONTROL_QUEUE_MAX = 32`.
- **Payload and parser limits:** `JSON_BODY_MAX = 256 KiB`, `JSON_DEPTH_MAX = 32`,
  `BATCH_MAX = 16`, `CHILDREN_MAX = 64`, `PROFILES_MAX = 64`,
  `MEDIA_PART_MAX = 1 MiB`, `HEADER_BYTES_MAX = 8 KiB`,
  `TS_RESYNC_BYTES_MAX = 4096`, `SDVOD_DOWNLOAD_BYTES_MAX = 64 MiB`.
- **Media and talkback checks:** MPEG-TS PAT/PMT/PES demuxer preserves and
  re-injects H.264/H.265 VPS/SPS/PPS parameter sets at stream start and
  keyframes, detects constant digital silence packets, and never silently
  relabels unknown PMT stream types.

### Deterministic verification

- `crates/test-tapo` (`FakeTapo`) models Legacy HTTPS (`encrypt_type=3` and old
  hashed login), strict monotonic `seq` enforcement, `-40404` lockout, KLAP
  v1/v2 + v1→v2 fallback, H200 hub `controlChild`, dual-lens streams, battery
  sleep/wake, doorbell Opus + UDP `20005`, TCP `8800` Digest + AES-128-CBC
  multipart framing, AEC-free talkback slot contention, and `sdvod` search/download.
- `crates/test-camera` combines `FakeTapo`, ONVIF `2020`, and RTSP
  (`stream1`/`stream2`/`stream6`/`stream7` with optional mixed-case `"TP-Link
RTSP Server"` SDP).

### Non-goals

- TP-Link Cloud API servers, cloud relays, or remote P2P tunneling.
- Unauthenticated port `443` login brute-force probing during subnet discovery.
- Client-side acoustic echo cancellation (AEC) or raw hardware microphone
  capture inside `crates/tapo`.
- Automatic modification of camera detector rules, privacy masks, schedules,
  or passwords during startup or discovery.
