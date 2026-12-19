# CodeProject.AI and Blue Onyx adapter

Connect an existing CodeProject.AI Server or Blue Onyx instance to KeepPeek without installing local Python ML runtimes. The adapter subscribes to a live KeepPeek WebRTC stream and converts every Nth decoded frame to JPEG with FFmpeg. It posts each JPEG to `/v1/vision/detection` and publishes `person` and `vehicle` events back to KeepPeek.

Model hosting stays in CodeProject.AI or Blue Onyx, and camera recording stays in KeepPeek. For the general external-analysis contract and latency model, see [External analysis](./external-analysis.md).

## How the adapter works

1. The adapter authenticates to KeepPeek and subscribes to an RTP `H.264` or `H.265` video stream (use `sub` for lower decode load).
2. A single persistent `ffmpeg` process decodes the stream and converts every Nth decoded frame (`--frame-step`) directly to JPEG.
3. The adapter posts each sampled JPEG as `multipart/form-data` (`image` and `min_confidence`) to CodeProject.AI or Blue Onyx.
4. Normalized `person` and `vehicle` bounding boxes publish back to KeepPeek as metadata-only events over `keeppeek.event-publication.v1`.

When the detector host falls behind the camera frame rate, the adapter drops the oldest pending JPEG instead of growing a backlog. Recording and live viewing in KeepPeek continue unaffected if the adapter or detector restarts.

## Prerequisites

- **Python `3.12` or newer** installed directly into the interpreter. Do not create a Python virtual environment.
- **FFmpeg** on `PATH`. Run `ffmpeg -version` to check the installation before starting the adapter.
- **KeepPeek** with an online `H.264` or `H.265` camera and a dedicated **Administrator** access key from **Settings → Access** ([Authentication and access control](./authentication.md)).
- **CodeProject.AI Server or Blue Onyx** reachable over HTTP or HTTPS (both default to port `32168`).

## 1. Install dependencies and generate bindings

