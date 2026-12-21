# SPDX-License-Identifier: AGPL-3.0-only
"""Universal Ultralytics YOLO loader and KeepPeek stream/model auto-planner."""

from __future__ import annotations

import logging
import math
import os
from collections.abc import Mapping, Sequence
from dataclasses import dataclass
from typing import Any, Literal, cast

import numpy as np
import numpy.typing as npt

from generated import webrtc_pb2 as pb

LOGGER = logging.getLogger(__name__)

EventTypeName = Literal["person", "vehicle", "animal", "package", "motion", "sound"]
ALL_PUBLISHED_EVENT_TYPES: tuple[EventTypeName, ...] = (
    "person",
    "vehicle",
    "animal",
    "package",
    "motion",
    "sound",
)
ModelFamily = Literal["auto", "yolo", "yoloworld", "yoloe", "rtdetr", "nas"]
ResolvedModelFamily = Literal["yolo", "yoloworld", "yoloe", "rtdetr", "nas"]
ModelTask = Literal["auto", "detect", "segment", "pose", "obb", "classify"]
HardwareTier = Literal["cuda_high", "cuda_mid", "mps", "cpu_fast", "cpu_low"]
SnapshotStrategy = Literal["detect_frame", "camera_snapshot"]

MODEL_FAMILIES: tuple[ModelFamily, ...] = ("auto", "yolo", "yoloworld", "yoloe", "rtdetr", "nas")
MODEL_TASKS: tuple[ModelTask, ...] = ("auto", "detect", "segment", "pose", "obb", "classify")
MIN_SUBSTREAM_DETECT_WIDTH = 320
MIN_DETAIL_DETECT_WIDTH = 640
MAX_DETECTIONS_LIMIT = 300
MAX_IMGSZ = 2048
MIN_IMGSZ = 128

FRIGATE_LABEL_TO_EVENT_TYPE: Mapping[str, EventTypeName] = {
    "person": "person",
    "human": "person",
    "face": "person",
    "pedestrian": "person",
    "bicycle": "vehicle",
    "bike": "vehicle",
    "bus": "vehicle",
    "car": "vehicle",
    "motorcycle": "vehicle",
    "motorbike": "vehicle",
    "truck": "vehicle",
    "van": "vehicle",
    "train": "vehicle",
    "boat": "vehicle",
    "airplane": "vehicle",
    "license_plate": "vehicle",
    "license plate": "vehicle",
    "vehicle": "vehicle",
    "dog": "animal",
    "cat": "animal",
    "bird": "animal",
    "horse": "animal",
    "sheep": "animal",
    "cow": "animal",
    "elephant": "animal",
    "bear": "animal",
    "zebra": "animal",
    "giraffe": "animal",
    "deer": "animal",
    "fox": "animal",
    "raccoon": "animal",
    "squirrel": "animal",
    "animal": "animal",
    "pet": "animal",
    "package": "package",
    "parcel": "package",
    "box": "package",
    "delivery package": "package",
    "backpack": "package",
    "handbag": "package",
    "suitcase": "package",
    "motion": "motion",
    "sound": "sound",
    "audio": "sound",
    "bark": "sound",
    "speech": "sound",
    "scream": "sound",
    "glass": "sound",
    "siren": "sound",
    "alarm": "sound",
    "crying": "sound",
    "yell": "sound",
}

ImageArray = npt.NDArray[np.uint8]


@dataclass(frozen=True)
class RawDetection:
    """One model detection before zone, mask, and tracking filters."""

    event_type: EventTypeName
    raw_label: str
    confidence: float
    bounding_box: tuple[float, float, float, float]
    attributes: dict[str, object]


