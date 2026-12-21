---
name: frigate-to-keeppeek-migration
description: "Migrate cameras, zones, masks, YOLO object detection, enrichments, MQTT, and alerts from Frigate NVR to KeepPeek without exposing plaintext credentials."
---

# Frigate to KeepPeek Migration

Use this skill to move an existing Frigate NVR deployment to KeepPeek and its external AI detection service. KeepPeek owns camera ingest, continuous or event recording, storage retention, live view, playback, MQTT, and alert rules. The external Python service owns YOLO inference, motion gating, masks, zones, tracking, snapshots, PTZ autotracking, and AI enrichments with zero latency impact on KeepPeek recording.

## 1. Safety and Credential Rules

1. Never paste, print, commit, or log Frigate RTSP passwords, MQTT passwords, Frigate+ tokens, or AI provider API keys.
2. Inspect Frigate configs with `--frigate-report`, which redacts URL credentials automatically.
3. Store all camera, MQTT, and webhook secrets in KeepPeek `secrets.toml` via `keeppeek secret set <KEY>` or the loopback MCP secret handoff.
4. Reference secrets only as `{secret:KEY}` or `{secret:KEY|url}` in KeepPeek `config.toml`.
5. Store the AI service access key in an owner-only file (`chmod 600` on Unix) or in `KEEPPEEK_ACCESS_KEY`.
6. Keep PTZ autotracking in `--ptz-mode mimic` until live tracking vectors pass review.

## 2. Frigate to KeepPeek Feature Map

| Frigate Setting or Feature                 | KeepPeek Equivalent                                                             | Owner                  |
| ------------------------------------------ | ------------------------------------------------------------------------------- | ---------------------- |
| `cameras`, `ffmpeg`, `go2rtc`              | Camera entries in `config.toml` (`reo-proto` or `retina` TCP)                   | KeepPeek               |
| `record`, `retain`                         | `[storage]` tiers and per-camera `recording_mode`                               | KeepPeek               |
| `mqtt`, Home Assistant entities            | Native MQTT forwarder and direct Home Assistant card                            | KeepPeek               |
| Alert webhooks and push alerts             | KeepPeek notification rules and Pushover/webhook actions                        | KeepPeek               |
| `detectors`, `model`, `detect`             | `object_detection_service.py` with `--auto-plan` or `--model`                   | External AI            |
| `motion`, motion `mask`                    | Pixel motion gate, motion masks, and lightning reset                            | External AI            |
| `objects.track`, `objects.filters`, `mask` | Label allowlist, area/ratio/score filters, and bottom-center object masks       | External AI            |
| `zones`, `required_zones`, `inertia`       | Polygon zones mapped to KeepPeek `Event.zone` and `entered_zones`               | External AI            |
| `detect.stationary`                        | Multi-object tracker with stationary suppression and motion wake                | External AI            |
| `snapshots`                                | Two-phase atomic JPEG snapshots (`--snapshots`) with event revisions            | External AI            |
| `onvif.autotracking`                       | WebRTC `PtzCommand` tracking with `return_preset` and timeout                   | External AI            |
| `bird_classification` / custom classifiers | Secondary Ultralytics `-cls` crop classifier (`--cls-model`)                    | External AI            |
| `face_recognition`                         | Local faces gallery (`--faces-dir`) indexed via `EVENT_SEARCH_FIELD_FACE_NAME`  | External AI            |
| `lpr`                                      | Vehicle crop OCR (`--enable-lpr`) indexed in event text and payload             | External AI            |
| `semantic_search`                          | Embeddings pushed to KeepPeek `SetEventSearchEmbedding` (`--semantic-provider`) | External AI + KeepPeek |
| `genai` descriptions                       | Ollama, OpenAI-compatible, or Gemini vision summaries (`--genai-provider`)      | External AI            |
| `audio` events                             | WebRTC `MEDIA_KIND_AUDIO` trigger publishing KeepPeek `sound` events            | External AI            |

## 3. Export and Inspect the Frigate Configuration

Generate a secret-redacted inventory from the user's existing Frigate `config.yml`:

```sh
cd examples/object_detection_service
python3.12 object_detection_service.py \
  --frigate-config /path/to/frigate/config.yml \
  --frigate-report
```

Review the JSON output with the user:

- Verify each `frigate_name`, detect resolution, detect FPS, tracked labels, zones, and `required_zones`.
- Note which cameras enable PTZ autotracking or audio triggers.
- Note which enrichments (`bird_classification`, `face_recognition`, `lpr`, `semantic_search`, `genai`) are active.

## 4. Onboard Cameras and Recording in KeepPeek

1. Follow `keeppeek-mcp` or `keeppeek-camera-setup` to add each Frigate camera to KeepPeek with `{secret:KEY}` credentials.
2. Keep both `main` and `sub` streams enabled in KeepPeek so recording uses `main` while AI detection uses `sub`.
3. Match each camera's KeepPeek `source_id` to the Frigate camera name or prepare a mapping for the AI config.
4. Set `[storage]` retention and per-camera `recording_mode` (`continuous`, `event_only`, or `event_boost`) in KeepPeek.
5. Verify each camera shows `live` video in **Peek** and finalizes MP4 segments in **Keep** before starting AI inference.