Run these commands from [`examples/object_detection_service`](https://github.com/xnorpx/keeppeek/tree/main/examples/object_detection_service). The adapter uses `requirements-conformance.txt` and does not need Ultralytics or PyTorch. Add `--break-system-packages` on externally managed Homebrew or Debian Python interpreters.

macOS or Linux:

```sh
cd examples/object_detection_service
python3.12 -m pip install -r requirements-conformance.txt
python3.12 generate_protos.py
```

Windows PowerShell:

```powershell
cd examples\object_detection_service
python -m pip install -r requirements-conformance.txt
python .\generate_protos.py
```

`generate_protos.py` builds MIT-licensed Python protobuf bindings from `api/webrtc.proto` into `generated/webrtc_pb2.py` and `generated/webrtc_pb2.pyi`.

## 2. Supply your KeepPeek access key

Store only the Administrator access-key UUID in an owner-only file, or export `KEEPPEEK_ACCESS_KEY`. Never pass access keys in command arguments, URLs, or committed files. `KEEPPEEK_ACCESS_KEY` takes precedence over `KEEPPEEK_ACCESS_KEY_FILE`.

macOS or Linux:

```sh
chmod 600 "$HOME/.config/keeppeek/adapter-access-key"
export KEEPPEEK_ACCESS_KEY_FILE="$HOME/.config/keeppeek/adapter-access-key"
```

Windows PowerShell (restrict the file ACL to your user account):

```powershell
$env:KEEPPEEK_ACCESS_KEY_FILE = "$HOME\.keeppeek\adapter-access-key"
```

## 3. Run the adapter

Copy the camera's stable `source_id` from camera details (`/camera`). Both Blue Onyx and CodeProject.AI listen on `http://127.0.0.1:32168/v1/vision/detection` by default.

### Standard endpoint (Blue Onyx or CodeProject.AI)

macOS or Linux:

```sh
export KEEPPEEK_URL="http://127.0.0.1:8081"
export KEEPPEEK_SOURCE_ID="front-door"
export KEEPPEEK_DETECTOR_URL="http://127.0.0.1:32168"
python3.12 cpai_blue_onyx_adapter.py --stream sub --frame-step 15
```

Windows PowerShell:

```powershell
$env:KEEPPEEK_URL = "http://127.0.0.1:8081"
$env:KEEPPEEK_SOURCE_ID = "front-door"
$env:KEEPPEEK_DETECTOR_URL = "http://127.0.0.1:32168"
python .\cpai_blue_onyx_adapter.py --stream sub --frame-step 15
```

When `--detector-url` has no path, the adapter appends `/v1/vision/detection`. Pass a full URL such as `http://192.168.1.50:32168/detect` to target a different path.

### CodeProject.AI custom models

Pass `--custom-model` with a base `--detector-url` to post to `/v1/vision/custom/<model>` (for example `ipcam-general` or `ipcam-combined`):

```sh
python3.12 cpai_blue_onyx_adapter.py \
  --source-id driveway \
  --stream sub \
  --detector-url http://127.0.0.1:32168 \
  --custom-model ipcam-general \
  --frame-step 10
```

Run one adapter process per camera when monitoring multiple cameras.

## Configuration options

| CLI flag                     | Environment variable                | Default                  | Purpose                                                               |
| ---------------------------- | ----------------------------------- | ------------------------ | --------------------------------------------------------------------- |
| `--url`                      | `KEEPPEEK_URL`                      | `http://127.0.0.1:8081`  | KeepPeek HTTP or HTTPS server URL                                     |
| `--source-id`                | `KEEPPEEK_SOURCE_ID`                | Required                 | Stable KeepPeek camera `source_id`                                    |
| `--stream`                   | `KEEPPEEK_STREAM`                   | `auto`                   | Stream variant: `auto` (low quality), `sub`, or `main`                |
| `--detector-url`             | `KEEPPEEK_DETECTOR_URL`             | `http://127.0.0.1:32168` | CodeProject.AI or Blue Onyx base URL or full endpoint URL             |
| `--custom-model`             | `KEEPPEEK_CUSTOM_MODEL`             | Empty                    | CodeProject.AI custom model name under `/v1/vision/custom/<name>`     |
| `--frame-step`               | `KEEPPEEK_FRAME_STEP`               | `15`                     | Convert every Nth decoded frame to JPEG (`1`–`3600`)                  |
| `--jpeg-quality`             | `KEEPPEEK_JPEG_QUALITY`             | `4`                      | FFmpeg MJPEG quality scale (`2` highest quality, `31` smallest)       |
| `--confidence`               | `KEEPPEEK_CONFIDENCE`               | `0.5`                    | Minimum detection confidence (`0.0`–`1.0`)                            |
| `--cooldown-seconds`         | `KEEPPEEK_COOLDOWN_SECONDS`         | `5`                      | Minimum seconds between published events per object class             |
| `--detector-timeout-seconds` | `KEEPPEEK_DETECTOR_TIMEOUT_SECONDS` | `10`                     | HTTP timeout per detector request (`0.1`–`120` seconds)               |
| `--reconnect-delay-seconds`  | `KEEPPEEK_RECONNECT_DELAY_SECONDS`  | `2`                      | Wait interval before reconnecting after a lost KeepPeek session       |
| `--access-key-file`          | `KEEPPEEK_ACCESS_KEY_FILE`          | None                     | Owner-only file containing the KeepPeek Administrator access-key UUID |

## Sampling cadence, label mapping, and limits

- **Choosing `--frame-step`:** On a `15 fps` `sub` stream, `--frame-step 15` sends about `1` JPEG per second, and `--frame-step 5` sends about `3` JPEGs per second. Raise `--frame-step` or switch to `--stream sub` if CPU or GPU load climbs.
- **Label mapping:** KeepPeek external publication currently accepts `person` and `vehicle` events. The adapter maps `person` and `people` to `person`, and maps `bicycle`, `bus`, `car`, `motorbike`, `motorcycle`, `pickup`, `suv`, `truck`, `van`, and `vehicle` to `vehicle`. The adapter skips all other detector labels.
- **Per-class cooldown:** For each sampled JPEG, the adapter keeps the highest-confidence detection per class and suppresses duplicates for `--cooldown-seconds`.
- **Bounded memory:** The adapter caps the encoded stream queue at `64` frames / `8 MiB` and the pending JPEG queue at `1` frame / `8 MiB`. It caps the publication queue at `16` events / `16 KiB`, and caps each detector HTTP response at `1 MiB` and `256` predictions.

## Check detections in KeepPeek

After an eligible frame triggers a detection, adapter logs show:

```text
INFO subscribed source_id=front-door stream=sub codec=h264
INFO forwarding every 15 decoded frame(s) to http://127.0.0.1:32168/v1/vision/detection
INFO published detection event_id=<uuid> class=person confidence=0.912
```

Open **Events** (`/events`), select the camera and UTC date, and inspect the `person` or `vehicle` detection and bounding box. Select **Open at this moment** to jump to the matching footage in **Keep** (`/keep`).

## Troubleshooting

| Symptom                                | What to check                                                                                                                      |
| -------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `vision API request failed` or timeout | Check that CodeProject.AI or Blue Onyx is running on `--detector-url` and reachable from the adapter host.                         |
| `HTTP 404` from CodeProject.AI         | Check that you enabled the Object Detection module and that `--custom-model` matches an installed custom model name.               |
| `HTTP 401` or `403` from KeepPeek      | Check that `KEEPPEEK_ACCESS_KEY` or `KEEPPEEK_ACCESS_KEY_FILE` holds an active **Administrator** access key.                       |
| `ffmpeg was not found on PATH`         | Install FFmpeg (`brew install ffmpeg`, `apt install ffmpeg`, or `winget install Gyan.FFmpeg`) and open a new shell.                |
| Detections lag behind live video       | Increase `--frame-step`, switch to `--stream sub`, or check detector inference time (`inferenceMs`) in CodeProject.AI / Blue Onyx. |
| No events appear for dogs or packages  | KeepPeek external publication accepts `person` and `vehicle` today. The adapter skips other labels.                                |