@dataclass(frozen=True)
class ModelSpec:
    """Validated Ultralytics model configuration covering every YOLO family and task."""

    model: str = "yolo11n.pt"
    family: ModelFamily = "auto"
    task: ModelTask = "auto"
    device: str = "auto"
    imgsz: int = 640
    conf: float = 0.25
    iou: float = 0.45
    half: bool = False
    max_det: int = 64
    classes: tuple[str, ...] = ()
    track_labels: tuple[str, ...] = ()
    custom_event_map: tuple[tuple[str, EventTypeName], ...] = ()

    def __post_init__(self) -> None:
        if not self.model or not self.model.strip():
            raise ValueError("model name or path is required")
        if self.family not in MODEL_FAMILIES:
            raise ValueError(f"model family must be one of {', '.join(MODEL_FAMILIES)}")
        if self.task not in MODEL_TASKS:
            raise ValueError(f"model task must be one of {', '.join(MODEL_TASKS)}")
        if not MIN_IMGSZ <= self.imgsz <= MAX_IMGSZ:
            raise ValueError(f"imgsz must be between {MIN_IMGSZ} and {MAX_IMGSZ}")
        if not math.isfinite(self.conf) or not 0.0 <= self.conf <= 1.0:
            raise ValueError("model confidence must be between 0 and 1")
        if not math.isfinite(self.iou) or not 0.0 <= self.iou <= 1.0:
            raise ValueError("model IoU threshold must be between 0 and 1")
        if not 1 <= self.max_det <= MAX_DETECTIONS_LIMIT:
            raise ValueError(f"max_det must be between 1 and {MAX_DETECTIONS_LIMIT}")


@dataclass(frozen=True)
class HardwareProfile:
    device: str
    tier: HardwareTier
    cpu_count: int
    gpu_name: str | None = None
    vram_gb: float | None = None

    def to_dict(self) -> dict[str, object]:
        return {
            "device": self.device,
            "tier": self.tier,
            "cpu_count": self.cpu_count,
            "gpu_name": self.gpu_name,
            "vram_gb": self.vram_gb,
        }


@dataclass(frozen=True)
class CameraStreamPlan:
    source_id: str
    display_name: str
    detect_stream: Literal["sub", "main"] | None
    detect_codec: Literal["h264", "h265"] | None
    detect_width: int
    detect_height: int
    snapshot_strategy: SnapshotStrategy
    audio_enabled: bool
    audio_codec: str | None
    ptz_continuous: bool
    ptz_presets: bool
    model: str
    model_family: ResolvedModelFamily
    device: str
    imgsz: int
    inference_fps: float
    advertised_event_types: tuple[str, ...]
    skipped_reason: str | None = None

    def to_dict(self) -> dict[str, object]:
        return {
            "source_id": self.source_id,
            "display_name": self.display_name,
            "detect_stream": self.detect_stream,
            "detect_codec": self.detect_codec,
            "detect_width": self.detect_width,
            "detect_height": self.detect_height,
            "snapshot_strategy": self.snapshot_strategy,
            "audio_enabled": self.audio_enabled,
            "audio_codec": self.audio_codec,
            "ptz_continuous": self.ptz_continuous,
            "ptz_presets": self.ptz_presets,
            "model": self.model,
            "model_family": self.model_family,
            "device": self.device,
            "imgsz": self.imgsz,
            "inference_fps": self.inference_fps,
            "advertised_event_types": list(self.advertised_event_types),
            "skipped_reason": self.skipped_reason,
        }


@dataclass(frozen=True)
class AutoPlan:
    hardware: HardwareProfile
    recommended_model: str
    recommended_family: ResolvedModelFamily
    recommended_device: str
    cameras: tuple[CameraStreamPlan, ...]

    @property
    def active_cameras(self) -> tuple[CameraStreamPlan, ...]:
        return tuple(cam for cam in self.cameras if cam.skipped_reason is None)

    def to_dict(self) -> dict[str, object]:
        return {
            "hardware": self.hardware.to_dict(),
            "recommended_model": self.recommended_model,
            "recommended_family": self.recommended_family,
            "recommended_device": self.recommended_device,
            "active_camera_count": len(self.active_cameras),
            "cameras": [camera.to_dict() for camera in self.cameras],
        }


