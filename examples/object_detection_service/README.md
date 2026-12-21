<!-- SPDX-License-Identifier: AGPL-3.0-only -->

# KeepPeek object-detection service example

A small Python 3.12 reference service showing how an external process authenticates to KeepPeek, subscribes to encoded H.264 or H.265 video over WebRTC, decodes selected keyframes with `ffmpeg`, runs Ultralytics inference, and publishes bounded `person` or `vehicle` events through KeepPeek's protobuf API.

> **Scope:** This example is for demonstration and CI only. It is **not production-ready**, is **not a supported detector product**, and intentionally **will not evolve into a mature object-detection service**. KeepPeek owns and hardens the public integration API; detector products and model hosting remain independent of this repository.

## Run in 5 minutes

### 1. Check prerequisites

- **Python 3.12 or newer** (CI reads the pinned 3.12 baseline from `.python-version`).
- **FFmpeg** on `PATH` (`ffmpeg -version`). The service checks `ffmpeg -version` before contacting KeepPeek and never downloads or bundles FFmpeg.
- **KeepPeek** advertising `keeppeek.event-publication.v1`, with at least one online H.264 or H.265 camera (`main` or `sub` variant) and a KeepPeek access key.

Install FFmpeg if needed:

```sh
# macOS (Homebrew)
brew install ffmpeg

# Debian / Ubuntu, Fedora, or Arch Linux
sudo apt install ffmpeg
# sudo dnf install ffmpeg
# sudo pacman -S ffmpeg
```

```powershell
# Windows PowerShell (WinGet or Chocolatey)
winget install Gyan.FFmpeg
# Or: choco install ffmpeg
```

Verify FFmpeg independently with `ffmpeg -version`.

### 2. Install Python dependencies and generate protobuf bindings

Run these commands from `examples/object_detection_service`. This repository does not use Python virtual environments; install directly into the Python 3.12 interpreter (add `--break-system-packages` on externally managed Homebrew or Debian interpreters).

macOS or Linux:

```sh
cd examples/object_detection_service
python3.12 -m pip install -r requirements.txt
python3.12 generate_protos.py
```

Windows PowerShell:

```powershell
cd examples\object_detection_service
py -3.12 -m pip install -r requirements.txt
py -3.12 generate_protos.py
```

`generate_protos.py` deterministically compiles `../../api/webrtc.proto` into `generated/webrtc_pb2.py` and `generated/webrtc_pb2.pyi` (each marked `SPDX-License-Identifier: MIT`). Do not create handwritten copies of the wire messages.

### 3. Supply your KeepPeek access key safely

Never place access keys in shell history, example command lines, or committed files. Store only the access-key UUID (trailing newline optional) in an owner-only file, or load it from that file into `KEEPPEEK_ACCESS_KEY` (`KEEPPEEK_ACCESS_KEY` takes precedence over `KEEPPEEK_ACCESS_KEY_FILE`).

macOS or Linux:

```sh
chmod 600 "$HOME/.config/keeppeek/object-detector-access-key"
export KEEPPEEK_ACCESS_KEY_FILE="$HOME/.config/keeppeek/object-detector-access-key"
# Or load into the environment:
# export KEEPPEEK_ACCESS_KEY="$(cat "$HOME/.config/keeppeek/object-detector-access-key")"
```

Windows PowerShell (restrict the file ACL to the current owner):

```powershell
$env:KEEPPEEK_ACCESS_KEY_FILE = "$HOME\.keeppeek\object-detector-access-key"
# Or:
# $env:KEEPPEEK_ACCESS_KEY = Get-Content "$HOME\.keeppeek\object-detector-access-key" -Raw
```

Non-secret settings also accept `KEEPPEEK_URL`, `KEEPPEEK_SOURCE_ID`, `KEEPPEEK_STREAM`, `KEEPPEEK_MODEL`, `KEEPPEEK_CONFIDENCE`, `KEEPPEEK_COOLDOWN_SECONDS`, and `KEEPPEEK_INFERENCE_FPS`.

