# Get started

Install KeepPeek on Linux, macOS, or Windows, verify local recording storage, and open a live camera wall. Connect local IP cameras right away, or try two built-in free public demo cameras in 60 seconds with no camera hardware. First-run setup requires **Administrator** access, which trusted local networks grant by default.

> **Pre-1.0.0:** KeepPeek is pre-`1.0.0`, so the API and configuration can introduce breaking changes in minor releases. Review [Release readiness and known limitations](./release-readiness.md) before deploying.

## Choose an installation path

Select a host with enough disk capacity for your camera bitrates and retention policy. KeepPeek records and streams camera media without transcoding, so viewing browsers must support the camera's codec. Download builds and checksums from the [releases page](https://github.com/xnorpx/keeppeek/releases) and record the version and `.sha256` digest.

| Platform | Package / artifact                                                   | Architectures       | Runtime / service                           | Default config & secrets directory            |
| -------- | -------------------------------------------------------------------- | ------------------- | ------------------------------------------- | --------------------------------------------- |
| Docker   | `ghcr.io/xnorpx/keeppeek:<tag>`                                      | `amd64`, `arm64`    | Non-root UID `65532`, port `8081`           | `/config/keeppeek/`                           |
| Linux    | `keeppeek-<version>-linux-<arch>.tar.gz`                             | `x86_64`, `aarch64` | Foreground `keeppeek` binary                | `${XDG_CONFIG_HOME:-$HOME/.config}/keeppeek/` |
| macOS    | `keeppeek-<version>-macos-aarch64.dmg`                               | `aarch64`           | `KeepPeek.app` + `com.keeppeek` LaunchAgent | `~/Library/Application Support/keeppeek/`     |
| Windows  | `keeppeek-<version>-windows-<arch>-installer.exe`, standalone `.exe` | `x86_64`, `aarch64` | `keeppeek.exe` or `KeepPeekService` (SCM)   | `%APPDATA%\keeppeek\`                         |

### Browser requirements and H.265 (HEVC) playback

KeepPeek records and streams camera video without transcoding. Any modern browser plays **H.264** streams directly.

For cameras that stream **H.265 (HEVC)**, use **Google Chrome** with H.265 hardware decoding enabled. Microsoft Edge on Windows and Firefox do not support live H.265 over WebRTC:

- **macOS:** Google Chrome decodes H.265 automatically via Apple VideoToolbox without extra codecs or flags.
- **Windows:** Install Microsoft's [HEVC Video Extensions](https://apps.microsoft.com/detail/9nmzlz57r3t7) (or the OEM [HEVC Video Extensions from Device Manufacturer](https://apps.microsoft.com/detail/9n4wgh0z6vhq) package) on a GPU with hardware HEVC decode. Enable **Use graphics acceleration when available** in Chrome settings. Then open `chrome://gpu` and verify **HEVC** under **Video Acceleration Information**.
- **Linux:** Install working VA-API GPU drivers so `vainfo` reports `VAProfileHEVCMain`, and enable hardware video acceleration in Chrome. Follow the [Arch Wiki Chromium Hardware video acceleration guide](https://wiki.archlinux.org/title/Chromium#Hardware_video_acceleration) and the [Chromium VA-API documentation](https://chromium.googlesource.com/chromium/src/+/main/docs/gpu/vaapi.md). Then verify HEVC decode support in `chrome://gpu`.

Keep an H.264 substream configured on H.265 cameras if you also need live playback in non-Chrome browsers.

> **Security default:** Clients on private and local networks receive **Administrator** access without signing in. Review [Authentication and access control](./authentication.md) before exposing port `8081` beyond trusted devices.

## Linux with Docker

The container image supports `linux/amd64` and `linux/arm64`, runs KeepPeek as non-root user `65532`, and listens on port `8081`. Configuration, owner-only `secrets.toml`, recordings, `recordings.db`, thumbnails, and logging settings live under `/config/keeppeek`.

1. Create a host data directory owned by UID/GID `65532` (adjust permissions if reusing existing storage):

```sh
mkdir -p keeppeek-data
sudo chown 65532:65532 keeppeek-data
```

2. Run the container with `/config` mounted from the host:

```sh
docker run --rm --name keeppeek -p 8081:8081 \
  -v "$(pwd)/keeppeek-data:/config" \
  ghcr.io/xnorpx/keeppeek:latest
```

3. Open `http://localhost:8081`.

Use an explicit release tag or digest instead of `latest` for reproducible deployments. Add a restart policy such as `--restart unless-stopped` for unattended operation. If the container cannot write configuration or recordings, verify host mount permissions for UID `65532`. For native Linux hosts without Docker, extract `keeppeek-<version>-linux-<arch>.tar.gz`, verify its `.sha256` file, and run `./keeppeek`.

See the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples) for Docker Compose (`examples/deploy/docker-compose.yml`, including the `hostnet` profile for Apple HomeKit mDNS and battery push ingest) and hardened `systemd` units (`examples/deploy/systemd/keeppeek.service`).