## 5. Auto-Plan Streams and YOLO Models

Create one dedicated named **Administrator** credential in KeepPeek **Settings -> Access** for the AI service. Save only the UUID into an owner-only file:

```sh
mkdir -p "$HOME/.config/keeppeek"
chmod 600 "$HOME/.config/keeppeek/ai-access-key"
export KEEPPEEK_ACCESS_KEY_FILE="$HOME/.config/keeppeek/ai-access-key"
export KEEPPEEK_URL="http://127.0.0.1:8081"
```

Run the auto-planner to inspect KeepPeek `ServerCapabilities` and local GPU/CPU hardware without starting inference:

```sh
cd examples/object_detection_service
python3.12 object_detection_service.py --auto-plan --plan-only
```

Verify the generated plan:

- Verify each online camera picks `sub` for continuous detection and `camera_snapshot` when `main` has higher resolution.
- Verify privacy-active and offline cameras appear as skipped rather than failing startup.
- Verify the selected YOLO model (`yolo11n.pt`, `yolo11s.pt`, `yolo11m.pt`, or custom `yolo26*`, `yolov9*`, `yoloworld`, `yoloe`, `rtdetr`, `nas`, `.onnx`, OpenVINO, TensorRT, or CoreML weights) matches the host hardware.

## 6. Start the Frigate-Parity AI Service

Install Python 3.12 dependencies directly into the interpreter (never create a virtual environment) and generate MIT protobuf bindings:

```sh
cd examples/object_detection_service
python3.12 -m pip install -r requirements.txt
python3.12 generate_protos.py
```

### Option A: Run directly from Frigate `config.yml`

```sh
python3.12 object_detection_service.py \
  --url "$KEEPPEEK_URL" \
  --frigate-config /path/to/frigate/config.yml \
  --auto-plan \
  --snapshots
```

### Option B: Run auto-planned across all KeepPeek cameras with custom YOLO models

Use any supported Ultralytics model family or open-vocabulary prompt:

```sh
# Standard YOLO (v8, v9, v10, 11, 12, 26) across all cameras with tracking, motion gate, and snapshots
python3.12 object_detection_service.py \
  --url "$KEEPPEEK_URL" \
  --all-cameras \
  --model yolo26s.pt \
  --motion-gate \
  --track \
  --snapshots

# Open-vocabulary YOLOWorld or YOLOE with custom classes
python3.12 object_detection_service.py \
  --url "$KEEPPEEK_URL" \
  --all-cameras \
  --model yoloe-11s-seg.pt \
  --model-family yoloe \
  --classes "person,car,delivery package,dog,cat" \
  --track \
  --snapshots
```

### Option C: Enable Frigate 0.15-0.17 Enrichments

Combine any optional enrichments via CLI flags or `--config`:

- **Bird or custom crop classification:** `--cls-model yolo11n-cls.pt`
- **Face recognition:** `--faces-dir /path/to/faces` (one folder per person name containing reference JPEGs)
- **License plate recognition (LPR):** `--enable-lpr` (paired with a vision GenAI provider for OCR)
- **GenAI descriptions (Ollama, OpenAI-compatible, or Gemini):** `--genai-provider ollama --genai-url http://127.0.0.1:11434 --genai-model qwen3-vl:8b`
- **Semantic search embeddings:** `--semantic-provider ollama --semantic-url http://127.0.0.1:11434 --semantic-model nomic-embed-text` (or `--semantic-provider local_histogram` for zero-server local visual vectors)
- **Audio triggers:** `--enable-audio --audio-min-db -32`
- **PTZ autotracking with return preset:** `--ptz-mode mimic --ptz-return-preset 1 --ptz-return-timeout-seconds 15` (switch to `--ptz-mode live` only after verifying dry-run logs)

## 7. Verify Events, Alerts, and Cutover

1. Open KeepPeek **Events** (`/events`) and verify committed `person`, `vehicle`, `animal`, `package`, `motion`, or `sound` events appear with snapshots, bounding boxes, and `zone` labels.
2. Test **Advanced search** for zones, object classes, face names, GenAI text descriptions, and hybrid semantic ranking.
3. Configure KeepPeek MQTT forwarding and notification rules to replace Frigate MQTT topics and Home Assistant alert automations.
4. Watch camera connection health in KeepPeek while Frigate and KeepPeek overlap. Stop Frigate if any camera hits its concurrent RTSP session limit.
5. After 24 hours of verified recordings, events, and alerts in KeepPeek, disable the Frigate container and revoke any temporary migration tokens.

## 8. Export This Skill From Any KeepPeek Binary

```sh
keeppeek mcp skill --list
keeppeek mcp skill frigate-to-keeppeek-migration --output ./skills/frigate-to-keeppeek-migration
```
