# SPDX-License-Identifier: AGPL-3.0-only
"""Unified AI service configuration and Frigate config.yml importer/translator."""

from __future__ import annotations

import json
import re
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Literal, cast

from enrichments import (
    AudioConfig,
    ClassifierConfig,
    EnrichmentConfig,
    FaceConfig,
    GenAiConfig,
    GenAiProvider,
    LprConfig,
    SemanticProvider,
    SemanticSearchConfig,
)
from frigate_cv import (
    MotionConfig,
    ObjectFilterConfig,
    Polygon,
    StationaryConfig,
    TrackerConfig,
    ZoneConfig,
    parse_frigate_polygon,
)
from ptz_tracker import (
    PTZ_COOLDOWN_SECONDS_DEFAULT,
    PTZ_DEADZONE_DEFAULT,
    PTZ_SPEED_DEFAULT,
    PTZ_STEP_MS_DEFAULT,
    PtzTrackerConfig,
)
from yolo_models import ModelFamily, ModelSpec, ModelTask

StreamChoice = Literal["auto", "main", "sub"]
SECRET_URL_CREDENTIALS = re.compile(r"([a-zA-Z][a-zA-Z0-9+.-]*://)([^/@\s]+@)")


@dataclass(frozen=True)
class CameraAiConfig:
    source_id: str
    frigate_name: str = ""
    stream: StreamChoice = "auto"
    inference_fps: float | None = None
    track_labels: tuple[str, ...] = ()
    motion: MotionConfig = field(default_factory=MotionConfig)
    tracker: TrackerConfig = field(default_factory=TrackerConfig)
    ptz: PtzTrackerConfig = field(default_factory=PtzTrackerConfig)
    audio: AudioConfig = field(default_factory=AudioConfig)
    snapshots_enabled: bool = True


@dataclass(frozen=True)
class AiSuiteConfig:
    model_spec: ModelSpec = field(default_factory=ModelSpec)
    auto_plan: bool = False
    snapshots_enabled: bool = False
    motion: MotionConfig = field(default_factory=MotionConfig)
    tracker: TrackerConfig = field(default_factory=TrackerConfig)
    enrichments: EnrichmentConfig = field(default_factory=EnrichmentConfig)
    cameras: tuple[CameraAiConfig, ...] = ()
    migration_notes: tuple[str, ...] = ()


@dataclass(frozen=True)
class FrigateMigrationReport:
    cameras: tuple[dict[str, object], ...]
    model_recommendation: str
    detectors_detected: tuple[str, ...]
    features_mapped: tuple[str, ...]
    keeppeek_manual_steps: tuple[str, ...]

    def to_dict(self) -> dict[str, object]:
        return {
            "cameras": list(self.cameras),
            "model_recommendation": self.model_recommendation,
            "detectors_detected": list(self.detectors_detected),
            "features_mapped": list(self.features_mapped),
            "keeppeek_manual_steps": list(self.keeppeek_manual_steps),
        }


def redact_url(url: str) -> str:
    """Strip embedded userinfo credentials from RTSP/HTTP URLs before reporting."""
    return SECRET_URL_CREDENTIALS.sub(r"\1***:***@", url)


def _as_dict(value: object) -> dict[str, Any]:
    return dict(value) if isinstance(value, Mapping) else {}


def _as_str_tuple(value: object) -> tuple[str, ...]:
    if isinstance(value, str):
        return tuple(part.strip() for part in value.split(",") if part.strip())
    if isinstance(value, Sequence):
        return tuple(str(item).strip() for item in value if str(item).strip())
    return ()


def _parse_masks(raw: object, width: int, height: int) -> tuple[Polygon, ...]:
    if not raw:
        return ()
    items = [raw] if isinstance(raw, str) else list(raw) if isinstance(raw, Sequence) else []
    polygons: list[Polygon] = []
    for item in items:
        try:
            polygons.append(parse_frigate_polygon(item, width, height))
        except (TypeError, ValueError):
            continue
    return tuple(polygons)