def detect_model_family(model_name: str, family: ModelFamily = "auto") -> ResolvedModelFamily:
    """Resolve the Ultralytics model class from an explicit family or model weight name."""
    if family != "auto":
        return family
    lowered = model_name.casefold()
    if "yoloe" in lowered:
        return "yoloe"
    if "world" in lowered:
        return "yoloworld"
    if "rtdetr" in lowered or "rt-detr" in lowered:
        return "rtdetr"
    if "yolo_nas" in lowered or "yolo-nas" in lowered or lowered.startswith("nas"):
        return "nas"
    return "yolo"


def resolve_event_type(
    raw_label: str,
    *,
    custom_map: Mapping[str, EventTypeName] | None = None,
    allowed_event_types: Sequence[str] | None = None,
) -> EventTypeName | None:
    """Map a model label to a KeepPeek wire event type accepted by the server."""
    normalized = raw_label.strip().casefold()
    if not normalized:
        return None
    mapped: EventTypeName | None = None
    if custom_map is not None:
        mapped = custom_map.get(normalized)
    if mapped is None:
        mapped = FRIGATE_LABEL_TO_EVENT_TYPE.get(normalized)
    if mapped is None:
        return None
    if allowed_event_types is not None and mapped not in allowed_event_types:
        return None
    return mapped


def normalize_xyxy(
    xyxy: Sequence[float], width: int, height: int
) -> tuple[float, float, float, float]:
    """Clamp pixel-space xyxy coordinates to normalized [x, y, width, height] in [0, 1]."""
    if len(xyxy) != 4 or width < 1 or height < 1:
        raise ValueError("bounding box or image dimensions are invalid")
    coords = tuple(float(value) for value in xyxy)
    if not all(math.isfinite(value) for value in coords):
        raise ValueError("bounding box coordinates must be finite")
    x1, y1, x2, y2 = coords
    left = min(max(x1 / width, 0.0), 1.0)
    top = min(max(y1 / height, 0.0), 1.0)
    right = min(max(x2 / width, left), 1.0)
    bottom = min(max(y2 / height, top), 1.0)
    return left, top, right - left, bottom - top


def probe_hardware() -> HardwareProfile:
    """Detect local CUDA, Apple Silicon MPS, or CPU resources for model sizing."""
    cpu_count = max(os.cpu_count() or 1, 1)
    try:
        import torch

        if torch.cuda.is_available():
            props = torch.cuda.get_device_properties(0)
            vram_gb = round(float(props.total_memory) / (1024**3), 2)
            tier: HardwareTier = "cuda_high" if vram_gb >= 8.0 else "cuda_mid"
            return HardwareProfile("cuda:0", tier, cpu_count, str(props.name), vram_gb)
        mps_backend = getattr(torch.backends, "mps", None)
        if mps_backend is not None and mps_backend.is_available():
            return HardwareProfile("mps", "mps", cpu_count, "Apple Silicon MPS", None)
    except Exception:
        LOGGER.debug("torch hardware probe unavailable; falling back to CPU profile")
    tier = "cpu_fast" if cpu_count >= 8 else "cpu_low"
    return HardwareProfile("cpu", tier, cpu_count)


def recommend_model_for_hardware(hardware: HardwareProfile, active_cameras: int) -> tuple[str, int]:
    """Select default YOLO weights and inference size for the detected hardware tier."""
    if hardware.tier == "cuda_high":
        return ("yolo11m.pt" if active_cameras <= 8 else "yolo11s.pt"), 640
    if hardware.tier in {"cuda_mid", "mps"}:
        return ("yolo11s.pt" if active_cameras <= 6 else "yolo11n.pt"), 640
    if hardware.tier == "cpu_fast":
        return "yolo11n.pt", 640
    return "yolo11n.pt", 480


