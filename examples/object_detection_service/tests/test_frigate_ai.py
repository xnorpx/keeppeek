# SPDX-License-Identifier: AGPL-3.0-only
"""Unit tests for YOLO model families, auto-planner, Frigate CV, enrichments, and importer."""

from __future__ import annotations

import asyncio
import json
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Any

import cv2
import numpy as np
import pytest

from detection_pipeline import Detection, DetectionPipeline, build_detection_event, verify_ffmpeg
from enrichments import (
    AudioConfig,
    AudioEventMonitor,
    ClassifierConfig,
    CropClassifier,
    EnrichmentConfig,
    EnrichmentEngine,
    FaceConfig,
    FaceRecognizer,
    SemanticSearchConfig,
    compute_local_visual_embedding,
    extract_plate_candidate,
)
from frigate_config import load_frigate_config, load_native_ai_config, redact_url
from frigate_cv import (
    MotionConfig,
    MotionDetector,
    ObjectFilterConfig,
    ObjectTracker,
    StationaryConfig,
    TrackerConfig,
    ZoneConfig,
    parse_frigate_polygon,
    point_in_polygon,
)
from generated import webrtc_pb2 as pb
from keeppeek_client import PtzCapabilities, local_network_hostname
from object_detection_service import main, parse_args
from ptz_tracker import PtzTracker, PtzTrackerConfig
from yolo_models import (
    HardwareProfile,
    ModelSpec,
    RawDetection,
    UniversalYoloDetector,
    detect_model_family,
    plan_cameras,
    resolve_event_type,
)


@dataclass
class _FakeTensor:
    values: list[Any]

    def tolist(self) -> list[Any]:
        return self.values


@dataclass
class _FakeBoxes:
    cls: _FakeTensor
    conf: _FakeTensor
    xyxy: _FakeTensor


@dataclass
class _FakeObb:
    cls: _FakeTensor
    conf: _FakeTensor
    xyxyxyxy: _FakeTensor


@dataclass
class _FakeProbs:
    top1: int
    top1conf: float


@dataclass
class _FakeResult:
    names: dict[int, str]
    boxes: _FakeBoxes | None = None
    obb: _FakeObb | None = None
    probs: _FakeProbs | None = None
    masks: object | None = None
    keypoints: object | None = None


class _FakeUltralyticsModel:
    def __init__(self, results: list[_FakeResult]) -> None:
        self._results = results
        self.last_kwargs: dict[str, object] = {}

    def predict(self, **kwargs: object) -> list[_FakeResult]:
        self.last_kwargs = dict(kwargs)
        return self._results


def _sample_capabilities() -> pb.ServerCapabilities:
    return pb.ServerCapabilities(
        capability_ids=[
            "keeppeek.event-publication.v1",
            "keeppeek.event-search.semantic.v1",
        ],
        cameras=[
            pb.CameraInfo(
                source_id="front-door",
                display_name="Front Door",
                ptz=pb.PtzCapability(supported=True, continuous=True, presets=True),
            ),
            pb.CameraInfo(
                source_id="driveway",
                display_name="Driveway",
            ),
            pb.CameraInfo(
                source_id="bedroom",
                display_name="Bedroom",
                privacy=pb.PrivacyStatus(active=True),
            ),
            pb.CameraInfo(
                source_id="offline-cam",
                display_name="Offline Cam",
            ),
        ],
        source_sessions=[
            pb.SourceSession(
                source_session_id="sess-front",
                source_id="front-door",
                display_name="Front Door",
                video=pb.MediaStreamCapability(
                    variants=[
                        pb.MediaVariantCapability(
                            variant_id="sub",
                            codec=pb.CodecDescriptor(name="h264"),
                            format=pb.MediaDataFormat(
                                video=pb.VideoDataFormat(width=640, height=360)
                            ),
                            delivery_transports=[pb.DELIVERY_TRANSPORT_RTP],
                        ),
                        pb.MediaVariantCapability(
                            variant_id="main",
                            codec=pb.CodecDescriptor(name="h265"),
                            format=pb.MediaDataFormat(
                                video=pb.VideoDataFormat(width=3840, height=2160)
                            ),
                            delivery_transports=[pb.DELIVERY_TRANSPORT_RTP],
                        ),
                    ]
                ),
                audio=pb.MediaStreamCapability(
                    variants=[
                        pb.MediaVariantCapability(
                            variant_id="main",
                            codec=pb.CodecDescriptor(name="aac"),
                            format=pb.MediaDataFormat(
                                audio=pb.AudioDataFormat(sample_rate_hz=16000, channel_count=1)
                            ),
                            delivery_transports=[pb.DELIVERY_TRANSPORT_RELIABLE_DATA],
                        )
                    ]
                ),
                event_types=[
                    pb.EventType(event_type="person"),
                    pb.EventType(event_type="vehicle"),
                    pb.EventType(event_type="animal"),
                    pb.EventType(event_type="package"),
                    pb.EventType(event_type="motion"),
                    pb.EventType(event_type="sound"),
                ],
            ),
            pb.SourceSession(
                source_session_id="sess-drive",
                source_id="driveway",
                display_name="Driveway",
                video=pb.MediaStreamCapability(
                    variants=[
                        pb.MediaVariantCapability(
                            variant_id="main",
                            codec=pb.CodecDescriptor(name="h264"),
                            format=pb.MediaDataFormat(
                                video=pb.VideoDataFormat(width=1920, height=1080)
                            ),
                            delivery_transports=[pb.DELIVERY_TRANSPORT_RTP],
                        )
                    ]
                ),
                event_types=[
                    pb.EventType(event_type="person"),
                    pb.EventType(event_type="vehicle"),
                ],
            ),
        ],
    )