### 4. Start the detector against an online camera

Find the camera's stable source ID in KeepPeek's Cameras UI. The source must be online and advertise an RTP H.264 or H.265 video variant plus the `person` or `vehicle` event type.

macOS or Linux:

```sh
export KEEPPEEK_URL="http://127.0.0.1:8081"
export KEEPPEEK_SOURCE_ID="front-door"
python3.12 object_detection_service.py --stream sub --model yolo11n.pt
```

Windows PowerShell:

```powershell
$env:KEEPPEEK_URL = "http://127.0.0.1:8081"
$env:KEEPPEEK_SOURCE_ID = "front-door"
py -3.12 .\object_detection_service.py --stream sub --model yolo11n.pt
```

The default `ultralytics` detector loads `yolo11n.pt` only after KeepPeek authentication, capability validation, and media-subscription acceptance succeed. If the weights are absent, Ultralytics downloads them into its cache. Review the current [Ultralytics licensing documentation](https://www.ultralytics.com/license) (AGPL-3.0 / enterprise options) before use; KeepPeek does not distribute or cache model weights.

To test the pipeline without downloading weights (tests and CI only), run the deterministic fake detector:

```sh
python3.12 object_detection_service.py --source-id front-door --stream sub --detector fake
```

```powershell
py -3.12 .\object_detection_service.py --source-id front-door --stream sub --detector fake
```

### 5. Verify output and published events

After an eligible keyframe, normal logs look like:

```text
INFO subscribed source_id=front-door stream=sub codec=h264
INFO loading Ultralytics model yolo11n.pt
INFO published detection event_id=<uuid> class=person confidence=0.912
```

Open KeepPeek's **Events** page and select the source and current UTC day. Published results appear as `person` or `vehicle` events with:

- stable source ID and selected `main` or `sub` stream identity;
- the camera frame's source timestamp;
- revision `1` and a globally unique event ID;
- normalized `x`, `y`, `width`, and `height` bounding-box values and confidence in `0..1`;
- `keeppeek` origin and structured object-class/model metadata on the wire.

The service keeps the highest-confidence detection per class and applies a 5-second default per-class cooldown. Retries reuse the exact event ID and revision so KeepPeek handles retries idempotently.

### Opt-in PTZ tracking (dry-run `mimic` and `live`)

PTZ tracking is **`off` by default** so no physical camera moves unless you opt in. Test tracking vectors safely without moving hardware using `mimic` mode:

```sh
python3.12 object_detection_service.py --source-id front-door --stream sub --ptz-mode mimic
```

Switch to `--ptz-mode live` on a camera advertising continuous PTZ to send bounded move pulses (`--ptz-step-ms 50..1000`, default `250`) followed by mandatory `PtzStop` commands over KeepPeek's MIT-licensed WebRTC `PtzCommand` contract. Tune `--ptz-deadzone` (`0.05..0.45`, default `0.15`), `--ptz-speed` (`0.1..1.0`, default `0.4`), `--ptz-cooldown-seconds` (`0.5..30.0`, default `1.5`), `--ptz-target-class` (`person|vehicle|any`, default `person`), `--ptz-return-preset`, and `--ptz-return-timeout-seconds`, or set matching `KEEPPEEK_PTZ_*` environment variables.

### Multi-camera auto-planner, all YOLO families, and Frigate parity

Inspect all online KeepPeek cameras and select streams (`sub`/`main`/`audio`), hardware device (`cuda`/`mps`/`cpu`), YOLO model size, and per-camera FPS automatically:

```sh
python3.12 object_detection_service.py --auto-plan --plan-only
python3.12 object_detection_service.py --all-cameras --auto-plan --motion-gate --track --snapshots
```

Supported Ultralytics model families and tasks:

- `yolo` (YOLOv3, v5, v6, v8, v9, v10, YOLO11, YOLO12, YOLO26 across `detect`, `segment`, `pose`, `obb`, `classify`, plus `.onnx`, OpenVINO, TensorRT, CoreML, TFLite, and NCNN exports)
- `yoloworld` and `yoloe` with open-vocabulary prompts (`--classes "person,car,delivery package,dog"`)
- `rtdetr` and `nas` (`--model-family rtdetr|nas`)

Import an existing Frigate `config.yml` directly (including zones, motion/object masks, per-object filters, stationary suppression, PTZ autotracking, audio, bird/custom classification, face recognition, LPR, semantic search, and GenAI) or export a redacted migration report:

```sh
python3.12 object_detection_service.py --frigate-config /path/to/frigate/config.yml --frigate-report
python3.12 object_detection_service.py --frigate-config /path/to/frigate/config.yml --auto-plan --snapshots
```

For full migration guidance, export the bundled `frigate-to-keeppeek-migration` skill with `keeppeek mcp skill frigate-to-keeppeek-migration`.

## Latency impact & bounded processing

Running external inference adds **`0 ms`** to KeepPeek's recording or live-wall path: KeepPeek forwards encoded H.264/H.265 packets without decoding video in the core server, and bounded drop-oldest queues keep alert latency flat on slower hosts.

![Zero recording impact and sidecar isolation](../../book/src/images/external-analysis/01-recording-vs-ai-isolation.png)

![End-to-end Python AI detection latency and RTT waterfall](../../book/src/images/external-analysis/02-ai-latency-waterfall.png)

![Bounded drop-oldest queues versus unbounded backlog](../../book/src/images/external-analysis/03-bounded-queue-backpressure.png)

The service favors recent evidence over backlog:

- encoded queue: `4` frames and `8 MiB`;
- decoded/inference queue: `1` frame and `24 MiB`;
- publication queue: `16` events and `16 KiB`;
- single encoded frame: at most `8 MiB` and `1024` RTP packets.

When a limit is reached, the oldest queued work is dropped first. Only eligible keyframes are decoded, at most at the configured inference FPS. Session loss deactivates the pipeline immediately, clears all three queues and partial fragments, and discards results from the old session generation until a fresh authenticated session and subscription succeed.

## Troubleshooting

- **`ffmpeg` not found or `ffmpeg -version` failed:** Install FFmpeg using the commands above, open a new shell, and verify `ffmpeg -version`. There is no Python decoder fallback.
- **Unable to connect or HTTP `401`/`403`:** Check `KEEPPEEK_URL`, confirm KeepPeek is running, and replace the access key without printing it. Access keys, SDP bodies, input frames, and attachment bytes are never logged.
- **Missing capability:** Update and restart KeepPeek so it advertises `keeppeek.event-publication.v1`.
- **Source unknown or offline:** Use the stable source ID shown in KeepPeek and wait for the camera's source session and video variants to come online.
- **Subscription rejected:** Confirm the requested `main` or `sub` variant exists and uses H.264 or H.265, or pass `--stream auto` to pick KeepPeek's low variant.
- **FFmpeg rejects a camera keyframe:** Check the camera codec and keyframe interval. Malformed RTP-reassembled Annex-B access units are discarded; stale delta frames are never queued.
- **Model load fails:** KeepPeek media ingest, recording, live view, and playback continue unaffected. Check Ultralytics compatibility and weight licensing, then restart the service.

---

## Vendor-neutral conformance & CI harness

This section covers automated unit tests, static checks, the zero-model vendor-neutral conformance harness, and the opt-in real-Ultralytics end-to-end suite used by KeepPeek CI.

### Unit tests and static checks

The default test suite uses repository H.264 and H.265 fixtures, external `ffmpeg`, and the deterministic fake detector—no physical camera, GPU, cloud service, model download, or access key is required.

macOS or Linux:

```sh
python3.12 generate_protos.py
python3.12 -m pytest -q
python3.12 -m mypy --strict
python3.12 -m black --check .
python3.12 -m ruff check .
python3.12 -m ruff format --check .
```

Windows PowerShell:

```powershell
py -3.12 .\generate_protos.py
py -3.12 -m pytest -q
py -3.12 -m mypy --strict
py -3.12 -m black --check .
py -3.12 -m ruff check .
py -3.12 -m ruff format --check .
```

Apply formatting with `python3.12 -m black .` or the repository-level `./scripts/fix.sh` / `.\scripts\fix.bat`.

### Zero-model vendor-neutral conformance test

The finite conformance client (`conformance_client.py`) uses only KeepPeek's public HTTP, SDP, and protobuf contracts. It consumes two 640×360 low-bandwidth streams (one H.264, one H.265), decodes one keyframe from each, opens one bounded main-stream subscription on a deterministic fake detection to capture a timestamped 3840×2160 JPEG, and closes that high-quality path after atomic publication.

The process test verifies source, stream, timestamp, class, confidence, bounding box, revision, structured payload, attachment descriptor, and exact JPEG bytes across live fanout, stored search, and the production Events UI. It also tests advancing live video, decoded stored playback, recording growth while another client withholds events, force-kill isolation, fresh two-codec reconnect, fixed-cardinality metrics, and zero credential/media/SDP disclosure in diagnostics and generated bindings.

Build the two local binaries from the repository root (on macOS, pass `--features keeppeek/macos-test-aws-crypto`; omit that flag on Linux):

```sh
cargo build --locked -p keeppeek -p test-camera \
  --bin keeppeek --bin test_camera \
  --features keeppeek/macos-test-aws-crypto
```

Run the conformance test (requires no camera, GPU, model, cloud service, or user secret):

```sh
cd examples/object_detection_service
KEEPPEEK_RUN_EXTERNAL_CONFORMANCE=1 \
  KEEPPEEK_CONFORMANCE_KEEPPEEK_BIN="$PWD/../../target/debug/keeppeek" \
  KEEPPEEK_CONFORMANCE_CAMERA_BIN="$PWD/../../target/debug/test_camera" \
  python3.12 -m pytest -q tests/test_e2e.py -k two_stream_no_model
```

### Opt-in real Ultralytics integration (CI flow)

The full integration uses Intel's CC-BY-4.0 `person-bicycle-car-detection.mp4`, the repository fixture-camera server, KeepPeek, `aiortc`, FFmpeg, real Ultralytics inference, and an isolated catalog. Keep the upstream `LICENSE` and `README.md` in `data/sample-videos`; see [`data/README.md`](../../data/README.md) for the pinned commit, attribution, hashes, and clone command.

1. Run the opt-in model unit test from `target/` (downloads `yolo11n.pt` into ignored build output):

   ```sh
   cd target
   PYTHONPATH=../examples/object_detection_service \
     KEEPPEEK_RUN_ULTRALYTICS=1 \
     python3.12 -m pytest -q \
     ../examples/object_detection_service/tests/test_detection_pipeline.py \
     -k real_ultralytics
   cd ..
   ```

2. Run the full real-process integration from the repository root:

   ```sh
   cargo build --locked -p keeppeek -p test-camera --bin keeppeek --bin test_camera
   cd examples/object_detection_service
   KEEPPEEK_RUN_OBJECT_DETECTION_E2E=1 \
     KEEPPEEK_E2E_MODEL="$PWD/../../target/yolo11n.pt" \
     python3.12 -m pytest -q tests/test_e2e.py
   ```

The suite uses a fixed synthetic test UUID and loopback processes, requires a real `person` or normalized `vehicle` detection, checks persisted metadata and bounding boxes, and verifies camera ingress stays healthy after the service stops.

## Licensing

The handwritten example and conformance client in this directory are **`AGPL-3.0-only`**; see [LICENSE](LICENSE) and the repository root [LICENSE](../../LICENSE). This directory is a reference implementation, not a client SDK.

The public API definitions under [`api/`](../../api/README.md) are separately **`MIT`**-licensed. Independent implementations that generate bindings solely from `api/` remain under the MIT API terms and do not inherit the server or example AGPL license.