def recommend_fps_for_hardware(hardware: HardwareProfile, active_cameras: int) -> float:
    """Budget per-camera inference FPS so total host load stays bounded."""
    count = max(active_cameras, 1)
    total_budget = {
        "cuda_high": 40.0,
        "cuda_mid": 20.0,
        "mps": 12.0,
        "cpu_fast": 4.0,
        "cpu_low": 2.0,
    }[hardware.tier]
    per_camera = total_budget / count
    return round(min(max(per_camera, 0.5), 5.0), 2)


def _select_video_variants(
    source: pb.SourceSession,
) -> dict[str, tuple[Literal["h264", "h265"], int, int]]:
    variants: dict[str, tuple[Literal["h264", "h265"], int, int]] = {}
    if not source.HasField("video"):
        return variants
    for variant in source.video.variants:
        if pb.DELIVERY_TRANSPORT_RTP not in variant.delivery_transports:
            continue
        if not variant.HasField("codec"):
            continue
        codec_name = variant.codec.name.casefold()
        if codec_name not in {"h264", "h265"}:
            continue
        width = variant.format.video.width if variant.HasField("format") else 0
        height = variant.format.video.height if variant.HasField("format") else 0
        variants[variant.variant_id] = (cast(Literal["h264", "h265"], codec_name), width, height)
    return variants


def _choose_stream_variant(
    variants: Mapping[str, tuple[Literal["h264", "h265"], int, int]],
    preferred_stream: Literal["auto", "main", "sub"],
    want_high_detail: bool,
) -> tuple[
    Literal["sub", "main"] | None, Literal["h264", "h265"] | None, int, int, SnapshotStrategy
]:
    if preferred_stream in {"sub", "main"}:
        if preferred_stream not in variants:
            return None, None, 0, 0, "detect_frame"
        codec, width, height = variants[preferred_stream]
        strategy: SnapshotStrategy = (
            "camera_snapshot"
            if preferred_stream == "sub" and "main" in variants
            else "detect_frame"
        )
        return preferred_stream, codec, width, height, strategy
    sub = variants.get("sub")
    main = variants.get("main")
    if sub is not None:
        sub_codec, sub_w, sub_h = sub
        sub_ok = sub_w == 0 or sub_w >= (
            MIN_DETAIL_DETECT_WIDTH if want_high_detail else MIN_SUBSTREAM_DETECT_WIDTH
        )
        if sub_ok or main is None:
            strategy = "camera_snapshot" if main is not None else "detect_frame"
            return "sub", sub_codec, sub_w, sub_h, strategy
    if main is not None:
        main_codec, main_w, main_h = main
        return "main", main_codec, main_w, main_h, "detect_frame"
    return None, None, 0, 0, "detect_frame"


def _audio_variant_codec(source: pb.SourceSession) -> str | None:
    if not source.HasField("audio"):
        return None
    for variant in source.audio.variants:
        if pb.DELIVERY_TRANSPORT_RELIABLE_DATA in variant.delivery_transports and variant.HasField(
            "codec"
        ):
            return variant.codec.name.casefold()
    return None