def test_yolo_family_detection_and_event_type_resolution() -> None:
    assert detect_model_family("yolo11n.pt") == "yolo"
    assert detect_model_family("yolo26m.pt") == "yolo"
    assert detect_model_family("yolov9s.onnx") == "yolo"
    assert detect_model_family("yolov8s-worldv2.pt") == "yoloworld"
    assert detect_model_family("yoloe-11s-seg.pt") == "yoloe"
    assert detect_model_family("rtdetr-l.pt") == "rtdetr"
    assert detect_model_family("yolo_nas_s.pt") == "nas"
    assert detect_model_family("custom.onnx", "yoloe") == "yoloe"

    assert resolve_event_type("person") == "person"
    assert resolve_event_type("car") == "vehicle"
    assert resolve_event_type("dog") == "animal"
    assert resolve_event_type("bird") == "animal"
    assert resolve_event_type("backpack") == "package"
    assert resolve_event_type("bark") == "sound"
    assert resolve_event_type("dog", allowed_event_types=("person", "vehicle")) is None
    assert resolve_event_type("custom_drone", custom_map={"custom_drone": "vehicle"}) == "vehicle"


def test_universal_yolo_detector_supports_detect_obb_and_classify_outputs() -> None:
    image = np.zeros((100, 200, 3), dtype=np.uint8)

    detect_model = _FakeUltralyticsModel(
        [
            _FakeResult(
                names={0: "person", 16: "dog", 99: "toaster"},
                boxes=_FakeBoxes(
                    cls=_FakeTensor([0.0, 16.0, 99.0]),
                    conf=_FakeTensor([0.92, 0.81, 0.99]),
                    xyxy=_FakeTensor([[20, 10, 100, 90], [100, 20, 180, 80], [0, 0, 10, 10]]),
                ),
                masks=object(),
            )
        ]
    )
    detector = UniversalYoloDetector(
        ModelSpec(model="yolo26n-seg.pt", device="cpu"), model_instance=detect_model
    )
    dets = detector.detect(image)
    assert len(dets) == 2
    assert dets[0].event_type == "person"
    assert dets[0].attributes["task"] == "segment"
    assert dets[1].event_type == "animal"
    assert dets[1].raw_label == "dog"

    obb_model = _FakeUltralyticsModel(
        [
            _FakeResult(
                names={2: "car"},
                obb=_FakeObb(
                    cls=_FakeTensor([2.0]),
                    conf=_FakeTensor([0.88]),
                    xyxyxyxy=_FakeTensor([[[20, 20], [120, 20], [120, 80], [20, 80]]]),
                ),
            )
        ]
    )
    obb_det = UniversalYoloDetector(
        ModelSpec(model="yolo11s-obb.pt", device="cpu"), model_instance=obb_model
    )
    obb_results = obb_det.detect(image)
    assert len(obb_results) == 1
    assert obb_results[0].event_type == "vehicle"
    assert obb_results[0].attributes["task"] == "obb"
    assert obb_results[0].bounding_box == pytest.approx((0.1, 0.2, 0.5, 0.6))

    cls_model = _FakeUltralyticsModel([_FakeResult(names={7: "bird"}, probs=_FakeProbs(7, 0.94))])
    cls_det = UniversalYoloDetector(
        ModelSpec(model="yolo11n-cls.pt", device="cpu"), model_instance=cls_model
    )
    cls_crop = cls_det.classify_crop(image)
    assert cls_crop is not None
    assert cls_crop[0] == "bird"
    assert cls_crop[1] == pytest.approx(0.94)
    cls_results = cls_det.detect(image)
    assert len(cls_results) == 1
    assert cls_results[0].event_type == "animal"
    assert cls_results[0].attributes["task"] == "classify"