def _parse_motion(
    raw: Mapping[str, Any], width: int, height: int, *, default_enabled: bool
) -> MotionConfig:
    if not raw and not default_enabled:
        return MotionConfig(enabled=False)
    return MotionConfig(
        enabled=bool(raw.get("enabled", default_enabled)),
        threshold=int(raw.get("threshold", 30)),
        contour_area=int(raw.get("contour_area", 100)),
        delta_alpha=float(raw.get("delta_alpha", 0.2)),
        frame_alpha=float(raw.get("frame_alpha", 0.01)),
        improve_contrast=bool(raw.get("improve_contrast", True)),
        lightning_threshold=float(raw.get("lightning_threshold", 0.8)),
        emit_motion_events=bool(raw.get("emit_motion_events", False)),
        masks=_parse_masks(raw.get("mask"), width, height),
    )


def _parse_object_filter(
    raw: Mapping[str, Any], width: int, height: int, fallback: ObjectFilterConfig
) -> ObjectFilterConfig:
    frame_area = float(width * height) if width > 0 and height > 0 else 1.0

    def norm_area(val: object, default: float) -> float:
        if val is None:
            return default
        num = float(cast(int | float | str, val))
        return min(max(num / frame_area if num > 1.0 else num, 0.0), 1.0)

    min_area = norm_area(raw.get("min_area"), fallback.min_area)
    max_area = norm_area(raw.get("max_area"), fallback.max_area)
    if max_area < min_area:
        max_area = min_area
    return ObjectFilterConfig(
        min_area=min_area,
        max_area=max_area,
        min_ratio=float(raw.get("min_ratio", fallback.min_ratio)),
        max_ratio=float(raw.get("max_ratio", fallback.max_ratio)),
        min_score=float(raw.get("min_score", fallback.min_score)),
        threshold=float(raw.get("threshold", fallback.threshold)),
        masks=_parse_masks(raw.get("mask"), width, height) or fallback.masks,
    )


def _parse_zones(raw: Mapping[str, Any], width: int, height: int) -> tuple[ZoneConfig, ...]:
    zones: list[ZoneConfig] = []
    for name, cfg_obj in raw.items():
        cfg = _as_dict(cfg_obj)
        coords = cfg.get("coordinates")
        if not coords:
            continue
        polygon = parse_frigate_polygon(coords, width, height)
        zones.append(
            ZoneConfig(
                name=str(name),
                polygon=polygon,
                objects=tuple(item.casefold() for item in _as_str_tuple(cfg.get("objects"))),
                inertia=max(1, int(cfg.get("inertia", 1))),
                loitering_time_seconds=max(0.0, float(cfg.get("loitering_time", 0.0))),
            )
        )
    return tuple(zones)


def _parse_stationary(raw: Mapping[str, Any]) -> StationaryConfig:
    max_frames_raw = raw.get("max_frames", 0)
    max_frames = 0
    if isinstance(max_frames_raw, (int, float)):
        max_frames = max(0, int(max_frames_raw))
    elif isinstance(max_frames_raw, Mapping):
        default_val = max_frames_raw.get("default", 0)
        if isinstance(default_val, (int, float)):
            max_frames = max(0, int(default_val))
    return StationaryConfig(
        enabled=bool(raw.get("enabled", True)),
        interval=max(1, int(raw.get("interval", 10))),
        threshold=max(1, int(raw.get("threshold", 5))),
        max_frames=max_frames,
    )


def _parse_genai(raw: Mapping[str, Any]) -> GenAiConfig:
    if not raw or raw.get("enabled") is False:
        return GenAiConfig()
    providers = _as_dict(raw.get("providers"))
    chosen = raw
    if providers:
        first_key = next(iter(providers))
        chosen = _as_dict(providers[first_key])
    provider_raw = str(chosen.get("provider", chosen.get("type", "none"))).casefold()
    provider_map: dict[str, GenAiProvider] = {
        "ollama": "ollama",
        "openai": "openai",
        "openai-compatible": "openai",
        "gemini": "gemini",
        "google": "gemini",
    }
    provider = provider_map.get(provider_raw, "none")
    return GenAiConfig(
        provider=provider,
        base_url=str(chosen.get("base_url", "")),
        model=str(chosen.get("model", "")),
        api_key_env=str(chosen.get("api_key_env", "")),
        prompt=str(raw.get("prompt", GenAiConfig().prompt)),
        activity_context_prompt=str(raw.get("activity_context_prompt", "")),
        timeout_seconds=float(raw.get("timeout_seconds", 15.0)),
    )