def plan_cameras(
    capabilities: pb.ServerCapabilities,
    *,
    hardware: HardwareProfile | None = None,
    requested_source_ids: Sequence[str] = (),
    preferred_stream: Literal["auto", "main", "sub"] = "auto",
    preferred_model: str = "auto",
    model_family: ModelFamily = "auto",
    preferred_device: str = "auto",
    want_audio: bool = False,
    want_high_res_snapshots: bool = True,
    want_high_detail: bool = False,
    include_sleeping: bool = False,
    override_fps: float | None = None,
) -> AutoPlan:
    """Inspect KeepPeek capabilities and choose streams, models, and FPS per camera."""
    hw = hardware or probe_hardware()
    sessions = {
        source.source_id: source for source in capabilities.source_sessions if source.source_id
    }
    camera_map = {cam.source_id: cam for cam in capabilities.cameras}
    target_ids = list(requested_source_ids) if requested_source_ids else list(camera_map)
    for sid in sessions:
        if not requested_source_ids and sid not in camera_map:
            target_ids.append(sid)

    preliminary_active = sum(
        1
        for sid in target_ids
        if sid in sessions
        and not (
            sid in camera_map
            and camera_map[sid].HasField("privacy")
            and camera_map[sid].privacy.active
        )
    )
    auto_model, auto_imgsz = recommend_model_for_hardware(hw, preliminary_active)
    chosen_model = auto_model if preferred_model == "auto" else preferred_model
    resolved_family = detect_model_family(chosen_model, model_family)
    chosen_device = hw.device if preferred_device == "auto" else preferred_device
    per_cam_fps = (
        override_fps
        if override_fps is not None
        else recommend_fps_for_hardware(hw, preliminary_active)
    )

    plans: list[CameraStreamPlan] = []
    for source_id in target_ids:
        camera = camera_map.get(source_id)
        display_name = (
            camera.display_name if camera is not None and camera.display_name else source_id
        )
        ptz_continuous = bool(
            camera and camera.HasField("ptz") and camera.ptz.supported and camera.ptz.continuous
        )
        ptz_presets = bool(
            camera and camera.HasField("ptz") and camera.ptz.supported and camera.ptz.presets
        )
        if camera is not None and camera.HasField("privacy") and camera.privacy.active:
            plans.append(
                _skipped_plan(
                    source_id,
                    display_name,
                    chosen_model,
                    resolved_family,
                    chosen_device,
                    auto_imgsz,
                    per_cam_fps,
                    ptz_continuous,
                    ptz_presets,
                    "privacy_active",
                )
            )
            continue
        if (
            camera is not None
            and bool(getattr(camera, "sleep_when_idle", False))
            and not include_sleeping
            and not requested_source_ids
        ):
            plans.append(
                _skipped_plan(
                    source_id,
                    display_name,
                    chosen_model,
                    resolved_family,
                    chosen_device,
                    auto_imgsz,
                    per_cam_fps,
                    ptz_continuous,
                    ptz_presets,
                    "sleep_when_idle",
                )
            )
            continue
        source = sessions.get(source_id)
        if source is None:
            plans.append(
                _skipped_plan(
                    source_id,
                    display_name,
                    chosen_model,
                    resolved_family,
                    chosen_device,
                    auto_imgsz,
                    per_cam_fps,
                    ptz_continuous,
                    ptz_presets,
                    "offline",
                )
            )
            continue
        advertised = tuple(sorted({et.event_type for et in source.event_types}))
        variants = _select_video_variants(source)
        stream, codec, width, height, strategy = _choose_stream_variant(
            variants, preferred_stream, want_high_detail
        )
        if stream is None or codec is None:
            plans.append(
                _skipped_plan(
                    source_id,
                    display_name,
                    chosen_model,
                    resolved_family,
                    chosen_device,
                    auto_imgsz,
                    per_cam_fps,
                    ptz_continuous,
                    ptz_presets,
                    "no_supported_video_stream",
                )
            )
            continue
        audio_codec = _audio_variant_codec(source) if want_audio else None
        plans.append(
            CameraStreamPlan(
                source_id=source_id,
                display_name=display_name,
                detect_stream=stream,
                detect_codec=codec,
                detect_width=width,
                detect_height=height,
                snapshot_strategy=strategy if want_high_res_snapshots else "detect_frame",
                audio_enabled=audio_codec is not None,
                audio_codec=audio_codec,
                ptz_continuous=ptz_continuous,
                ptz_presets=ptz_presets,
                model=chosen_model,
                model_family=resolved_family,
                device=chosen_device,
                imgsz=auto_imgsz,
                inference_fps=per_cam_fps,
                advertised_event_types=advertised,
            )
        )
    return AutoPlan(
        hardware=hw,
        recommended_model=chosen_model,
        recommended_family=resolved_family,
        recommended_device=chosen_device,
        cameras=tuple(plans),
    )


