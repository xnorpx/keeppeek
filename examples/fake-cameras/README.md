<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# KeepPeek fake-camera Docker sandbox

Run KeepPeek end to end without physical IP cameras. The `ghcr.io/xnorpx/keeppeek-fake-cameras` container emulates five camera protocols with real H.264 surveillance footage and precomputed `person` and `vehicle` events emitted over each camera's native protocol.

The published `keeppeek-fake-cameras` image runs as non-root distroless Rust with zero FFmpeg, `libx264`, `libx265`, or OpenH264 binaries.

## Quick start

1. Change to this directory and start KeepPeek with all five fake cameras:

```sh
cd examples/fake-cameras
docker compose up
```

2. Open `http://localhost:8081` in a browser.
3. Open **Dashboard** (`/`) to watch all five live WebRTC feeds.
4. Open **Events** (`/events`) to inspect live native `person` and `vehicle` detections across every protocol.
5. Reset the sandbox volume when you finish:

```sh
docker compose down -v
```

## Emulated camera fleet

All five containers share one `ghcr.io/xnorpx/keeppeek-fake-cameras:master` image on the `172.28.0.0/24` bridge network. Synthetic demo credentials are `admin` / `keeppeek-demo` (stored in `secrets.toml.example` and referenced as `{secret:DEMO_CAMERA_PASSWORD}`).

| Service         | Static IP     | Protocol                                                 | Video clip                                  | Precomputed native events                         |
| --------------- | ------------- | -------------------------------------------------------- | ------------------------------------------- | ------------------------------------------------- |
| `cam-dahua`     | `172.28.0.11` | Dahua RTSP + HTTP CGI (`eventManager.cgi`) + ONVIF       | `person-bicycle-car-detection.mp4` (`54 s`) | `SmartMotionHuman`, `SmartMotionVehicle`          |
| `cam-hikvision` | `172.28.0.12` | Hikvision RTSP + ISAPI (`alertStream`) + ONVIF           | `car-detection.mp4` (`30 s`)                | ISAPI `VMD` (`vehicle`)                           |
| `cam-reolink`   | `172.28.0.13` | Reolink Baichuan (`reo-proto` TCP `9000`) + HTTP + ONVIF | `people-detection.mp4` (`50 s`)             | Baichuan `AlarmEventList` (`people`)              |
| `cam-rtsp`      | `172.28.0.14` | Generic RTSP + `vnd.onvif.metadata` + ONVIF PullPoint    | `face-demographics-walking.mp4` (`61 s`)    | ONVIF PullPoint + RTP analytics bounding boxes    |
| `cam-tapo`      | `172.28.0.15` | TP-Link Tapo RTSP + KLAP/Legacy/`8800` + ONVIF PullPoint | `face-demographics-walking-and-pause.mp4`   | Tapo ONVIF PullPoint (`Initialized`) + recordings |

## Optional object detection

### KeepPeek+ GPU inference (free Linux Docker containers)

Start one GPU profile alongside the sandbox stack to run real-time GPU inference through [KeepPeek+](https://github.com/xnorpx/keeppeek-plus):

```sh
# NVIDIA (Turing / RTX 20-series or newer)
docker compose --profile keeppeek-plus-nvidia up

# NVIDIA legacy (Pascal / GTX 10-series)
docker compose --profile keeppeek-plus-nvidia-legacy up

# Intel Quick Sync / Arc (/dev/dri)
docker compose --profile keeppeek-plus-intel up

# AMD ROCm (/dev/kfd + /dev/dri)
docker compose --profile keeppeek-plus-amd up
```

1. Open KeepPeek at `http://localhost:8081/settings` and create an access key.
2. Open KeepPeek+ at `http://localhost:8788` (check container logs or `/config/token` for the auto-generated login token).
3. Enter `http://keeppeek:8081` and your KeepPeek access key to subscribe to any fake camera stream.

### Local CPU Python reference detector

On hosts without a supported Linux GPU, build and run the reference Python service locally:

1. Create an access key in KeepPeek at `http://localhost:8081/settings`.
2. Start the `python-detector` profile:

```sh
KEEPPEEK_ACCESS_KEY="<your-access-key-uuid>" \
  docker compose --profile python-detector up --build
```

Set `KEEPPEEK_SOURCE_ID` (default `dahua_street`) to point the detector at another fake camera. `Dockerfile.object-detection` builds only on your local host and is never published to GHCR.

## Single-process fleet mode (Linux host networking)

Run all five emulated cameras inside one container on loopback addresses `127.0.0.11` through `127.0.0.15`:

```sh
docker run --rm --network host \
  ghcr.io/xnorpx/keeppeek-fake-cameras:master \
  --protocol fleet
```

On startup, the binary prints ready-to-use `[cameras.*]` TOML entries to standard output.

## Configuration variables

| Variable                   | CLI flag         | Default            | Purpose                                                       |
| -------------------------- | ---------------- | ------------------ | ------------------------------------------------------------- |
| `FAKE_CAMERA_PROTOCOL`     | `--protocol`     | `fleet`            | `dahua`, `hikvision`, `reo-proto`, `rtsp`, `tapo`, or `fleet` |
| `FAKE_CAMERA_ID`           | `--id`           | Protocol default   | Camera table key in printed KeepPeek TOML                     |
| `FAKE_CAMERA_NAME`         | `--name`         | Protocol default   | Camera display name                                           |
| `FAKE_CAMERA_BIND_IP`      | `--bind-ip`      | `0.0.0.0`          | Local IPv4 interface (`127.0.0.11` base in `fleet` mode)      |
| `FAKE_CAMERA_ADVERTISE_IP` | `--advertise-ip` | Bind IP / loopback | IPv4 address advertised in ONVIF and RTSP URLs                |
| `FAKE_CAMERA_USERNAME`     | `--username`     | `admin`            | Camera login username                                         |
| `FAKE_CAMERA_PASSWORD`     | `--password`     | `keeppeek-demo`    | Camera login password                                         |
| `FAKE_CAMERA_EVENT_SPEED`  | `--event-speed`  | `1.0`              | Multiplier for event timeline speed                           |
| `FAKE_CAMERA_MEDIA_DIR`    | `--media-dir`    | `/media`           | Directory containing MP4 clips                                |
| `FAKE_CAMERA_EVENTS_DIR`   | `--events-dir`   | `/media/events`    | Directory containing `*.events.json` files                    |

## Regenerate precomputed event timelines

Run `generate_events.py` offline with Ultralytics YOLO (`yolo11m.pt`, `conf=0.35`, `500 ms` sampling) to rebuild the five `events/*.events.json` files:

```sh
python3.12 examples/fake-cameras/generate_events.py \
  --media-dir data/sample-videos \
  --output-dir examples/fake-cameras/events
```

## Media attribution

`Dockerfile.fake-cameras` fetches the five H.264 surveillance clips from [`intel-iot-devkit/sample-videos`](https://github.com/intel-iot-devkit/sample-videos) at pinned commit `57978890822836f2b4743852f04f62fc511757e4` and verifies each SHA-256 hash. Intel publishes these clips under [CC-BY-4.0](https://creativecommons.org/licenses/by/4.0/). The container image copies upstream `LICENSE` and `README.md` into `/media/`.