def test_auto_planner_selects_streams_models_and_skips_privacy_or_offline_cameras() -> None:
    caps = _sample_capabilities()
    gpu_hw = HardwareProfile("cuda:0", "cuda_high", 16, "RTX 4090", 24.0)
    plan = plan_cameras(caps, hardware=gpu_hw, want_audio=True, want_high_res_snapshots=True)

    assert plan.recommended_model == "yolo11m.pt"
    assert plan.recommended_device == "cuda:0"
    assert len(plan.active_cameras) == 2

    by_id = {cam.source_id: cam for cam in plan.cameras}
    assert by_id["front-door"].detect_stream == "sub"
    assert by_id["front-door"].snapshot_strategy == "camera_snapshot"
    assert by_id["front-door"].audio_enabled is True
    assert by_id["front-door"].ptz_continuous is True
    assert by_id["driveway"].detect_stream == "main"
    assert by_id["driveway"].snapshot_strategy == "detect_frame"
    assert by_id["bedroom"].skipped_reason == "privacy_active"
    assert by_id["offline-cam"].skipped_reason == "offline"

    cpu_hw = HardwareProfile("cpu", "cpu_low", 4)
    cpu_plan = plan_cameras(caps, hardware=cpu_hw)
    assert cpu_plan.recommended_model == "yolo11n.pt"
    assert cpu_plan.active_cameras[0].imgsz == 480
    assert cpu_plan.active_cameras[0].inference_fps <= 1.0


def test_motion_detector_masks_and_lightning_reset() -> None:
    mask = parse_frigate_polygon("0.0,0.0,0.5,0.0,0.5,1.0,0.0,1.0")
    detector = MotionDetector(
        MotionConfig(
            enabled=True, threshold=20, contour_area=50, improve_contrast=False, masks=(mask,)
        )
    )
    base = np.full((120, 200, 3), 80, dtype=np.uint8)
    first = detector.detect(base)
    assert first.has_motion is True

    masked_change = base.copy()
    masked_change[20:80, 10:60] = 250
    second = detector.detect(masked_change)
    assert second.has_motion is False

    unmasked_change = base.copy()
    unmasked_change[20:80, 130:180] = 250
    third = detector.detect(unmasked_change)
    assert third.has_motion is True
    assert len(third.motion_boxes) >= 1

    flash = np.full((120, 200, 3), 255, dtype=np.uint8)
    fourth = detector.detect(flash)
    assert fourth.lightning_reset is True
    assert fourth.has_motion is False


def test_object_tracker_filters_zones_stationary_and_lifecycle() -> None:
    porch = ZoneConfig(
        name="porch",
        polygon=parse_frigate_polygon("0.4,0.4,1.0,0.4,1.0,1.0,0.4,1.0"),
        objects=("person",),
        inertia=2,
    )
    sky_mask = parse_frigate_polygon("0.0,0.0,1.0,0.0,1.0,0.2,0.0,0.2")
    tracker = ObjectTracker(
        TrackerConfig(
            max_disappeared_frames=2,
            required_zones=("porch",),
            stationary=StationaryConfig(enabled=True, threshold=2, interval=5),
            default_filter=ObjectFilterConfig(
                min_area=0.01, max_area=0.9, min_score=0.4, threshold=0.6, masks=(sky_mask,)
            ),
            zones=(porch,),
        )
    )
    t0 = datetime(2026, 12, 20, 12, 0, 0, tzinfo=UTC)
    masked_det = RawDetection("person", "person", 0.95, (0.5, 0.0, 0.1, 0.1), {})
    assert tracker.update([masked_det], t0) == []

    porch_det = RawDetection("person", "person", 0.85, (0.55, 0.45, 0.2, 0.4), {})
    # Inertia=2: frame 1 does not publish yet.
    assert tracker.update([porch_det], t0 + timedelta(seconds=1)) == []
    created = tracker.update([porch_det], t0 + timedelta(seconds=2))
    assert len(created) == 1
    assert created[0].action == "create"
    assert created[0].track.entered_zones == ("porch",)
    assert created[0].track.revision == 1

    # Stationary after 2 frames without movement suppresses duplicate updates and keeps track.
    assert tracker.update([porch_det], t0 + timedelta(seconds=3)) == []
    assert tracker.active_tracks[0].stationary is True
    assert tracker.update([], t0 + timedelta(seconds=4)) == []
    assert len(tracker.active_tracks) == 1

    # Overlapping motion wakes stationary track, then disappearance closes event.
    assert tracker.update([], t0 + timedelta(seconds=5), motion_boxes=((0.5, 0.4, 0.3, 0.5),)) == []
    ended = tracker.update([], t0 + timedelta(seconds=6), motion_boxes=((0.5, 0.4, 0.3, 0.5),))
    assert len(ended) == 1
    assert ended[0].action == "end"
    assert ended[0].track.revision == 2