## macOS

macOS releases require macOS 14.4 (Sonoma) or later on Apple Silicon (`arm64`) only.

1. Download `keeppeek-<version>-macos-aarch64.dmg` and its `.sha256` file, then verify the checksum:

```sh
shasum -a 256 -c keeppeek-<version>-macos-aarch64.dmg.sha256
```

2. Open the DMG, drag `KeepPeek.app` to `/Applications`, and start it once. It installs and starts the per-user `com.keeppeek` `launchd` agent at login.
3. Open `http://localhost:8081`.

The release workflow signs official macOS DMGs with Developer ID and notarizes them when Apple signing secrets exist (otherwise releases stay unsigned). Verify each artifact's `.sha256` checksum and signature instead of assuming both are present. See the [macOS installation guide](https://github.com/xnorpx/keeppeek/blob/main/docs/macos-installation.md) for service logs and [Upgrades and migrations](./upgrades-and-migrations.md#macos) before replacing an existing app.

## Windows

Official Windows releases publish Authenticode-signed, RFC 3161 timestamped `x86_64` and `aarch64` executables (including `uninstall.exe` inside the unified installer) with a `.sha256` file per asset:

- **Unified installer:** `keeppeek-<version>-windows-<arch>-installer.exe`. Select at least one of **KeepPeek Server with TUI** (`keeppeek.exe` + `keeppeek-supervisor.exe`) and **KeepPeek Windows Service** (`keeppeek-service.exe` + `keeppeek.exe` + `keeppeek-supervisor.exe` / `KeepPeekService`).
- **Standalone assets:** `keeppeek-<version>-windows-<arch>.exe`, `keeppeek-service-<version>-windows-<arch>.exe`, `keeppeek-supervisor-<version>-windows-<arch>.exe`, and server archive `keeppeek-<version>-windows-<arch>.zip`.

1. Download the unified installer for your host architecture. Verify its `.sha256` hash and Authenticode signature (`Get-AuthenticodeSignature`).
2. Run the installer and select your components. For silent installs, combine `/S` with `/SERVER`, `/SERVICE`, `/NO_SERVER`, or `/NO_SERVICE`. Keep at least one component enabled, or the installer exits with status `2`.
3. Open `http://localhost:8081` after startup.

Inspect the Windows service from PowerShell:

```powershell
sc.exe query KeepPeekService
sc.exe qc KeepPeekService
```

`KeepPeekService` runs under `LocalSystem` by default and reads configuration from `C:\Windows\System32\config\systemprofile\AppData\Roaming\keeppeek\`. That path differs from your interactive `%APPDATA%\keeppeek\`. Verify the service identity and active data paths before migrating between standalone and service runs.

To open KeepPeek from another LAN device, browse to `http://<LAN-IP>:8081` or `http://<hostname>.local:8081` (when your LAN resolves OS mDNS). Other custom hostnames require `[direct_card].allowed_origins`. First configure [Windows Defender Firewall](./battery-cameras-and-push-ingest.md#windows-defender-firewall-including-supervised-upgrades-and-routed-vlans). Set the LAN interface to the `Private` profile with `NotifyOnListen False`. Add `Program: Any` inbound TCP `8081` and UDP rules for LAN WebRTC media and supervised upgrades. See [Upgrades and migrations](./upgrades-and-migrations.md#windows) and the [Windows service guide](https://github.com/xnorpx/keeppeek/blob/main/docs/windows-service.md) for lifecycle and logging details.

## Foreground terminal dashboard (TUI)

Running `keeppeek` in an interactive terminal opens a read-only live health dashboard by default (`--tui auto`). It polls server health every `2 s` and shows process CPU, memory, active viewers, storage pressure, warnings, and per-stream status.