def _parse_semantic(raw: Mapping[str, Any]) -> SemanticSearchConfig:
    if not raw or not raw.get("enabled", False):
        return SemanticSearchConfig()
    provider_raw = str(raw.get("provider", "local_histogram")).casefold()
    provider_map: dict[str, SemanticProvider] = {
        "ollama": "ollama",
        "openai": "openai",
        "local_histogram": "local_histogram",
        "local": "local_histogram",
    }
    provider = provider_map.get(provider_raw, "local_histogram")
    return SemanticSearchConfig(
        provider=provider,
        base_url=str(raw.get("base_url", "")),
        model=str(raw.get("model", "nomic-embed-text")),
        model_version=str(raw.get("model_version", "1")),
        producer_id=str(raw.get("producer_id", "keeppeek-ai")),
        api_key_env=str(raw.get("api_key_env", "")),
    )


def _load_structured_file(path: Path) -> dict[str, Any]:
    raw_text = path.read_text(encoding="utf-8")
    if path.suffix.casefold() == ".json":
        loaded = json.loads(raw_text)
    else:
        import yaml

        loaded = yaml.safe_load(raw_text)
    if not isinstance(loaded, Mapping):
        raise ValueError(f"configuration file must contain a mapping: {path}")
    return dict(loaded)


def load_frigate_config(
    path: Path,
    *,
    source_id_map: Mapping[str, str] | None = None,
) -> tuple[AiSuiteConfig, FrigateMigrationReport]:
    """Import a Frigate config.yml into KeepPeek AI suite config and a migration report."""
    doc = _load_structured_file(path)
    global_detect = _as_dict(doc.get("detect"))
    global_objects = _as_dict(doc.get("objects"))
    global_motion_raw = _as_dict(doc.get("motion"))
    global_audio_raw = _as_dict(doc.get("audio"))
    global_track = _as_str_tuple(global_objects.get("track")) or (
        "person",
        "car",
        "dog",
        "cat",
        "package",
    )
    global_stationary = _parse_stationary(_as_dict(global_detect.get("stationary")))
    global_default_filter = ObjectFilterConfig(masks=_parse_masks(global_objects.get("mask"), 0, 0))
    global_filters_raw = _as_dict(global_objects.get("filters"))
    global_filters = {
        str(label).casefold(): _parse_object_filter(_as_dict(cfg), 0, 0, global_default_filter)
        for label, cfg in global_filters_raw.items()
    }

    bird_raw = _as_dict(doc.get("bird_classification"))
    face_raw = _as_dict(doc.get("face_recognition"))
    lpr_raw = _as_dict(doc.get("lpr"))
    genai_cfg = _parse_genai(_as_dict(doc.get("genai")))
    semantic_cfg = _parse_semantic(_as_dict(doc.get("semantic_search")))
    classifier_cfg = ClassifierConfig(
        enabled=bool(bird_raw.get("enabled", False)),
        model=str(bird_raw.get("model", "yolo11n-cls.pt")),
        target_labels=("bird",),
        threshold=float(bird_raw.get("threshold", 0.7)),
    )
    face_cfg = FaceConfig(
        enabled=bool(face_raw.get("enabled", False)),
        faces_dir=Path(str(face_raw["faces_dir"])) if face_raw.get("faces_dir") else None,
        recognition_threshold=float(face_raw.get("recognition_threshold", 0.72)),
    )
    lpr_cfg = LprConfig(
        enabled=bool(lpr_raw.get("enabled", False)),
        min_confidence=float(lpr_raw.get("min_confidence", 0.6)),
        use_genai_ocr=bool(lpr_raw.get("enabled", False) and genai_cfg.provider != "none"),
    )
    global_audio = AudioConfig(
        enabled=bool(global_audio_raw.get("enabled", False)),
        listen_labels=_as_str_tuple(global_audio_raw.get("listen")) or AudioConfig().listen_labels,
    )

    cameras_raw = _as_dict(doc.get("cameras"))
    camera_configs: list[CameraAiConfig] = []
    report_cameras: list[dict[str, object]] = []
    id_map = source_id_map or {}
    for cam_name, cam_obj in cameras_raw.items():
        cam = _as_dict(cam_obj)
        cam_detect = {**global_detect, **_as_dict(cam.get("detect"))}
        width = int(cam_detect.get("width", 0))
        height = int(cam_detect.get("height", 0))
        fps = float(cam_detect["fps"]) if "fps" in cam_detect else None
        cam_objects = _as_dict(cam.get("objects"))
        cam_track = _as_str_tuple(cam_objects.get("track")) or global_track
        cam_filters = dict(global_filters)
        for label, f_obj in _as_dict(cam_objects.get("filters")).items():
            key = str(label).casefold()
            base = cam_filters.get(key, global_default_filter)
            cam_filters[key] = _parse_object_filter(_as_dict(f_obj), width, height, base)
        cam_motion = _parse_motion(
            {**global_motion_raw, **_as_dict(cam.get("motion"))},
            width,
            height,
            default_enabled=True,
        )
        cam_zones = _parse_zones(_as_dict(cam.get("zones")), width, height)
        review_alerts = _as_dict(_as_dict(cam.get("review")).get("alerts"))
        required_zones = _as_str_tuple(review_alerts.get("required_zones")) or _as_str_tuple(
            cam.get("required_zones")
        )
        cam_stationary = _parse_stationary(
            {**_as_dict(global_detect.get("stationary")), **_as_dict(cam_detect.get("stationary"))}
        )
        onvif_auto = _as_dict(_as_dict(cam.get("onvif")).get("autotracking"))
        ptz_cfg = _parse_frigate_autotracking(onvif_auto)
        cam_audio_raw = {**global_audio_raw, **_as_dict(cam.get("audio"))}
        cam_audio = AudioConfig(
            enabled=bool(cam_audio_raw.get("enabled", False)),
            listen_labels=_as_str_tuple(cam_audio_raw.get("listen")) or global_audio.listen_labels,
        )
        source_id = id_map.get(str(cam_name), str(cam_name))
        camera_configs.append(
            CameraAiConfig(
                source_id=source_id,
                frigate_name=str(cam_name),
                stream="auto",
                inference_fps=fps,
                track_labels=cam_track,
                motion=cam_motion,
                tracker=TrackerConfig(
                    stationary=cam_stationary,
                    required_zones=required_zones,
                    default_filter=global_default_filter,
                    object_filters=cam_filters,
                    zones=cam_zones,
                ),
                ptz=ptz_cfg,
                audio=cam_audio,
                snapshots_enabled=True,
            )
        )
        inputs = _as_dict(cam.get("ffmpeg")).get("inputs", [])
        redacted_inputs = [
            {
                "path": redact_url(str(_as_dict(inp).get("path", ""))),
                "roles": list(_as_str_tuple(_as_dict(inp).get("roles"))),
            }
            for inp in (inputs if isinstance(inputs, Sequence) else [])
        ]
        report_cameras.append(
            {
                "frigate_name": str(cam_name),
                "keeppeek_source_id": source_id,
                "detect_resolution": [width, height],
                "detect_fps": fps,
                "track_labels": list(cam_track),
                "zones": [zone.name for zone in cam_zones],
                "required_zones": list(required_zones),
                "ptz_autotracking": ptz_cfg.mode != "off",
                "audio_enabled": cam_audio.enabled,
                "inputs": redacted_inputs,
            }
        )

    detectors_detected = tuple(str(key) for key in _as_dict(doc.get("detectors")))
    model_raw = _as_dict(doc.get("model"))
    model_path = str(model_raw.get("path", "auto"))
    model_spec = ModelSpec(
        model="yolo11n.pt" if model_path in {"", "auto"} else model_path,
        track_labels=global_track,
    )
    features_mapped = tuple(
        name
        for name, enabled in [
            ("motion_detection", True),
            ("zones_and_masks", any(c.tracker.zones or c.motion.masks for c in camera_configs)),
            ("stationary_suppression", global_stationary.enabled),
            ("ptz_autotracking", any(c.ptz.mode != "off" for c in camera_configs)),
            ("bird_classification", classifier_cfg.enabled),
            ("face_recognition", face_cfg.enabled),
            ("lpr", lpr_cfg.enabled),
            ("semantic_search", semantic_cfg.provider != "none"),
            ("genai_descriptions", genai_cfg.provider != "none"),
            ("audio_events", any(c.audio.enabled for c in camera_configs)),
        ]
        if enabled
    )
    manual_steps = (
        "Add each camera in KeepPeek via MCP or UI using {secret:KEY} credentials "
        "(never raw RTSP passwords).",
        "Configure recording mode and storage retention in KeepPeek config.toml "
        "instead of Frigate record/snapshots.",
        "Configure KeepPeek MQTT integration and notification rules to replace "
        "Frigate MQTT/Home Assistant automations.",
        "Create a dedicated Administrator access key for this external AI service "
        "and store it in an owner-only file.",
    )
    suite = AiSuiteConfig(
        model_spec=model_spec,
        auto_plan=model_path in {"", "auto"},
        snapshots_enabled=True,
        motion=_parse_motion(global_motion_raw, 0, 0, default_enabled=True),
        tracker=TrackerConfig(
            stationary=global_stationary,
            default_filter=global_default_filter,
            object_filters=global_filters,
        ),
        enrichments=EnrichmentConfig(
            classifier=classifier_cfg,
            face=face_cfg,
            lpr=lpr_cfg,
            genai=genai_cfg,
            semantic=semantic_cfg,
            audio=global_audio,
        ),
        cameras=tuple(camera_configs),
        migration_notes=manual_steps,
    )
    report = FrigateMigrationReport(
        cameras=tuple(report_cameras),
        model_recommendation="auto (selects YOLO11/YOLO26 size for local hardware)",
        detectors_detected=detectors_detected,
        features_mapped=features_mapped,
        keeppeek_manual_steps=manual_steps,
    )
    return suite, report