def test_enrichments_face_plate_classifier_embedding_and_audio(tmp_path: Path) -> None:
    alice_dir = tmp_path / "faces" / "Alice"
    alice_dir.mkdir(parents=True)
    face_img = np.zeros((64, 64, 3), dtype=np.uint8)
    cv2.circle(face_img, (32, 32), 20, (220, 180, 150), -1)
    cv2.circle(face_img, (24, 26), 3, (20, 20, 20), -1)
    cv2.circle(face_img, (40, 26), 3, (20, 20, 20), -1)
    cv2.imwrite(str(alice_dir / "ref.jpg"), cv2.cvtColor(face_img, cv2.COLOR_RGB2BGR))

    recognizer = FaceRecognizer(
        FaceConfig(enabled=True, faces_dir=tmp_path / "faces", recognition_threshold=0.8)
    )
    assert recognizer.gallery_size == 1
    full_frame = np.zeros((160, 120, 3), dtype=np.uint8)
    full_frame[10:74, 28:92] = face_img
    match = recognizer.recognize(full_frame, (28 / 120, 10 / 160, 64 / 120, 142 / 160))
    assert match is not None
    assert match[0] == "Alice"

    assert extract_plate_candidate("Plate reads: ABC-1234 confirmed") == "ABC1234"
    assert extract_plate_candidate("NONE") is None

    cls_model = _FakeUltralyticsModel(
        [_FakeResult(names={0: "blue_jay"}, probs=_FakeProbs(0, 0.91))]
    )
    cls_detector = UniversalYoloDetector(
        ModelSpec(model="bird-cls.pt", device="cpu"), model_instance=cls_model
    )
    classifier = CropClassifier(
        ClassifierConfig(enabled=True, model="bird-cls.pt", target_labels=("bird",), threshold=0.7),
        detector=cls_detector,
    )
    bird_match = classifier.classify(full_frame, (0.1, 0.1, 0.4, 0.4), "bird", "animal")
    assert bird_match is not None
    assert bird_match[0] == "blue_jay"
    assert bird_match[1] == pytest.approx(0.91)

    vec = compute_local_visual_embedding(full_frame)
    assert len(vec) == 64
    assert np.linalg.norm(vec) == pytest.approx(1.0, abs=1e-4)

    engine = EnrichmentEngine(
        EnrichmentConfig(
            face=FaceConfig(enabled=True, faces_dir=tmp_path / "faces", recognition_threshold=0.8),
            semantic=SemanticSearchConfig(provider="local_histogram", model="local-vis"),
        ),
        classifier=classifier,
        face=recognizer,
    )
    outcome = asyncio.run(
        engine.enrich(
            image=full_frame,
            jpeg_bytes=None,
            box=(28 / 120, 10 / 160, 64 / 120, 142 / 160),
            event_type="person",
            raw_label="person",
            zones=("porch",),
        )
    )
    assert outcome.face_name == "Alice"
    assert outcome.embedding is not None
    assert len(outcome.embedding) == 64

    audio = AudioEventMonitor(AudioConfig(enabled=True, min_volume_db=-20.0, cooldown_seconds=5.0))
    quiet = np.zeros(1024, dtype=np.int16).tobytes()
    loud = np.full(1024, 20000, dtype=np.int16).tobytes()
    t0 = datetime(2026, 12, 20, 12, 0, 0, tzinfo=UTC)
    assert audio.evaluate_pcm_s16(quiet, t0) is None
    trig = audio.evaluate_pcm_s16(loud, t0)
    assert trig is not None
    assert trig.volume_db > -20.0
    assert audio.evaluate_pcm_s16(loud, t0 + timedelta(seconds=2)) is None
    assert audio.evaluate_pcm_s16(loud, t0 + timedelta(seconds=6)) is not None


