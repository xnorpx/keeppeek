# Dahua HTTP CGI integration notes

## Status and scope

KeepPeek provides a [plain-Rust Dahua HTTP CGI crate](../crates/dahua/README.md),
a continuous camera event worker, read-only capability discovery, PTZ and motion
controls, capability-gated two-way audio talkback, and MCP snapshot and
device-settings support. Request construction, Digest and opt-in Basic
authentication state, line-oriented `key=value` record decoders, streaming
multipart event parsing, and G.711 talkback framing are Sans-I/O in
`crates/dahua`. A `ureq` adapter (`dahua::blocking::Client`) performs blocking
HTTP and HTTPS requests, JPEG snapshots, multipart event streams, and
dedicated-connection talkback uploads.

No Dahua DHIP/NetSDK binary, Python interpreter, or JavaScript runtime is
required. Camera media uses Retina RTSP (TCP by default, UDP optional) with
ONVIF discovery and fallback; see
[camera integration paths](../book/src/users-and-design-choices.md#brand-integration-paths).

The normal KeepPeek server stores supported Dahua CGI events and delivers
committed revisions to live event subscribers, notifications, and MQTT. Neither
discovery nor event monitoring modifies camera settings automatically. Shared
detector, PTZ, and browser **Talk** behavior across Reolink, Hikvision ISAPI,
and Dahua HTTP CGI is described in
[camera controls and vendor alignment](camera-controls.md).

All network-facing protocol and application tests run deterministically against
the loopback-only `crates/test-dahua` (`FakeDahua`) fixture and the
`crates/test-camera` facade (`TestCameraBuilder::dahua_http` and
`TestCameraBuilder::onvif_identity`).

## Runtime selection and event policy

KeepPeek selects the Dahua CGI adapter for an eligible non-Reolink,
non-Hikvision camera when at least one of the following holds:

- Device identity matches `dahua` or `empiretech` (including verified
  EmpireTech model prefixes such as `ipc-t54ir`, or an explicit manufacturer
  override).
- The configured main or sub RTSP URL uses the Dahua
  `/cam/realmonitor?channel=<n>` path.

A non-empty camera username is required. KeepPeek does not blindly claim OEM
brands such as Amcrest, Lorex, or Imou without verified CGI evidence. When both
main and sub RTSP URLs use `/cam/realmonitor`, both URLs must agree on the
channel; conflicting channel paths are rejected.

Read-only startup enrichment queries `system_info`, `encode_config`,
`encode_caps`, `audio_output_caps`, `video_color_config`, and
`ptz_capabilities`. Each query failure is non-fatal. Enrichment merges device
identity, capabilities, and color settings without writing configuration files
and without replacing valid ONVIF or manual `main_rtsp_url` / `sub_rtsp_url`
values. KeepPeek synthesizes `/cam/realmonitor?channel=<n>&subtype=0|1` only
when a stream URL is missing and the CGI probe succeeds.

In `EventMode::Auto` (default), an unsupported Dahua CGI endpoint (HTTP `404`,
`405`, or `Kind::Unsupported`) hands over to
[generic ONVIF events](onvif-events.md) only after vendor cleanup; a healthy
vendor worker and generic PullPoint worker do not run concurrently.
`EventMode::Vendor` disables generic fallback.

## Ports, authentication, and TLS

Dahua HTTP CGI uses the configured camera IP and HTTP port (default `80` for
HTTP, `443` when HTTPS is configured; RTSP media defaults to port `554`).

- **Digest authentication (default):** An initial HTTP `401` with a
  `WWW-Authenticate: Digest` challenge (`qop="auth"`) is normal.
  `dahua::Session` computes the Digest response, refreshes stale nonces
  (`stale=true`), and bounds every request to `AUTH_ATTEMPTS_MAX = 3`.
- **Basic authentication (opt-in only):** Basic authentication is disabled by
  default (`allow_basic_auth = false`). `Session` sends Basic credentials only
  when explicitly configured AND challenged by the device when Digest is absent.
- **Credential secrecy:** `Credentials`, `Authorization`, and `Error` redact
  usernames, passwords, headers, and raw peer responses in `Debug` and
  `Display`. Resolve credentials inside the process from the private KeepPeek
  configuration and [secret store](secrets.md). Never place credentials in URLs,
  shell arguments, environment variables, or logs.
- **Origin and redirect policy:** Each `Client` is bound to one HTTP or HTTPS
  origin, ignores proxy environment variables, and sets `max_redirects(0)`. Any
  `3xx` redirect fails closed as `Kind::Protocol`.
- **TLS behavior:** Verified platform root certificates
  (`RootCerts::PlatformVerifier`) are the default. Accepting a LAN camera's
  self-signed HTTPS certificate requires an explicit `allow_self_signed_tls`
  opt-in.
- **Transport bounds:** `CONNECT_TIMEOUT = 5s`, `REQUEST_TIMEOUT = 10s`,
  `RESPONSE_SIZE_BYTES_MAX = 256 KiB`, `SNAPSHOT_SIZE_BYTES_MAX = 1 MiB` (with
  JPEG SOI `0xFF 0xD8` and EOI `0xFF 0xD9` checks),
  `MULTIPART_HEADER_BYTES_MAX = 8 KiB`, `MULTIPART_HEADERS_MAX = 32`,
  `STREAM_IDLE_TIMEOUT = 30s`, and `STREAM_LIFETIME_MAX = 300s`.

## Channel numbering

Dahua devices use 1-based channel numbers in RTSP URLs and action CGIs, while
configuration tables and event notifications use 0-based indices. `crates/dahua`
represents channels with the non-zero `Channel` newtype (`Channel::one_based()`
and `Channel::zero_based_index()`) so callers never mix the two conventions:

| Surface                         | Indexing | Wire example                                                                           |
| ------------------------------- | -------- | -------------------------------------------------------------------------------------- |
| RTSP media URLs                 | 1-based  | `/cam/realmonitor?channel=1&subtype=0` (main), `subtype=1` (sub)                       |
| JPEG snapshot                   | 1-based  | `GET /cgi-bin/snapshot.cgi?channel=1`                                                  |
| PTZ commands and presets        | 1-based  | `GET /cgi-bin/ptz.cgi?action=start&channel=1&code=Right&arg1=0&arg2=5&arg3=0`          |
| Talkback audio upload           | 1-based  | `POST /cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel=1`               |
| VTO door release                | 1-based  | `GET /cgi-bin/accessControl.cgi?action=openDoor&channel=1`                             |
| Encoder configuration           | 0-based  | `table.Encode[0].MainFormat[0]...`, `table.Encode[0].ExtraFormat[0]...`                |
| Encoder capabilities            | 0-based  | `GET /cgi-bin/encode.cgi?action=getConfigCaps&channel=0` (`caps[0]` / `EncodeCaps[0]`) |
| Motion detection config & write | 0-based  | `table.MotionDetect[0].Enable`, `setConfig&MotionDetect[0].Enable=true`                |
| Video color config              | 0-based  | `table.VideoColor[0]...`                                                               |
| Event notifications             | 0-based  | `Code=VideoMotion;action=Start;index=0` (mapped to `Channel` via `Event::channel()`)   |

## Event delivery and supported event codes

`GET /cgi-bin/eventManager.cgi?action=attach&codes=[All]` opens a persistent
multipart stream. The worker uses receipt time on the recording timeline and
retains device timestamps in `camera_time` metadata. Repeated active messages
coalesce by camera IP, channel, rule, kind, region, and object identity, and
reconnect replays do not emit duplicate event starts.

### Supported event codes

| Dahua `Code`           | Normalized handling in KeepPeek                                                             |
| ---------------------- | ------------------------------------------------------------------------------------------- |
| `VideoMotion`          | Generic `motion`; retained only when `record_generic_motion_events = true` (off by default) |
| `VideoMotionInfo`      | Extended motion region and target metadata                                                  |
| `AudioMutation`        | `audio_detected`                                                                            |
| `SmartMotionHuman`     | `person`                                                                                    |
| `SmartMotionVehicle`   | `vehicle`                                                                                   |
| `CrossLineDetection`   | `line_crossing`                                                                             |
| `CrossRegionDetection` | `intrusion`                                                                                 |
| `FaceDetection`        | `face`                                                                                      |
| `VideoBlind`           | `tamper`                                                                                    |
| `VideoLoss`            | `video_loss`                                                                                |
| `AlarmLocal`           | `alarm`                                                                                     |
| `Invite`               | VTO call invite (`doorbell_press` / VTO lifecycle)                                          |
| `CallNoAnswered`       | VTO unanswered call                                                                         |
| `Hangup`               | VTO call hangup                                                                             |
| `BackKeyLight`         | VTO backlight key activation                                                                |
| `AccessControl`        | VTO / door access event                                                                     |

Unknown event codes and unknown action values remain preserved in
`EventCode::Other` and `EventAction::Other` without failing the decoder or the
stream.

### Multipart quirk tolerances

Real Dahua firmware deviates from strict MIME framing on `eventManager.cgi`.
`dahua::events::Decoder` handles all of the following within bounded memory:

- Quoted and unquoted `boundary` parameters in `Content-Type`.
- Arbitrary chunk splits down to 1-byte network reads.
- Missing blank line between part headers and payload (`Content-Length: ...`
  followed directly by `Code=...`).
- Mid-stream injected `HTTP/1.0 200 OK` or `HTTP/1.1 200 OK` status/header
  blocks.
- Multi-line `data={...}` JSON blocks and multiple `Code=...` records in one
  multipart part.

### Delivery, snapshots, and failure policy

- Worker delivery queues up to `128` ordered transitions with a `500 ms`
  delivery timeout.
- Transient stream errors reconnect with `1..30 s` jittered exponential backoff.
- HTTP `401` and `403` authentication failures stop retries permanently until the
  camera worker is restarted or reconfigured.
- Disconnect or shutdown closes all open event spans at the last observed
  evidence rather than inventing a physical stop time.
- Event thumbnails use a serialized per-camera worker calling
  `GET /cgi-bin/snapshot.cgi?channel=<1-based>` (`<= 1 MiB`) and validating JPEG
  dimensions; a snapshot failure never discards event metadata.

## Controls, talkback, and MCP management

### PTZ and motion detection

- **PTZ (`ptz.cgi`):** Supports continuous `Up`, `Down`, `Left`, `Right`,
  `LeftUp`, `RightUp`, `LeftDown`, `RightDown`, `ZoomTele`, and `ZoomWide` via
  `ptz.cgi?action=start` with bounded speed `1..=8`, explicit
  `ptz.cgi?action=stop` for the active command code, preset discovery via
  `ptz.cgi?action=getPresets`, and preset recall via `GotoPreset`. Shared
  WebRTC ownership reserves PTZ for one active session, serializes transitions,
  and sends stop on disconnect, privacy activation, or uncertain acknowledgement.
- **Motion detection switch (`configManager.cgi`):** Reads `MotionDetect`,
  updates `MotionDetect[<0-based>].Enable=<bool>`, and reads back the
  configuration to verify the change. KeepPeek reports a mismatch as an error
  and never reboots a camera automatically.

### Two-way audio talkback

KeepPeek enables `two_way_audio` only when `dahua::audio::negotiate_talkback`
finds positive evidence from both `devAudioOutput.cgi?action=getCollect`
(`AudioOutputCaps.supported == true` and channel count within bounds) and an
explicit G.711 codec (`G.711Mu` / `G.711A`) with a supported sample rate
(`8000`, `16000`, `32000`, `44100`, or `48000` Hz) from `AudioOutputCaps` or
`EncodeConfig`.

`Client::open_speaker` opens a dedicated HTTP/1.1 connection outside the pooled
client and sends `POST /cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel=<1-based>`
with `Transfer-Encoding: chunked` and `Content-Type: Audio/G.711Mu` or
`Audio/G.711A`. `Speaker` enforces `AUDIO_FRAME_BYTES_MAX = 1600` per write,
sample-clock pacing, single-owner isolation, and mandatory `0\r\n\r\n` plus
socket closure on `Speaker::close()`, error, or drop. Microphone audio is never
logged or persisted.

### MCP snapshot and device settings

- **MCP snapshot (`src/server/mcp_snapshot.rs`):** Supports `"dahua"` as an
  explicit `source_preference` and in the `auto` fallback chain using
  `dahua::blocking::Client::snapshot`.
- **MCP device settings (`src/server/mcp_device_settings.rs`):** Supports
  `"dahua"` for read-only inspection (`encoder`, `imaging`, `motion`, `ptz`)
  and policy-gated `MotionDetect`, `VideoColor`, and `Encode` updates with
  read-back verification. All `EXCLUDED_SETTING_KEYS` (passwords, users, network,
  reboot, reset) remain blocked.

## Hardware validation

### Verified physical hardware

| Device & firmware                                  | ONVIF identity                                  | Verified media streams                                  | Transport |
| -------------------------------------------------- | ----------------------------------------------- | ------------------------------------------------------- | --------- |
| EmpireTech `IPC-T54IR-ZE-S3` (`3.142.15OG001.0.R`) | `Manufacturer=General`, `Model=IPC-T54IR-ZE-S3` | Main H.265 `2688x1520@30fps`, Sub H.265 `704x480@30fps` | RTSP TCP  |

### Wave 3 CGI probe verification

Read-only physical-bench verification via `tests/dahua_hardware.rs` passed
against the borrowed EmpireTech `IPC-T54IR-ZE-S3` (firmware
`3.142.15OG001.0.R`; credentials, IPs, serials, and MACs omitted):

- Digest authentication and `magicBox.cgi?action=getSystemInfo` /
  `getSoftwareVersion`: verified (`model="IPC-T54IR-ZE-S3"`,
  `firmware="3.142.15OG001.0.R"`)
- `configManager.cgi?action=getConfig&name=Encode`, `VideoColor`, and
  `MotionDetect`: verified (`channels=1`, `motion_channels=1`,
  `video_color_channels=1`)
- `encode.cgi?action=getConfigCaps`, `devAudioOutput.cgi?action=getCollect`, and
  `ptz.cgi` capabilities: `audio_output_supported=Some(false)` (fixed turret
  without loudspeaker), `encode_caps=false` and `ptz_supported=None` degraded
  non-fatally without breaking enrichment
- `snapshot.cgi?channel=1` and `eventManager.cgi?action=attach&codes=[All]`:
  verified valid `2688x1520` JPEG snapshot and clean 5-second event stream
  attach/cancel (`event_parts=0` during quiet bench window)

### Remaining hardware validation matrix

The following hardware topologies are verified deterministically via
`FakeDahua` (`crates/test-dahua`) and `crates/test-camera`, and remain pending
physical hardware validation:

- Physical Dahua PTZ camera or dome (`ptz.cgi` continuous movement and presets)
- Multi-channel Dahua NVR (`channel > 1` config tables and interleaved events)
- Physical Dahua VTO / intercom (`devAudioOutput.cgi`, `audio.cgi` G.711
  talkback duplex, `accessControl.cgi?action=openDoor`, and VTO call/access
  events)
- Amcrest and Lorex OEM firmware variants

### Opt-in hardware test

`tests/dahua_hardware.rs` contains an `#[ignore]` read-only test gated by
`KEEPPEEK_DAHUA_HW_TEST=1`. It loads the target camera from KeepPeek's private
`config.toml` (or `KEEPPEEK_DAHUA_HW_IP`), runs read-only queries
(`system_info`, `encode_config`, `encode_caps`, `audio_output_caps`,
`motion_detect_config`, `video_color_config`, `ptz_capabilities`, `snapshot`,
and a 5-second `event_stream` attach and cancel), and exits without mutating
settings or printing credentials:

```sh
KEEPPEEK_DAHUA_HW_TEST=1 cargo test --locked --test integration dahua_hardware:: -- --ignored --nocapture
```

## Fake camera and verification

`crates/test-dahua` provides the loopback-only `FakeDahua` server (`127.0.0.1:0`)
with built-in `DeviceProfile` definitions (`ipc_t54ir_ze_s3`, `ipc`, `ptz`,
`nvr`, and `vto`), Digest and stale-nonce checks, optional Basic auth, `401`/`429`
lockout, hostile `302` redirect injection, HTTP-200 vendor error bodies,
multipart quirk streaming, and audio upload closure counters. `crates/test-camera`
re-exports `test_dahua` as `test_camera::dahua` and exposes
`TestCameraBuilder::dahua_http` and `TestCameraBuilder::onvif_identity`.

Verification suites cover:

- `cargo test --locked -p dahua --no-default-features` and
  `cargo test --locked -p dahua`: Sans-I/O parser, auth, multipart decoder,
  talkback negotiation, and blocking client tests.
- `cargo test --locked -p test-dahua -p test-camera`: Loopback server and
  RTSP/ONVIF/Dahua facade tests (`crates/test-camera/tests/`).
- `tests/dahua_camera.rs`, `tests/dahua_events.rs`, `tests/dahua_controls.rs`,
  and `tests/dahua_talkback.rs`: Camera enrichment, ONVIF fallback, multipart
  event lifecycle, PTZ/motion controls, MCP snapshot/device settings, and
  G.711 talkback lifecycle.

## Non-goals

KeepPeek explicitly excludes the following from this integration:

- Dahua proprietary binary DHIP / NetSDK protocol (TCP port `37777`).
- XMEye / Xiongmai / Sofia `dvrip` binary protocol.
- Dahua Cloud / P2P relay services (`Easy4IP`, `DMSS`, `Imou` cloud).
- Automatic modification of camera detector rules, regions, schedules,
  passwords, or encoder settings during discovery or startup.
- Unverified OEM assumptions, such as claiming `Amcrest`, `Lorex`, or `Imou`
  CGI compatibility, PTZ support, or talkback capability from brand strings alone
  without positive probe evidence.