- Pass `--tui never` to emit plain console logs in interactive TTYs (such as `ssh -t` or `docker run -it`).
- Non-TTY sessions, `keeppeek config ...`, `--help`, `--version`, and background services (`keeppeek-service`, `com.keeppeek`) always use plain output.
- **Controls:** Use `Up`/`Down` or `Page Up`/`Page Down` to select a stream row. Press `q` to detach to plain logs while recording continues. Press `Ctrl+C` for a graceful shutdown that finalizes active recordings. After a hard kill, open a new terminal or run `reset` on Unix.

See [Camera and stream health](./camera-health.md) for all `--tui` modes, responsive column layouts, stale-sample handling, and detail fields.

## First-run setup (`/setup`)

Open `http://localhost:8081/setup` from a trusted-local browser to complete first-run setup:

1. **Where footage goes:** Verify `storage.medium_term_path`, observed free capacity, and a `WRITE PROOF VERIFIED` status. Select **Verify storage again** to re-test or **Change recording storage** (`/settings?edit=storage#storage`) to pick another path.
2. **What time it is here:** Verify the browser-detected time zone. The server exposes no timezone configuration command, so host OS time remains authoritative.
3. **Remote Administrator credential:** If you need remote access, select **Retrieve initial key**. Save it with **Copy** or **Download** (`keeppeek-initial-administrator-key.txt`), then select **Hide permanently**. KeepPeek shows the key once, and remote access stays unready until you claim it. Create named credentials per person or integration in **Settings → Access** ([Authentication and access control](./authentication.md#first-run)).
4. Select **Continue to camera setup** (enabled once storage write proof passes) to open `/cameras/new` (or `/cameras` if cameras already exist).

This walkthrough verifies first-run storage proof, browser time zone, and the one-time **Initial Administrator** key claim on `/setup`:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/setup.desktop.first-run.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/setup.desktop.first-run.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/setup.desktop.first-run.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/setup.desktop.first-run.mp4">Download the first-run setup demo</a>.
</video>

## Try KeepPeek in 60 seconds (Free public demo cameras)

![KeepPeek Add Camera wizard and Free public demo cameras](./images/screens/06-camera-wizard-catalog.png)

Test live WebRTC playback, multi-camera walls, and digital zoom before connecting physical IP cameras. **Add camera** (`/cameras/new`) includes two curated, unauthenticated public H.264 RTSP demo streams:

| Demo camera           | Region   | Transport & recording preset                                                          |
| --------------------- | -------- | ------------------------------------------------------------------------------------- |
| **Strbske Pleso**     | Slovakia | Retina RTSP over TCP, `main`-only (`sub_rtsp_url` unset), `event-only` (`30 s` clips) |
| **Vaison-La-Romaine** | France   | Retina RTSP over TCP, `main`-only (`sub_rtsp_url` unset), `event-only` (`30 s` clips) |

1. Open **Cameras → Add camera** (`/cameras/new`).
2. Select **Add 2 free demo cameras** in the header bar. Alternatively, scroll to **Free public demo cameras**, toggle individual streams (**Select all** / **Clear**), and select **Add selected (N)**.
3. KeepPeek saves each camera as `main`-only (`sub_rtsp_url` unset) with `recording_mode = "event-only"`, `event_recording_duration_secs = 30`, and `record_generic_motion_events = false`. Each camera opens one RTSP session. KeepPeek skips already configured IPs and opens `/cameras`. Switch to **Dashboard** (`/`) to watch the live multi-camera WebRTC wall.

> **Public stream caveat:** External internet RTSP feeds can occasionally go offline or throttle clients. Remove demo cameras from `/cameras` once you are ready to onboard your own hardware.

Watch the 60-second **Free public demo cameras** and manual camera wizard walkthrough:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.public-demo-wizard.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.public-demo-wizard.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.public-demo-wizard.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.public-demo-wizard.mp4">Download the free public demo cameras walkthrough</a>.
</video>

## Run the local five-camera Docker sandbox

Test mixed camera protocols, native `person` and `vehicle` events, and optional AI inference locally with zero camera hardware. The prebuilt `ghcr.io/xnorpx/keeppeek-fake-cameras` container emulates Dahua CGI, Hikvision ISAPI, Reolink Baichuan (`reo-proto`), Generic RTSP/ONVIF, and TP-Link Tapo cameras using pinned Intel CC-BY-4.0 H.264 clips.

1. Change to `examples/fake-cameras` and start the Docker Compose stack:

```sh
cd examples/fake-cameras
docker compose up
```

2. Open `http://localhost:8081` to view all five live streams and native events.
3. Add a KeepPeek+ GPU profile (for example `--profile keeppeek-plus-nvidia`) or `--profile python-detector` to test external object detection end to end.

See [`examples/fake-cameras/README.md`](https://github.com/xnorpx/keeppeek/blob/main/examples/fake-cameras/README.md) for credentials, ports, GPU profiles, and single-process `--protocol fleet` mode.

## Configuration, secrets, and recovery backup

First startup creates `config.toml` and owner-only companion `secrets.toml` in the installation's default directory. Passing `-c <path>` or `--config <path>` selects a custom `config.toml` and looks for `secrets.toml` beside it. Omitted storage paths still fall back to the OS default KeepPeek directory.

Never commit `secrets.toml` to source control or attach it to logs, screenshots, or support bundles. See [Passwords and secret references](./configuration-reference.md#passwords-and-secret-references) for `{secret:KEY}` syntax, precedence, and configuration schemas. Explore the [repository examples](https://github.com/xnorpx/keeppeek/tree/main/examples) for starter packs (`01-home-starter`, `02-mixed-vendor-fleet`, `03-battery-push-ingest`, and `04-small-business-rbac`).

Before relying on the recorder:

1. Review **Settings → Storage & retention** to verify recording, catalog, and thumbnail paths, free space, and retention caps. Built-in defaults are starting values, not fleet sizing recommendations.
2. Open **Settings → Backup & restore** as an Administrator and export a configuration ZIP (`GET /config/export`, or `keeppeek config export --output <file>`). Store the ZIP securely off-host. It contains `config.toml` and plaintext `secrets.toml`, and omits `recordings.db`, sessions, MP4 footage, and thumbnails.
3. Test restoration on an isolated instance (`POST /config/apply` or `keeppeek config apply <file> --confirm`). Apply verifies files, capacity, and paths before staging. Live files switch only on controlled restart ([Backup and restore](./backup-and-restore.md)).
4. Set up a separate media and catalog backup if footage must survive disk loss. See [Recording archive recovery](./recording-archive-recovery.md).

## Add and verify the first camera

With zero cameras configured, select **Add camera** from the Dashboard's **No cameras yet** prompt, or open **Cameras → Add camera** (`/cameras/new`).

1. Run subnet discovery, enter an IPv4 or `rtsp://` address, or match your model in the **CCTV Database** catalog. You can also use **Free public demo cameras**.
2. Provide camera credentials (or use server defaults) and select **Verify streams**. Before saving, KeepPeek requires authenticated video and a keyframe on every stream needed by the selected recording policy.
3. Choose a recording policy that fits your workload (default `event-boost`, not continuous dual-stream recording) and save.
4. Edit per-camera settings on each camera's **Camera** page (`/camera`). Reserve **Settings** (`/settings`) for server-wide configuration.

See [Camera controls](./camera-controls.md) for the full wizard and control details. Use [MCP server and LLM configuration](./mcp.md) to let Claude, Codex, Cursor, or Gemini discover and configure cameras over MCP without passwords in chat. See [Cameras, brands, and protocols](./users-and-design-choices.md#cameras-brands-and-protocols) for vendor paths and compatibility boundaries.

This walkthrough shows adding and verifying a local camera through the production UI:

<video controls crossorigin="anonymous" preload="metadata" playsinline poster="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.add-wizard.jpg" style="width: 100%; height: auto">
  <source src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.add-wizard.mp4" type="video/mp4">
  <track src="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.add-wizard.vtt" kind="captions" srclang="en" label="English">
  <a href="https://keeppeekdemos.blob.core.windows.net/demo-videos/demos/assets/cameras.desktop.add-wizard.mp4">Download the add-camera wizard demo</a>.
</video>

## First-use verification checklist

Before trusting an installation, complete all four verification steps:

1. **Media and evidence:** Verify live playback, a newly finalized interval in **Keep** (`/keep`), and a small downloaded evidence export. Keep a browser-compatible H.264 substream available when main streams use unsupported codecs.
2. **Remote access boundary:** Test a disposable **User** credential from a non-local address. Test allowed cameras, denied cameras, and a shared dashboard audience.
3. **Events and integrations:** Trigger one controlled event and verify delivery if you enabled native events, external analysis, notifications, or MQTT.
4. **Restart durability:** Restart KeepPeek once and verify that recording resumes, durable settings persist, and remote users can sign in again. Pending notification and MQTT deliveries do not survive a restart.

Next steps: [Camera and stream health](./camera-health.md), [Recording and evidence](./recording-and-evidence.md), [Events and activity analytics](./events-and-activity.md), and [Release readiness and known limitations](./release-readiness.md).