def _parse_frigate_autotracking(raw: Mapping[str, Any]) -> PtzTrackerConfig:
    if not raw or not raw.get("enabled", False):
        return PtzTrackerConfig(mode="off")
    track = _as_str_tuple(raw.get("track"))
    target: Literal["person", "vehicle", "any"] = "person"
    if len(track) > 1:
        target = "any"
    elif track and track[0].casefold() in {"car", "truck", "vehicle"}:
        target = "vehicle"
    return_preset_raw = raw.get("return_preset")
    return_preset = (
        int(return_preset_raw)
        if isinstance(return_preset_raw, int) and return_preset_raw >= 1
        else None
    )
    return PtzTrackerConfig(
        mode="mimic",
        deadzone=PTZ_DEADZONE_DEFAULT,
        speed=PTZ_SPEED_DEFAULT,
        step_ms=PTZ_STEP_MS_DEFAULT,
        cooldown_seconds=PTZ_COOLDOWN_SECONDS_DEFAULT,
        target_class=target,
        return_preset=return_preset,
        return_timeout_seconds=float(raw.get("timeout", 15.0)),
        required_zones=_as_str_tuple(raw.get("required_zones")),
    )


def load_native_ai_config(path: Path) -> AiSuiteConfig:
    """Load KeepPeek AI service YAML or JSON configuration."""
    doc = _load_structured_file(path)
    model_raw = _as_dict(doc.get("model"))
    family_str = str(model_raw.get("family", "auto")).casefold()
    task_str = str(model_raw.get("task", "auto")).casefold()
    model_spec = ModelSpec(
        model=str(model_raw.get("name", "yolo11n.pt")),
        family=cast(ModelFamily, family_str),
        task=cast(ModelTask, task_str),
        device=str(model_raw.get("device", "auto")),
        imgsz=int(model_raw.get("imgsz", 640)),
        conf=float(model_raw.get("conf", 0.25)),
        iou=float(model_raw.get("iou", 0.45)),
        half=bool(model_raw.get("half", False)),
        max_det=int(model_raw.get("max_det", 64)),
        classes=_as_str_tuple(model_raw.get("classes")),
        track_labels=_as_str_tuple(model_raw.get("track_labels")),
    )
    enrich_raw = _as_dict(doc.get("enrichments"))
    cls_raw = _as_dict(enrich_raw.get("classifier"))
    face_raw = _as_dict(enrich_raw.get("face"))
    lpr_raw = _as_dict(enrich_raw.get("lpr"))
    audio_raw = _as_dict(enrich_raw.get("audio"))
    enrichments = EnrichmentConfig(
        classifier=ClassifierConfig(
            enabled=bool(cls_raw.get("enabled", False)),
            model=str(cls_raw.get("model", "")),
            target_labels=_as_str_tuple(cls_raw.get("target_labels")) or ("bird", "animal"),
            threshold=float(cls_raw.get("threshold", 0.7)),
        ),
        face=FaceConfig(
            enabled=bool(face_raw.get("enabled", False)),
            faces_dir=Path(str(face_raw["faces_dir"])) if face_raw.get("faces_dir") else None,
            recognition_threshold=float(face_raw.get("recognition_threshold", 0.72)),
        ),
        lpr=LprConfig(
            enabled=bool(lpr_raw.get("enabled", False)),
            min_confidence=float(lpr_raw.get("min_confidence", 0.6)),
            use_genai_ocr=bool(lpr_raw.get("use_genai_ocr", False)),
        ),
        genai=_parse_genai(_as_dict(enrich_raw.get("genai"))),
        semantic=_parse_semantic(_as_dict(enrich_raw.get("semantic"))),
        audio=AudioConfig(
            enabled=bool(audio_raw.get("enabled", False)),
            min_volume_db=float(audio_raw.get("min_volume_db", -32.0)),
            cooldown_seconds=float(audio_raw.get("cooldown_seconds", 10.0)),
            listen_labels=_as_str_tuple(audio_raw.get("listen_labels"))
            or AudioConfig().listen_labels,
        ),
    )
    motion = _parse_motion(_as_dict(doc.get("motion")), 0, 0, default_enabled=False)
    cameras: list[CameraAiConfig] = []
    for cam_obj in doc.get("cameras", []) if isinstance(doc.get("cameras"), Sequence) else []:
        cam = _as_dict(cam_obj)
        sid = str(cam.get("source_id", "")).strip()
        if not sid:
            continue
        zones = _parse_zones(_as_dict(cam.get("zones")), 0, 0)
        cameras.append(
            CameraAiConfig(
                source_id=sid,
                stream=cast(StreamChoice, str(cam.get("stream", "auto"))),
                inference_fps=float(cam["inference_fps"]) if "inference_fps" in cam else None,
                track_labels=_as_str_tuple(cam.get("track_labels")),
                motion=_parse_motion(
                    _as_dict(cam.get("motion")), 0, 0, default_enabled=motion.enabled
                ),
                tracker=TrackerConfig(
                    stationary=_parse_stationary(_as_dict(cam.get("stationary"))),
                    required_zones=_as_str_tuple(cam.get("required_zones")),
                    zones=zones,
                ),
                snapshots_enabled=bool(cam.get("snapshots", doc.get("snapshots", False))),
            )
        )
    return AiSuiteConfig(
        model_spec=model_spec,
        auto_plan=bool(doc.get("auto_plan", False)),
        snapshots_enabled=bool(doc.get("snapshots", False)),
        motion=motion,
        enrichments=enrichments,
        cameras=tuple(cameras),
    )