def test_ptz_tracker_return_preset_and_required_zones() -> None:
    class _PresetClient:
        def __init__(self) -> None:
            self.calls: list[tuple[object, ...]] = []

        def ptz_capability(self, _source_id: str | None = None) -> PtzCapabilities:
            return PtzCapabilities(supported=True, continuous=True, presets=True)

        async def ptz_continuous(
            self, source_id: str, pan: float, tilt: float, zoom: float = 0.0
        ) -> None:
            self.calls.append(("continuous", source_id, pan, tilt, zoom))

        async def ptz_stop(self, source_id: str) -> None:
            self.calls.append(("stop", source_id))

        async def ptz_goto_preset(self, source_id: str, preset_id: int) -> None:
            self.calls.append(("goto_preset", source_id, preset_id))

    async def scenario() -> None:
        now = 10.0
        client = _PresetClient()
        tracker = PtzTracker(
            PtzTrackerConfig(
                mode="live",
                return_preset=1,
                return_timeout_seconds=5.0,
                required_zones=("driveway",),
            ),
            clock=lambda: now,
            sleep=lambda _s: asyncio.sleep(0),
        )
        outside = [Detection("person", 0.9, (0.85, 0.5, 0.1, 0.2), zones=("street",))]
        assert await tracker.handle_detections("cam1", outside, 0.5, client) is None

        inside = [Detection("person", 0.9, (0.85, 0.5, 0.1, 0.2), zones=("driveway",))]
        assert await tracker.handle_detections("cam1", inside, 0.5, client) is not None
        now = 16.0
        assert await tracker.handle_detections("cam1", [], 0.5, client) is None
        assert ("goto_preset", "cam1", 1) in client.calls

    asyncio.run(scenario())


def test_frigate_config_importer_redacts_secrets_and_emits_report(
    tmp_path: Path, capsys: pytest.CaptureFixture[str]
) -> None:
    frigate_yml = tmp_path / "frigate.yml"
    frigate_yml.write_text(
        """
detectors:
  ov:
    type: openvino
objects:
  track: [person, car, dog, bird]
bird_classification:
  enabled: true
  threshold: 0.8
semantic_search:
  enabled: true
  provider: local_histogram
genai:
  enabled: true
  provider: ollama
  base_url: http://127.0.0.1:11434
  model: qwen3-vl:8b
cameras:
  front_door:
    ffmpeg:
      inputs:
        - path: rtsp://admin:supersecret@192.168.1.50:554/stream2
          roles: [detect]
        - path: rtsp://admin:supersecret@192.168.1.50:554/stream1
          roles: [record]
    detect:
      width: 640
      height: 360
      fps: 5
    motion:
      threshold: 25
      mask:
        - 0,0,640,0,640,40,0,40
    zones:
      porch:
        coordinates: 0.2,0.4,0.8,0.4,0.8,1.0,0.2,1.0
        objects: [person]
        inertia: 2
    review:
      alerts:
        required_zones: [porch]
    onvif:
      autotracking:
        enabled: true
        track: [person]
        return_preset: 1
        timeout: 12
    audio:
      enabled: true
      listen: [bark, speech]
""",
        encoding="utf-8",
    )
    suite, report = load_frigate_config(frigate_yml)
    assert len(suite.cameras) == 1
    cam = suite.cameras[0]
    assert cam.source_id == "front_door"
    assert cam.inference_fps == 5.0
    assert cam.tracker.required_zones == ("porch",)
    assert len(cam.tracker.zones) == 1
    assert cam.tracker.zones[0].inertia == 2
    assert cam.ptz.mode == "mimic"
    assert cam.ptz.return_preset == 1
    assert cam.audio.enabled is True
    assert suite.enrichments.classifier.enabled is True
    assert suite.enrichments.genai.provider == "ollama"
    assert suite.enrichments.semantic.provider == "local_histogram"

    serialized = json.dumps(report.to_dict())
    assert "supersecret" not in serialized
    assert "***:***@192.168.1.50" in serialized
    assert redact_url("rtsp://user:pw@10.0.0.5/h264") == "rtsp://***:***@10.0.0.5/h264"

    exit_code = main(["--frigate-config", str(frigate_yml), "--frigate-report"])
    assert exit_code == 0
    captured = json.loads(capsys.readouterr().out)
    assert "supersecret" not in json.dumps(captured)
    assert captured["cameras"][0]["frigate_name"] == "front_door"