def _skipped_plan(
    source_id: str,
    display_name: str,
    model: str,
    family: ResolvedModelFamily,
    device: str,
    imgsz: int,
    fps: float,
    ptz_continuous: bool,
    ptz_presets: bool,
    reason: str,
) -> CameraStreamPlan:
    return CameraStreamPlan(
        source_id=source_id,
        display_name=display_name,
        detect_stream=None,
        detect_codec=None,
        detect_width=0,
        detect_height=0,
        snapshot_strategy="detect_frame",
        audio_enabled=False,
        audio_codec=None,
        ptz_continuous=ptz_continuous,
        ptz_presets=ptz_presets,
        model=model,
        model_family=family,
        device=device,
        imgsz=imgsz,
        inference_fps=fps,
        advertised_event_types=(),
        skipped_reason=reason,
    )


def _load_ultralytics_model(spec: ModelSpec) -> tuple[Any, ResolvedModelFamily]:
    import ultralytics

    family = detect_model_family(spec.model, spec.family)
    constructors: dict[ResolvedModelFamily, Any] = {
        "yolo": ultralytics.YOLO,
        "yoloworld": ultralytics.YOLOWorld,
        "yoloe": ultralytics.YOLOE,
        "rtdetr": ultralytics.RTDETR,
        "nas": ultralytics.NAS,
    }
    ctor = constructors[family]
    kwargs: dict[str, object] = {}
    if spec.task != "auto" and family in {"yolo", "yoloworld", "yoloe"}:
        kwargs["task"] = spec.task
    model = ctor(spec.model, **kwargs)
    if spec.classes and hasattr(model, "set_classes"):
        model.set_classes(list(spec.classes))
    return model, family


