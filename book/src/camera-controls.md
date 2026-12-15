# Camera controls

Add IP cameras with live stream proof, aim PTZ heads, recall presets, talk through verified camera speakers, and set per-camera recording policies. **Administrator** accounts can add or edit cameras, toggle hardware motion detection, use browser **Talk**, and manage runtime profiles. **User** accounts can operate PTZ, recall presets, and play supported doorbell sounds on their granted cameras.

> **Evidence boundary:** A live video feed, manufacturer name, or capability badge does not guarantee that a camera command will succeed. KeepPeek reports command errors separately from [camera and stream health](./camera-health.md).

## Add and manage cameras (`/cameras`, `/cameras/new`)

Open **Cameras** (`/cameras`) to search your fleet, filter **Not healthy** sources, select cameras for bulk **Configuration**, or open **Add camera** (`/cameras/new`).

### Zero-hardware tryout: Free public demo cameras

On `/cameras/new`, you can skip local hardware setup and populate your live wall with **Free public demo cameras**. Each demo camera uses Retina RTSP over TCP with a `main`-only feed (`sub_rtsp_url = null`), `recording_mode = "event-only"`, `event_recording_duration_secs = 30`, and `record_generic_motion_events = false`. KeepPeek skips any demo stream already in your configuration. External internet streams may go offline or throttle clients.