def test_native_config_and_new_cli_flags(tmp_path: Path) -> None:
    cfg_path = tmp_path / "ai.json"
    cfg_path.write_text(
        json.dumps(
            {
                "auto_plan": True,
                "snapshots": True,
                "model": {
                    "name": "yoloe-11s-seg.pt",
                    "family": "yoloe",
                    "classes": ["person", "delivery package"],
                },
                "cameras": [
                    {
                        "source_id": "front-door",
                        "stream": "sub",
                        "zones": {
                            "porch": {
                                "coordinates": "0.1,0.5,0.9,0.5,0.9,1.0,0.1,1.0",
                                "objects": ["person"],
                            }
                        },
                        "required_zones": ["porch"],
                    }
                ],
            }
        ),
        encoding="utf-8",
    )
    suite = load_native_ai_config(cfg_path)
    assert suite.model_spec.family == "yoloe"
    assert suite.model_spec.classes == ("person", "delivery package")
    assert suite.cameras[0].tracker.required_zones == ("porch",)

    parsed = parse_args(
        [
            "--all-cameras",
            "--auto-plan",
            "--plan-only",
            "--model-family",
            "yoloworld",
            "--classes",
            "person,delivery package",
            "--snapshots",
            "--motion-gate",
            "--track",
            "--enable-audio",
            "--ptz-return-preset",
            "2",
        ]
    )
    assert parsed.all_cameras is True
    assert parsed.auto_plan is True
    assert parsed.plan_only is True
    assert parsed.model_family == "yoloworld"
    assert parsed.classes == ("person", "delivery package")
    assert parsed.ptz.return_preset == 2


def test_build_detection_event_and_polygon_bounds() -> None:
    assert point_in_polygon((0.5, 0.5), ((0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0))) is True
    assert point_in_polygon((0.1, 0.1), ((0.5, 0.5), (1.0, 0.5), (1.0, 1.0), (0.5, 1.0))) is False
    ev = build_detection_event(
        event_id="evt-1",
        revision=2,
        source_id="cam-1",
        source_session_id="sess-1",
        stream_id="sub",
        model_name="yolo26n.pt",
        event_type="animal",
        start_time=datetime(2026, 12, 20, 12, 0, 0, tzinfo=UTC),
        end_time=datetime(2026, 12, 20, 12, 0, 5, tzinfo=UTC),
        confidence=0.88,
        bounding_box=(0.1, 0.2, 0.3, 0.4),
        zone="yard",
        text="Golden retriever crossed the yard",
        raw_label="dog",
        sub_label="retriever",
        entered_zones=("yard",),
        track_id=4,
    )
    assert ev.event_type == "animal"
    assert ev.zone == "yard"
    assert ev.payload.fields["raw_label"].string_value == "dog"
    assert ev.payload.fields["sub_label"].string_value == "retriever"
    assert ev.HasField("end_time")

    pipeline = DetectionPipeline(
        verify_ffmpeg(),
        lambda _img: [],
        "yolo26n.pt",
        lambda _e, _g: asyncio.sleep(0),
        timedelta(seconds=1),
        timedelta(seconds=5),
        0.5,
        motion_config=MotionConfig(enabled=True),
        tracker_config=TrackerConfig(),
    )
    pipeline.deactivate()


def test_local_network_hostname_matches_keeppeek_policy() -> None:
    for trusted in (
        "localhost",
        "127.0.0.1",
        "::1",
        "keeppeek.local",
        "KeepPeek.local.",
        "192.168.92.173",
        "10.0.0.5",
        "172.16.0.1",
        "169.254.1.2",
        "fd00::1",
        "fe80::1",
        "::ffff:192.168.1.5",
    ):
        assert local_network_hostname(trusted) is True, trusted
    for remote in (
        None,
        "",
        ".local",
        "keeppeek.example",
        "8.8.8.8",
        "100.64.0.1",
        "192.0.2.1",
    ):
        assert local_network_hostname(remote) is False, remote