class UniversalYoloDetector:
    """Runs any Ultralytics YOLO/YOLOWorld/YOLOE/RTDETR/NAS model across all vision tasks."""

    def __init__(
        self,
        spec: ModelSpec,
        *,
        allowed_event_types: Sequence[str] | None = None,
        model_instance: Any | None = None,
    ) -> None:
        self._spec = spec
        self._allowed_event_types = (
            tuple(allowed_event_types) if allowed_event_types is not None else None
        )
        self._custom_map = {k.casefold(): v for k, v in spec.custom_event_map}
        self._track_labels = {label.casefold() for label in spec.track_labels}
        self._device = probe_hardware().device if spec.device == "auto" else spec.device
        if model_instance is not None:
            self._model = model_instance
            self.family: ResolvedModelFamily = detect_model_family(spec.model, spec.family)
        else:
            self._model, self.family = _load_ultralytics_model(spec)
        self.model_name = spec.model

    @property
    def device(self) -> str:
        return self._device

    def detect(self, image: ImageArray) -> list[RawDetection]:
        if image.size == 0:
            return []
        height, width = image.shape[0], image.shape[1]
        predict_kwargs: dict[str, Any] = {
            "source": image,
            "conf": self._spec.conf,
            "iou": self._spec.iou,
            "imgsz": self._spec.imgsz,
            "device": self._device,
            "max_det": self._spec.max_det,
            "verbose": False,
        }
        if self._spec.half:
            predict_kwargs["half"] = True
        results = self._model.predict(**predict_kwargs)
        detections: list[RawDetection] = []
        for result in results:
            detections.extend(self._extract_result(result, width, height))
        return detections

    def classify_crop(self, crop: ImageArray) -> tuple[str, float] | None:
        """Run a classification model on an object crop and return (label, confidence)."""
        if crop.size == 0:
            return None
        results = self._model.predict(
            source=crop,
            imgsz=self._spec.imgsz,
            device=self._device,
            verbose=False,
        )
        for result in results:
            probs = getattr(result, "probs", None)
            if probs is None:
                continue
            top1 = int(probs.top1)
            conf = float(probs.top1conf)
            label = str(result.names.get(top1, "")).strip()
            if label and math.isfinite(conf):
                return label, min(max(conf, 0.0), 1.0)
        return None

    def _extract_result(self, result: Any, width: int, height: int) -> list[RawDetection]:
        names = getattr(result, "names", {})
        boxes = getattr(result, "boxes", None)
        if boxes is not None and len(boxes.cls.tolist()) > 0:
            return self._extract_boxes(boxes, names, width, height, result)
        obb = getattr(result, "obb", None)
        if obb is not None and len(obb.cls.tolist()) > 0:
            return self._extract_obb(obb, names, width, height)
        probs = getattr(result, "probs", None)
        if probs is not None:
            return self._extract_probs(probs, names)
        return []

    def _extract_boxes(
        self,
        boxes: Any,
        names: Mapping[int, str],
        width: int,
        height: int,
        result: Any,
    ) -> list[RawDetection]:
        has_masks = getattr(result, "masks", None) is not None
        keypoints = getattr(result, "keypoints", None)
        extracted: list[RawDetection] = []
        for index, (cls_idx, conf, xyxy) in enumerate(
            zip(boxes.cls.tolist(), boxes.conf.tolist(), boxes.xyxy.tolist(), strict=True)
        ):
            raw_label = str(names.get(int(cls_idx), "")).strip()
            if self._track_labels and raw_label.casefold() not in self._track_labels:
                continue
            event_type = resolve_event_type(
                raw_label,
                custom_map=self._custom_map,
                allowed_event_types=self._allowed_event_types,
            )
            if event_type is None:
                continue
            attrs: dict[str, object] = {"model_family": self.family, "task": "detect"}
            if has_masks:
                attrs["task"] = "segment"
                attrs["has_mask"] = True
            if keypoints is not None:
                attrs["task"] = "pose"
                kp_data = getattr(keypoints, "xy", None)
                if kp_data is not None and index < len(kp_data):
                    attrs["keypoint_count"] = len(kp_data[index])
            extracted.append(
                RawDetection(
                    event_type=event_type,
                    raw_label=raw_label,
                    confidence=float(conf),
                    bounding_box=normalize_xyxy(xyxy, width, height),
                    attributes=attrs,
                )
            )
        return extracted

    def _extract_obb(
        self, obb: Any, names: Mapping[int, str], width: int, height: int
    ) -> list[RawDetection]:
        extracted: list[RawDetection] = []
        polygons = obb.xyxyxyxy.tolist()
        for cls_idx, conf, corners in zip(
            obb.cls.tolist(), obb.conf.tolist(), polygons, strict=True
        ):
            raw_label = str(names.get(int(cls_idx), "")).strip()
            if self._track_labels and raw_label.casefold() not in self._track_labels:
                continue
            event_type = resolve_event_type(
                raw_label,
                custom_map=self._custom_map,
                allowed_event_types=self._allowed_event_types,
            )
            if event_type is None:
                continue
            xs = [float(pt[0]) for pt in corners]
            ys = [float(pt[1]) for pt in corners]
            extracted.append(
                RawDetection(
                    event_type=event_type,
                    raw_label=raw_label,
                    confidence=float(conf),
                    bounding_box=normalize_xyxy(
                        (min(xs), min(ys), max(xs), max(ys)), width, height
                    ),
                    attributes={"model_family": self.family, "task": "obb"},
                )
            )
        return extracted

    def _extract_probs(self, probs: Any, names: Mapping[int, str]) -> list[RawDetection]:
        top1 = int(probs.top1)
        conf = float(probs.top1conf)
        raw_label = str(names.get(top1, "")).strip()
        if self._track_labels and raw_label.casefold() not in self._track_labels:
            return []
        event_type = resolve_event_type(
            raw_label,
            custom_map=self._custom_map,
            allowed_event_types=self._allowed_event_types,
        )
        if event_type is None or not math.isfinite(conf):
            return []
        return [
            RawDetection(
                event_type=event_type,
                raw_label=raw_label,
                confidence=min(max(conf, 0.0), 1.0),
                bounding_box=(0.0, 0.0, 1.0, 1.0),
                attributes={"model_family": self.family, "task": "classify"},
            )
        ]