See [Try KeepPeek in 60 seconds (Free public demo cameras)](./get-started.md#try-keeppeek-in-60-seconds-free-public-demo-cameras) for the stream list, setup steps, and video walkthrough.

### Five-step camera onboarding wizard

For local IP cameras, `/cameras/new` guides you through five steps. KeepPeek writes nothing to `config.toml` until Step 5:

1. **Find & connect:** Run cancellable subnet discovery with custom `/24` prefixes, enter an IPv4 or `rtsp://` address, or search the **CCTV Database** catalog. Catalog entries provide credential-free RTSP hints. Reolink matches default to `reo-proto`, ONVIF port `8000`, and HTTP port `80`.
2. **Connection options:** Enter per-camera credentials, or leave them blank to inherit server defaults. Set optional ONVIF/HTTP ports, backend (`auto`, `retina`, `reo-proto`), and transport (`tcp` or `udp`). Unless you enter a manual `rtsp://` URL, KeepPeek probes ONVIF across common ports automatically.
3. **Streams:** Review or edit **Main stream** (recording) and **Sub stream** (live) URLs. Select **Restore catalog streams** if needed, then select **Verify streams**. KeepPeek authenticates and tests streams in parallel. Every stream required by your recording policy must deliver decoded video and a keyframe (`VIDEO + KEYFRAME`) before you save:
   - `event-boost` or `both`: both `main` and `sub` verified
   - `event-only`: selected event stream verified
   - `main` or `sub`: that stream verified
   - `off`: at least one stream verified

   Editing either RTSP URL clears prior stream verification.

4. **Recording:** Set the camera name, recording policy (default `event-boost`), and **Store generic motion events** (`false` by default). Set event duration (`1–3600` s, default `60` s), optional pre-recording (`0–30` s), and the event stream.
5. **Review & save:** Review the settings and write the camera to `config.toml`. Passwords remain write-only.

This video demonstrates LAN discovery, **CCTV Database** catalog lookup, and stream verification before the first configuration write:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.catalog-guided-setup.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.catalog-guided-setup.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.catalog-guided-setup.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.catalog-guided-setup.mp4">Download the catalog-guided camera setup demo</a>.
</video>

## Camera detail page (`/camera`)

![KeepPeek Camera detail page with live preview and PTZ controls](./images/screens/07-camera-controls-ptz.png)

Select any camera to open `/camera?camera=<id>`. Desktop navigation provides eight sections:

| Section           | Purpose                                                                                                                         |
| ----------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| **Overview**      | Live preview (`sub` H.264 preferred) and PTZ controls when the camera supports PTZ and privacy is inactive                      |
| **Configuration** | **Edit settings** for credentials, ports, RTSP URLs, backend, transport, and recording policy                                   |
| **Privacy**       | **Edit schedule** for server-enforced privacy blocking across all live, recorded, and control paths                             |
| **Connection**    | Health state, hardware identity, **Manufacturer** override, **Test connection**, **Open camera UI**, and **CCTV Database** link |
| **Events**        | **Motion detection** status and **Enabled** switch when controllable                                                            |
| **Streams**       | **Configured media profiles** table and **Live stream health** metrics (auto-refreshes every 5 s)                               |
| **Audio**         | Discovered audio profiles plus recorded and live audio timing offset controls with live preview                                 |
| **Advanced**      | **Reported capabilities** (`PTZ`, `Audio`, `Events`, `Recording`, `Analytics`, `Imaging`, `Two-way audio`)                      |

Use **Camera** (`/camera`) for per-camera edits. Use **Settings** (`/settings`) only for server-wide settings.

## PTZ movement and presets

On a PTZ-capable camera, the **Overview** panel provides an 8-way directional pad, optical zoom (**Wide** / **Tele**), **Stop PTZ**, and device presets:

1. View the live image for the target camera.
2. Press and hold a direction or optical zoom button. Release the button to stop movement.
3. Keyboard users can focus a movement button and hold `Space` or `Enter`.
4. Select **Stop PTZ** to stop movement explicitly.
5. Select a listed preset to recall that saved camera position.

**Ownership and safety boundaries:**

- One controlling WebRTC session owns continuous movement at a time. KeepPeek serializes transitions and rejects concurrent commands while another command runs.
- KeepPeek sends a stop command on disconnect or uncertain movement acknowledgement.
- If KeepPeek cannot verify the stop command, it reports the error and keeps ownership instead of assuming the camera stopped. Inspect the camera directly and keep the camera's own movement timeout enabled.

**Vendor control transports (independent of media backend):**

| Vendor                 | Control transport and behavior                                                                                                                                                 |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Hikvision / Annke**  | ISAPI HTTP with signed per-axis speeds scaled to reported device spaces.                                                                                                       |
| **Dahua / EmpireTech** | Dahua HTTP CGI with 1-based `ptz.cgi` direction/zoom codes, speed `1..=8`, and `getPresets`.                                                                                   |
| **Reolink**            | Reolink HTTP on **channel 0**, even when media uses `reo-proto`. Supports directional movement with speed `1..64`. Arbitrary NVR channels are not supported.                   |
| **TP-Link Tapo**       | Tapo HTTPS (`443`) or KLAP (`80`) step/preset control (`ptz_step_ms`) with cloud credentials, or ONVIF PTZ (`ver20/ptz/wsdl`) via Camera Account on models like C225 and C200. |

Speed scales differ across vendors. KeepPeek never software-emulates missing axes or presets.

For non-mechanical magnification on live views, recordings, or event images, use [Digital zoom and pan](./digital-zoom.md).

## Motion detection switch

On `/camera`, **Motion detection → Enabled** changes the camera's hardware detector configuration. It does not indicate active motion.

KeepPeek reads the full alarm configuration, toggles only the enabled field to preserve masks and sensitivity, writes it back, and verifies the result via read-back. A failed write or mismatched read-back reports an error. KeepPeek never reboots a camera automatically.

| Setting                         | Scope and effect                                                                      |
| ------------------------------- | ------------------------------------------------------------------------------------- |
| **Motion detection → Enabled**  | Toggles the camera's on-device motion detector (Administrator only).                  |
| **Store generic motion events** | Controls whether KeepPeek persists unclassified motion events in storage.             |
| **Camera recording policy**     | Selects recorded streams (`event-boost`, `main`, `sub`, `both`, `event-only`, `off`). |

Disabling generic motion retention does not disable the detector or native event subscriptions that smart person and vehicle classifications need. Configure regions, schedules, sensitivity, and vendor filters in the camera's own UI. See [Native camera events](./native-camera-events.md) and [Events and activity analytics](./events-and-activity.md).

## Two-way audio (Talk) and doorbell sounds

Listening to camera audio is independent of sending microphone audio to a camera speaker. **Talk** and **Broadcast talkback** require the **Administrator** role and a speaker verified by KeepPeek's metadata probe:

| Vendor / backend       | Verification requirement for browser **Talk**                                                                                                                                                                                                            | Transport & codec sent                                                                     |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------ |
| **Reolink**            | Powered, direct camera on `reo-proto` TCP (not battery/UDP). Channel grants CGI talk permission (`talkCfg` or `talk` with `ver > 0`), and read-only Baichuan probe verifies a mono ADPCM speaker at 8 or 16 kHz (`FDX`/`HDX`/`fullDuplex`/`halfDuplex`). | Native Baichuan IMA ADPCM (8/16 kHz mono)                                                  |
| **Hikvision / Annke**  | ISAPI audio discovery reports an explicit enabled speaker channel. A microphone channel alone never enables **Talk**.                                                                                                                                    | Raw ISAPI 8 kHz mono G.711 A-law or mu-law (bounded 300 s session)                         |
| **Dahua / EmpireTech** | `devAudioOutput.cgi?action=getCollect` reports speaker support, and `AudioOutputCaps` or `EncodeConfig` verifies a G.711 codec and sample rate (`8`–`48` kHz).                                                                                           | Raw Dahua HTTP chunked G.711 mu-law (`G.711Mu`) or A-law (`G.711A`)                        |
| **TP-Link Tapo**       | TCP `8800` HTTP Digest session (`account_username` / `account_password`) verifies speaker capability and negotiates a codec over a backchannel-only session (`mode: "aec"` on wire without client-side AEC).                                             | Encrypted TCP `8800` MPEG-TS (`audio/mp2t`, `pcma` 8 kHz, `pcmu` 16 kHz, `aac`, or `opus`) |
| **Other ONVIF / RTSP** | Browser **Talk** stays unavailable unless a supported speaker adapter verifies a speaker channel.                                                                                                                                                        | Not supported                                                                              |

- **Single-camera Talk:** In focused live view, select **Talkback** and grant browser microphone permission. Select **Stop talkback** or close the page to release the microphone. Incoming camera audio stays active while you talk.
- **Broadcast talkback:** On the Dashboard (`/`), Administrators with verified speaker cameras can pick **Target** (**All cameras** or a camera group). Select **Broadcast talkback** or **Stop broadcast**. KeepPeek allows one active talkback owner at a time and up to 128 targets. Losing speaker evidence, replacing credentials, or deleting a camera retires its active talkback route automatically.
- **Quick replies and chimes:** Cameras that report doorbell sounds expose a `♫` (**Play doorbell sound**) menu in live view. Administrators and permitted Users can trigger quick replies and chimes. Both the server and UI block doorbell sounds while **Talk** is active.

## Video walkthrough

This walkthrough demonstrates continuous PTZ movement, **Stop PTZ**, preset recall, the **Motion detection → Enabled** switch, and the browser **Talk** boundary on `/camera`:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/camera.desktop.details-ptz.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/camera.desktop.details-ptz.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/camera.desktop.details-ptz.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/camera.desktop.details-ptz.mp4">Download the camera details and PTZ demo</a>.
</video>

## Live stream switching and runtime profiles

- **Per-viewer stream switching:** In focused live view (`/` or `/viewer`), select **Auto** (network-adaptive), **High**, **Low**, **Main**, or **Sub**. If a browser cannot decode the requested codec, KeepPeek falls back to a compatible stream and posts a notice.
- **Server-wide runtime profiles:** Administrators manage up to 32 named profiles in **Settings → Runtime profiles** (`/settings#runtime-profiles`). Each profile can override up to 127 cameras across four levers: `availability`, `recording_mode`, `privacy_enforced`, and `notifications_suppressed`. Profile switches apply asynchronously with per-camera `pending`, `applied`, or `degraded` status. See [Runtime profiles](./configuration-reference.md#runtime-profiles).

## Unavailable controls and hardware verification

KeepPeek does not provide shared browser controls for relative PTZ movement, preset editing, focus, guard position, sensitivity, detection regions, schedules, or vendor smart rules. Manage these settings in the camera's native UI (**Open camera UI** on `/camera`).

Speaker volume, latency, duplex behavior, and firmware quirks vary by camera model, firmware version, account permissions, and network topology. Always test controls directly on your hardware before relying on them.

For wire-level vendor mappings and synthetic test coverage across Hikvision, Dahua, Reolink, and Tapo, see the [camera control engineering reference](https://github.com/xnorpx/keeppeek/blob/main/docs/camera-controls.md#application-and-test-coverage) and [TP-Link Tapo integration notes](https://github.com/xnorpx/keeppeek/blob/main/docs/tapo.md).

## Troubleshooting

| Symptom                                                    | What to inspect                                                                                                                                                                                                                                          |
| ---------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Controls are missing or disabled                           | Role requirement (Administrator vs. User), camera grant, active privacy schedule, verified capability evidence, and WebRTC connection state.                                                                                                             |
| **Verify streams** fails in `/cameras/new`                 | Camera credentials, ONVIF/RTSP port, TCP vs. UDP transport, and whether the stream emits a valid video keyframe.                                                                                                                                         |
| PTZ works in vendor app only                               | HTTP/ONVIF port, account permissions, supported adapter, and channel mapping. Reolink HTTP targets channel 0. Dahua CGI uses 1-based `ptz.cgi` channels. Tapo uses ONVIF port `2020` or HTTPS/KLAP `ptz_step_ms`. RTSP alone never proves HTTP controls. |
| **Talk** button does not appear                            | Administrator role plus verified speaker evidence. Reolink needs powered TCP, CGI permission, and 8/16 kHz ADPCM. Hikvision needs an enabled speaker channel. Dahua needs `devAudioOutput.cgi` plus G.711. Tapo needs TCP `8800` Digest speaker proof.   |
| **Motion detection → Enabled** is on, but no events appear | Camera detector schedule, regions, notification linkage, `record_generic_motion_events`, and native event status.                                                                                                                                        |
| Capability badge says yes but command fails                | Device reachability and the returned command error. Cached discovery evidence does not guarantee current reachability.                                                                                                                                   |
| Zoom only crops the picture                                | You are using [Digital zoom](./digital-zoom.md). Optical zoom lives in the PTZ panel.                                                                                                                                                                    |
