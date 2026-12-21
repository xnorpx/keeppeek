# SPDX-License-Identifier: AGPL-3.0-only
"""Run KeepPeek's external YOLO and Frigate-parity AI object-detection service.

Supports every Ultralytics model family (YOLO v3-v26, YOLOWorld, YOLOE, RT-DETR, NAS)
across detect/segment/pose/obb/classify tasks, automatic KeepPeek stream & model planning,
motion gating, masks, zones, stationary tracking, high-res snapshots, PTZ autotracking,
audio triggers, classification/face/LPR/GenAI/semantic enrichments, and Frigate config import.
"""

from __future__ import annotations

import argparse
import asyncio
import json
import logging
import math
import os
import stat
import threading
import uuid
from collections.abc import Callable, Sequence
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from functools import partial
from pathlib import Path
from typing import Literal
from urllib.parse import urlsplit

from detection_pipeline import (
    Detect,
    Detection,
    DetectionPipeline,
    EncodedFrame,
    Image,
    ServiceError,
    UltralyticsDetector,
    build_detection_event,
    fake_detection,
    verify_ffmpeg,
)
from enrichments import (
    GENAI_PROVIDERS,
    SEMANTIC_PROVIDERS,
    AudioConfig,
    AudioEventMonitor,
    ClassifierConfig,
    EnrichmentConfig,
    EnrichmentEngine,
    EnrichmentOutcome,
    FaceConfig,
    GenAiConfig,
    GenAiProvider,
    LprConfig,
    SemanticProvider,
    SemanticSearchConfig,
)
from frigate_config import (
    AiSuiteConfig,
    CameraAiConfig,
    load_frigate_config,
    load_native_ai_config,
)
from frigate_cv import MotionConfig, ObjectFilterConfig, StationaryConfig, TrackerConfig
from generated import webrtc_pb2 as pb
from keeppeek_client import (
    AudioPacket,
    EventAttachment,
    KeepPeekClient,
    LiteralStream,
    ProtocolError,
    SessionLostError,
    discover_capabilities,
    local_network_hostname,
)
from ptz_tracker import (
    PTZ_COOLDOWN_SECONDS_DEFAULT,
    PTZ_DEADZONE_DEFAULT,
    PTZ_MODES,
    PTZ_RETURN_TIMEOUT_SECONDS_DEFAULT,
    PTZ_SPEED_DEFAULT,
    PTZ_STEP_MS_DEFAULT,
    PTZ_TARGET_CLASSES,
    PtzTracker,
    PtzTrackerConfig,
)
from yolo_models import (
    MODEL_FAMILIES,
    MODEL_TASKS,
    CameraStreamPlan,
    ModelFamily,
    ModelSpec,
    ModelTask,
    UniversalYoloDetector,
    plan_cameras,
)

LOGGER = logging.getLogger(__name__)
DetectorKind = Literal["ultralytics", "fake"]
MAX_CONCURRENT_CAMERAS = 32


@dataclass(frozen=True)
class ServiceConfig:
    url: str
    source_id: str
    stream: LiteralStream
    detector: DetectorKind
    model: str
    fake_object_class: Literal["person", "vehicle"]
    confidence: float
    cooldown_seconds: float
    inference_fps: float
    reconnect_delay_seconds: float
    access_key_file: Path | None
    ptz: PtzTrackerConfig = field(default_factory=PtzTrackerConfig)
    source_ids: tuple[str, ...] = ()
    all_cameras: bool = False
    auto_plan: bool = False
    plan_only: bool = False
    config_file: Path | None = None
    frigate_config_file: Path | None = None
    frigate_report: bool = False
    model_family: ModelFamily = "auto"
    model_task: ModelTask = "auto"
    device: str = "auto"
    imgsz: int = 640
    classes: tuple[str, ...] = ()
    track_labels: tuple[str, ...] = ()
    snapshots: bool = False
    motion_gate: bool = False
    emit_motion_events: bool = False
    track_objects: bool = False
    enable_audio: bool = False
    audio_min_db: float = -32.0
    cls_model: str = ""
    faces_dir: Path | None = None
    enable_lpr: bool = False
    genai_provider: GenAiProvider = "none"
    genai_url: str = ""
    genai_model: str = ""
    genai_api_key_env: str = ""
    semantic_provider: SemanticProvider = "none"
    semantic_url: str = ""
    semantic_model: str = "nomic-embed-text"
    semantic_api_key_env: str = ""


def _add_ptz_arguments(parser: argparse.ArgumentParser) -> None:
    parser.add_argument(
        "--ptz-mode",
        choices=PTZ_MODES,
        default=os.environ.get("KEEPPEEK_PTZ_MODE", "off"),
    )
    parser.add_argument(
        "--ptz-deadzone",
        type=float,
        default=os.environ.get("KEEPPEEK_PTZ_DEADZONE", str(PTZ_DEADZONE_DEFAULT)),
    )
    parser.add_argument(
        "--ptz-speed",
        type=float,
        default=os.environ.get("KEEPPEEK_PTZ_SPEED", str(PTZ_SPEED_DEFAULT)),
    )
    parser.add_argument(
        "--ptz-step-ms",
        type=int,
        default=os.environ.get("KEEPPEEK_PTZ_STEP_MS", str(PTZ_STEP_MS_DEFAULT)),
    )
    parser.add_argument(
        "--ptz-cooldown-seconds",
        type=float,
        default=os.environ.get("KEEPPEEK_PTZ_COOLDOWN_SECONDS", str(PTZ_COOLDOWN_SECONDS_DEFAULT)),
    )
    parser.add_argument(
        "--ptz-target-class",
        choices=PTZ_TARGET_CLASSES,
        default=os.environ.get("KEEPPEEK_PTZ_TARGET_CLASS", "person"),
    )
    parser.add_argument(
        "--ptz-return-preset",
        type=int,
        default=(int(val) if (val := os.environ.get("KEEPPEEK_PTZ_RETURN_PRESET")) else None),
    )
    parser.add_argument(
        "--ptz-return-timeout-seconds",
        type=float,
        default=os.environ.get(
            "KEEPPEEK_PTZ_RETURN_TIMEOUT_SECONDS", str(PTZ_RETURN_TIMEOUT_SECONDS_DEFAULT)
        ),
    )


def _add_frigate_arguments(parser: argparse.ArgumentParser) -> None:
    parser.add_argument(
        "--all-cameras", action="store_true", help="Subscribe to all eligible cameras"
    )
    parser.add_argument(
        "--auto-plan",
        action="store_true",
        help="Inspect KeepPeek capabilities and choose streams and YOLO models automatically",
    )
    parser.add_argument(
        "--plan-only",
        action="store_true",
        help="Print the auto-selected stream and model plan as JSON and exit",
    )
    parser.add_argument("--config", dest="config_file", type=Path, default=None)
    parser.add_argument("--frigate-config", dest="frigate_config_file", type=Path, default=None)
    parser.add_argument(
        "--frigate-report",
        action="store_true",
        help="Print Frigate-to-KeepPeek migration report JSON and exit",
    )
    parser.add_argument("--model-family", choices=MODEL_FAMILIES, default="auto")
    parser.add_argument("--model-task", choices=MODEL_TASKS, default="auto")
    parser.add_argument("--device", default=os.environ.get("KEEPPEEK_DEVICE", "auto"))
    parser.add_argument("--imgsz", type=int, default=int(os.environ.get("KEEPPEEK_IMGSZ", "640")))
    parser.add_argument("--classes", default="", help="Open-vocabulary prompt classes (CSV)")
    parser.add_argument("--track-labels", default="", help="Tracked object labels (CSV)")
    parser.add_argument("--snapshots", action="store_true", help="Upload JPEG snapshots atomically")
    parser.add_argument("--motion-gate", action="store_true", help="Gate YOLO on pixel motion")
    parser.add_argument("--emit-motion-events", action="store_true")
    parser.add_argument("--track", dest="track_objects", action="store_true")
    parser.add_argument("--enable-audio", action="store_true")
    parser.add_argument("--audio-min-db", type=float, default=-32.0)
    parser.add_argument("--cls-model", default="", help="Secondary Ultralytics -cls model")
    parser.add_argument("--faces-dir", type=Path, default=None)
    parser.add_argument("--enable-lpr", action="store_true")
    parser.add_argument("--genai-provider", choices=GENAI_PROVIDERS, default="none")
    parser.add_argument("--genai-url", default="")
    parser.add_argument("--genai-model", default="")
    parser.add_argument("--genai-api-key-env", default="")
    parser.add_argument("--semantic-provider", choices=SEMANTIC_PROVIDERS, default="none")
    parser.add_argument("--semantic-url", default="")
    parser.add_argument("--semantic-model", default="nomic-embed-text")
    parser.add_argument("--semantic-api-key-env", default="")


def _parse_ptz_config(
    parser: argparse.ArgumentParser, namespace: argparse.Namespace
) -> PtzTrackerConfig:
    try:
        return PtzTrackerConfig(
            mode=namespace.ptz_mode,
            deadzone=float(namespace.ptz_deadzone),
            speed=float(namespace.ptz_speed),
            step_ms=int(namespace.ptz_step_ms),
            cooldown_seconds=float(namespace.ptz_cooldown_seconds),
            target_class=namespace.ptz_target_class,
            return_preset=namespace.ptz_return_preset,
            return_timeout_seconds=float(namespace.ptz_return_timeout_seconds),
        )
    except ValueError as error:
        parser.error(str(error))


def _csv_tuple(raw: str) -> tuple[str, ...]:
    return tuple(item.strip() for item in raw.split(",") if item.strip())


def _validate_service_args(parser: argparse.ArgumentParser, namespace: argparse.Namespace) -> None:
    has_targets = bool(
        namespace.source_id
        or namespace.all_cameras
        or namespace.auto_plan
        or namespace.plan_only
        or namespace.config_file
        or namespace.frigate_config_file
    )
    if not has_targets:
        parser.error(
            "--source-id, KEEPPEEK_SOURCE_ID, --all-cameras, --auto-plan, --config, "
            "or --frigate-config is required"
        )
    if namespace.frigate_report and namespace.frigate_config_file is None:
        parser.error("--frigate-report requires --frigate-config")
    if not math.isfinite(namespace.confidence) or not 0.0 <= namespace.confidence <= 1.0:
        parser.error("--confidence must be between 0 and 1")
    if not math.isfinite(namespace.cooldown_seconds) or namespace.cooldown_seconds < 0.0:
        parser.error("--cooldown-seconds must not be negative")
    if not math.isfinite(namespace.inference_fps) or namespace.inference_fps <= 0.0:
        parser.error("--inference-fps must be positive")
    if (
        not math.isfinite(namespace.reconnect_delay_seconds)
        or namespace.reconnect_delay_seconds <= 0.0
    ):
        parser.error("--reconnect-delay-seconds must be positive")
    if not 128 <= int(namespace.imgsz) <= 2048:
        parser.error("--imgsz must be between 128 and 2048")


def parse_args(arguments: Sequence[str] | None = None) -> ServiceConfig:
    parser = argparse.ArgumentParser(
        description="KeepPeek external YOLO and Frigate-parity AI object-detection service"
    )
    parser.add_argument("--url", default=os.environ.get("KEEPPEEK_URL", "http://127.0.0.1:8081"))
    parser.add_argument("--source-id", default=os.environ.get("KEEPPEEK_SOURCE_ID", ""))
    parser.add_argument(
        "--stream",
        choices=("auto", "main", "sub"),
        default=os.environ.get("KEEPPEEK_STREAM", "auto"),
    )
    parser.add_argument(
        "--detector",
        choices=("ultralytics", "fake"),
        default=os.environ.get("KEEPPEEK_DETECTOR", "ultralytics"),
    )
    parser.add_argument("--model", default=os.environ.get("KEEPPEEK_MODEL", "yolo11n.pt"))
    parser.add_argument(
        "--fake-object-class",
        choices=("person", "vehicle"),
        default=os.environ.get("KEEPPEEK_FAKE_OBJECT_CLASS", "person"),
    )
    parser.add_argument(
        "--confidence",
        type=float,
        default=float(os.environ.get("KEEPPEEK_CONFIDENCE", "0.5")),
    )
    parser.add_argument(
        "--cooldown-seconds",
        type=float,
        default=float(os.environ.get("KEEPPEEK_COOLDOWN_SECONDS", "5")),
    )
    parser.add_argument(
        "--inference-fps",
        type=float,
        default=float(os.environ.get("KEEPPEEK_INFERENCE_FPS", "1")),
    )
    parser.add_argument(
        "--reconnect-delay-seconds",
        type=float,
        default=float(os.environ.get("KEEPPEEK_RECONNECT_DELAY_SECONDS", "2")),
    )
    parser.add_argument(
        "--access-key-file",
        type=Path,
        default=(Path(value) if (value := os.environ.get("KEEPPEEK_ACCESS_KEY_FILE")) else None),
        help="Owner-only file containing the access key; the environment takes precedence",
    )
    _add_ptz_arguments(parser)
    _add_frigate_arguments(parser)
    namespace = parser.parse_args(arguments)
    _validate_service_args(parser, namespace)
    ptz_config = _parse_ptz_config(parser, namespace)
    source_ids = _csv_tuple(str(namespace.source_id))
    primary_source = source_ids[0] if source_ids else ""
    return ServiceConfig(
        url=str(namespace.url),
        source_id=primary_source,
        stream=namespace.stream,
        detector=namespace.detector,
        model=str(namespace.model),
        fake_object_class=namespace.fake_object_class,
        confidence=float(namespace.confidence),
        cooldown_seconds=float(namespace.cooldown_seconds),
        inference_fps=float(namespace.inference_fps),
        reconnect_delay_seconds=float(namespace.reconnect_delay_seconds),
        access_key_file=namespace.access_key_file,
        ptz=ptz_config,
        source_ids=source_ids,
        all_cameras=bool(namespace.all_cameras),
        auto_plan=bool(namespace.auto_plan),
        plan_only=bool(namespace.plan_only),
        config_file=namespace.config_file,
        frigate_config_file=namespace.frigate_config_file,
        frigate_report=bool(namespace.frigate_report),
        model_family=namespace.model_family,
        model_task=namespace.model_task,
        device=str(namespace.device),
        imgsz=int(namespace.imgsz),
        classes=_csv_tuple(str(namespace.classes)),
        track_labels=_csv_tuple(str(namespace.track_labels)),
        snapshots=bool(namespace.snapshots),
        motion_gate=bool(namespace.motion_gate),
        emit_motion_events=bool(namespace.emit_motion_events),
        track_objects=bool(namespace.track_objects),
        enable_audio=bool(namespace.enable_audio),
        audio_min_db=float(namespace.audio_min_db),
        cls_model=str(namespace.cls_model),
        faces_dir=namespace.faces_dir,
        enable_lpr=bool(namespace.enable_lpr),
        genai_provider=namespace.genai_provider,
        genai_url=str(namespace.genai_url),
        genai_model=str(namespace.genai_model),
        genai_api_key_env=str(namespace.genai_api_key_env),
        semantic_provider=namespace.semantic_provider,
        semantic_url=str(namespace.semantic_url),
        semantic_model=str(namespace.semantic_model),
        semantic_api_key_env=str(namespace.semantic_api_key_env),
    )


def load_access_key(config: ServiceConfig) -> str:
    environment_value = os.environ.get("KEEPPEEK_ACCESS_KEY")
    if environment_value:
        return validate_access_key(environment_value)
    path = config.access_key_file
    if path is None:
        if local_network_hostname(urlsplit(config.url).hostname):
            return ""
        raise ServiceError(
            "set KEEPPEEK_ACCESS_KEY or provide --access-key-file pointing to an owner-only file"
        )
    try:
        metadata = path.stat()
    except OSError as error:
        raise ServiceError(f"unable to read access key file: {path}") from error
    if not stat.S_ISREG(metadata.st_mode):
        raise ServiceError("access key file must be a regular file")
    if os.name != "nt" and metadata.st_mode & (stat.S_IRWXG | stat.S_IRWXO):
        raise ServiceError("access key file must not grant group or other permissions")
    try:
        value = path.read_text(encoding="utf-8").strip()
    except OSError as error:
        raise ServiceError(f"unable to read access key file: {path}") from error
    return validate_access_key(value)


def validate_access_key(value: str) -> str:
    try:
        parsed = uuid.UUID(value)
    except ValueError as error:
        raise ServiceError("KeepPeek access key must be a UUID") from error
    if parsed.int == 0:
        raise ServiceError("KeepPeek access key must not be the zero UUID")
    return str(parsed)


def _uses_universal_yolo(config: ServiceConfig, suite: AiSuiteConfig | None) -> bool:
    return bool(
        suite is not None
        or config.model_family != "auto"
        or config.model_task != "auto"
        or config.device != "auto"
        or config.imgsz != 640
        or config.classes
        or config.track_labels
        or config.all_cameras
        or config.auto_plan
        or config.track_objects
        or config.snapshots
        or config.motion_gate
        or len(config.source_ids) > 1
    )


async def _load_detector(
    config: ServiceConfig,
    *,
    model_spec: ModelSpec | None = None,
    allowed_event_types: Sequence[str] | None = None,
) -> tuple[Detect, str]:
    if config.detector == "fake":
        LOGGER.warning("using deterministic fake detector; this mode is only for tests and CI")
        return partial(fake_detection, object_class=config.fake_object_class), "deterministic-fake"
    if model_spec is None:
        LOGGER.info("loading Ultralytics model %s", config.model)
        try:
            legacy = await asyncio.to_thread(UltralyticsDetector, config.model)
        except Exception as error:
            raise ServiceError(f"unable to load Ultralytics model {config.model}") from error
        return legacy.detect, legacy.model_name
    LOGGER.info(
        "loading Ultralytics model %s family=%s task=%s device=%s imgsz=%d",
        model_spec.model,
        model_spec.family,
        model_spec.task,
        model_spec.device,
        model_spec.imgsz,
    )
    try:
        universal = await asyncio.to_thread(
            UniversalYoloDetector,
            model_spec,
            allowed_event_types=allowed_event_types,
        )
    except Exception as error:
        raise ServiceError(f"unable to load Ultralytics model {model_spec.model}") from error
    # ponytail: One lock serializes shared model inference across cameras to avoid duplicate VRAM.
    model_lock = threading.Lock()

    def detect_shared(image: Image) -> list[Detection]:
        with model_lock:
            raw = universal.detect(image)
        return [
            Detection(
                object_class=item.event_type,
                confidence=item.confidence,
                bounding_box=item.bounding_box,
                raw_label=item.raw_label,
                attributes=item.attributes,
            )
            for item in raw
        ]

    return detect_shared, universal.model_name


async def _connect_client(
    url: str,
    access_key: str,
    source_id: str,
    stream: LiteralStream,
    session_generation: int,
    frame_handler: Callable[[EncodedFrame], None],
) -> KeepPeekClient:
    client = KeepPeekClient(url, access_key, source_id, stream, session_generation, frame_handler)
    try:
        await client.connect()
    except Exception:
        await client.close()
        raise
    return client


async def _reconnect_client(
    url: str,
    access_key: str,
    source_id: str,
    stream: LiteralStream,
    reconnect_delay_seconds: float,
    generation: int,
    frame_handler: Callable[[EncodedFrame], None],
) -> tuple[KeepPeekClient, int]:
    while True:
        await asyncio.sleep(reconnect_delay_seconds)
        generation += 1
        try:
            client = await _connect_client(
                url, access_key, source_id, stream, generation, frame_handler
            )
        except (ProtocolError, SessionLostError, OSError, ValueError) as error:
            LOGGER.warning("KeepPeek reconnect failed source_id=%s: %s", source_id, error)
            continue
        return client, generation


def _activate_pipeline(
    pipeline: DetectionPipeline, client: KeepPeekClient, generation: int
) -> None:
    subscription = client.subscription
    pipeline.activate(
        generation,
        subscription.source_id,
        subscription.source_session_id,
        subscription.stream_id,
    )


def _decode_audio_packet_pcm(packet: AudioPacket) -> bytes:
    """Decode one KeepPeek audio data packet into 16-bit signed PCM bytes."""
    if packet.codec in {"pcm", "s16le", "l16"}:
        return packet.payload
    try:
        import av

        codec_name = (
            "aac" if "aac" in packet.codec else "opus" if "opus" in packet.codec else packet.codec
        )
        ctx = av.CodecContext.create(codec_name, "r")
        if packet.decoder_config:
            ctx.extradata = packet.decoder_config
        frames = ctx.decode(av.Packet(packet.payload))
        out = bytearray()
        for frame in frames:
            if not isinstance(frame, av.AudioFrame):
                continue
            arr = frame.to_ndarray()
            if arr.dtype.kind == "f":
                clipped = (arr.clip(-1.0, 1.0) * 32767.0).astype("<i2")
            else:
                clipped = arr.astype("<i2")
            out.extend(clipped.tobytes())
        return bytes(out)
    except Exception:
        return b""


async def _apply_enrichment(
    client: KeepPeekClient,
    event: pb.Event,
    outcome: EnrichmentOutcome,
    enrichment_config: EnrichmentConfig,
) -> None:
    terms: list[tuple[pb.EventSearchField.ValueType, str]] = []
    if outcome.face_name:
        terms.append((pb.EVENT_SEARCH_FIELD_FACE_NAME, outcome.face_name))
    if outcome.sub_label:
        terms.append((pb.EVENT_SEARCH_FIELD_OBJECT_CLASS, outcome.sub_label))
    if outcome.license_plate:
        terms.append((pb.EVENT_SEARCH_FIELD_TEXT, outcome.license_plate))
    if outcome.description:
        terms.append((pb.EVENT_SEARCH_FIELD_TEXT, outcome.description[:256]))
    if terms:
        await client.replace_event_search_terms(event.event_id, event.source_id, terms)
    if outcome.embedding and outcome.embedding_model_id:
        await client.set_event_search_embedding(
            event.event_id,
            event.source_id,
            outcome.embedding_model_id,
            outcome.embedding,
            model_version=enrichment_config.semantic.model_version,
            producer_id=enrichment_config.semantic.producer_id,
            event_revision=int(event.revision),
        )


def _build_enrichment_config(
    config: ServiceConfig, suite: AiSuiteConfig | None
) -> EnrichmentConfig:
    base = suite.enrichments if suite is not None else EnrichmentConfig()
    classifier = (
        ClassifierConfig(enabled=True, model=config.cls_model, device=config.device)
        if config.cls_model
        else base.classifier
    )
    face = (
        FaceConfig(enabled=True, faces_dir=config.faces_dir)
        if config.faces_dir is not None
        else base.face
    )
    lpr = (
        LprConfig(enabled=True, use_genai_ocr=config.genai_provider != "none")
        if config.enable_lpr
        else base.lpr
    )
    genai = (
        GenAiConfig(
            provider=config.genai_provider,
            base_url=config.genai_url,
            model=config.genai_model,
            api_key_env=config.genai_api_key_env,
        )
        if config.genai_provider != "none"
        else base.genai
    )
    semantic = (
        SemanticSearchConfig(
            provider=config.semantic_provider,
            base_url=config.semantic_url,
            model=config.semantic_model,
            api_key_env=config.semantic_api_key_env,
        )
        if config.semantic_provider != "none"
        else base.semantic
    )
    audio = (
        AudioConfig(enabled=True, min_volume_db=config.audio_min_db)
        if config.enable_audio
        else base.audio
    )
    return EnrichmentConfig(
        classifier=classifier, face=face, lpr=lpr, genai=genai, semantic=semantic, audio=audio
    )


async def _run_camera_worker(
    *,
    config: ServiceConfig,
    access_key: str,
    ffmpeg: Path,
    source_id: str,
    stream: LiteralStream,
    inference_fps: float,
    camera_cfg: CameraAiConfig | None,
    plan: CameraStreamPlan | None,
    enrichment_config: EnrichmentConfig,
    shared_detector: tuple[Detect, str] | None = None,
    model_spec: ModelSpec | None = None,
) -> None:
    ptz_cfg = camera_cfg.ptz if camera_cfg is not None else config.ptz
    ptz_tracker = PtzTracker(ptz_cfg)
    enrichment_engine = EnrichmentEngine(enrichment_config)
    audio_cfg = camera_cfg.audio if camera_cfg is not None else enrichment_config.audio
    audio_enabled = audio_cfg.enabled and (plan is None or plan.audio_enabled)
    audio_monitor = AudioEventMonitor(audio_cfg) if audio_enabled else None
    snapshots_on = bool(
        config.snapshots or (camera_cfg is not None and camera_cfg.snapshots_enabled)
    )
    motion_cfg: MotionConfig | None = None
    if camera_cfg is not None and camera_cfg.motion.enabled:
        motion_cfg = camera_cfg.motion
    elif config.motion_gate or config.emit_motion_events:
        motion_cfg = MotionConfig(enabled=True, emit_motion_events=config.emit_motion_events)
    tracker_cfg: TrackerConfig | None = None
    if camera_cfg is not None:
        tracker_cfg = camera_cfg.tracker
    elif config.track_objects or snapshots_on:
        tracker_cfg = TrackerConfig(
            default_filter=ObjectFilterConfig(
                min_score=max(0.1, config.confidence - 0.1), threshold=config.confidence
            ),
            stationary=StationaryConfig(enabled=True),
        )

    pipeline: DetectionPipeline | None = None
    active_client: KeepPeekClient | None = None
    generation = 1
    stopping = False
    audio_tasks: set[asyncio.Task[None]] = set()

    def handle_frame(frame: EncodedFrame) -> None:
        if pipeline is not None:
            pipeline.submit_frame(frame)

    def handle_audio(packet: AudioPacket) -> None:
        if stopping or audio_monitor is None or active_client is None or len(audio_tasks) >= 4:
            return
        pcm = _decode_audio_packet_pcm(packet)
        trigger = audio_monitor.evaluate_pcm_s16(pcm, packet.timestamp)
        if trigger is None:
            return
        client = active_client
        sub = client.subscription
        event = build_detection_event(
            event_id=str(uuid.uuid4()),
            revision=1,
            source_id=sub.source_id,
            source_session_id=sub.source_session_id,
            stream_id=sub.stream_id,
            model_name="audio-rms",
            event_type="sound",
            start_time=trigger.timestamp,
            confidence=trigger.confidence,
            bounding_box=(0.0, 0.0, 1.0, 1.0),
            text=trigger.transcript or f"Sound detected ({trigger.volume_db:.1f} dBFS)",
            raw_label=trigger.label,
            extra_payload={"volume_db": trigger.volume_db, "audio_label": trigger.label},
            media_kind=pb.MEDIA_KIND_AUDIO,
        )
        task = asyncio.create_task(client.publish_event(event, client.generation))
        audio_tasks.add(task)
        task.add_done_callback(audio_tasks.discard)

    def dispatch_ptz(detections: Sequence[Detection], observed_generation: int) -> None:
        client = active_client
        if stopping or client is None or client.generation != observed_generation:
            return
        ptz_tracker.submit(client.subscription.source_id, detections, config.confidence, client)

    async def publish(event: pb.Event, event_generation: int) -> None:
        client = active_client
        if client is None or client.generation != event_generation:
            raise SessionLostError("no active KeepPeek session for detection publication")
        await client.publish_event(event, event_generation)

    async def publish_with_attachment(
        event: pb.Event, jpeg: bytes, snap_ts: datetime, event_generation: int
    ) -> None:
        client = active_client
        if client is None or client.generation != event_generation:
            raise SessionLostError("no active KeepPeek session for snapshot publication")
        attachment = EventAttachment(
            attachment_id="snapshot-0",
            attachment_type="snapshot",
            content_type="image/jpeg",
            timestamp=snap_ts if snap_ts.tzinfo is not None else snap_ts.replace(tzinfo=UTC),
            payload=jpeg,
        )
        await client.publish_event_with_attachment(event, attachment, event_generation)
        if client.needs_session_rotation:
            LOGGER.info(
                "rotating KeepPeek session source_id=%s near 64-ID publication cap", source_id
            )
            await client.close()

    async def fetch_high_res_snapshot() -> bytes | None:
        if plan is None or plan.snapshot_strategy != "camera_snapshot" or active_client is None:
            return None
        return await active_client.get_camera_snapshot(source_id)

    async def on_enriched(
        event: pb.Event, outcome: EnrichmentOutcome, event_generation: int
    ) -> None:
        client = active_client
        if stopping or client is None or client.generation != event_generation:
            return
        await _apply_enrichment(client, event, outcome, enrichment_config)

    try:
        # Do not initialize a model, which may download weights, until KeepPeek has accepted media.
        active_client = await _connect_client(
            config.url, access_key, source_id, stream, generation, handle_frame
        )
        if shared_detector is not None:
            detect, model_name = shared_detector
        else:
            allowed = active_client.advertised_event_types(source_id) or None
            detect, model_name = await _load_detector(
                config, model_spec=model_spec, allowed_event_types=allowed
            )
        pipeline = DetectionPipeline(
            ffmpeg,
            detect,
            model_name,
            publish,
            timedelta(seconds=1.0 / inference_fps),
            timedelta(seconds=config.cooldown_seconds),
            config.confidence,
            on_detections=dispatch_ptz if ptz_cfg.mode != "off" else None,
            motion_config=motion_cfg,
            tracker_config=tracker_cfg,
            publish_with_attachment=publish_with_attachment if snapshots_on else None,
            fetch_snapshot=fetch_high_res_snapshot if snapshots_on else None,
            enrichment_engine=enrichment_engine,
            on_event_enriched=on_enriched,
        )
        pipeline.start()
        _activate_pipeline(pipeline, active_client, generation)
        if audio_monitor is not None:
            try:
                await active_client.subscribe_audio(f"audio-{source_id}", handle_audio)
            except ProtocolError as error:
                LOGGER.warning("audio subscription unavailable source_id=%s: %s", source_id, error)
        while True:
            await active_client.wait_until_lost()
            pipeline.deactivate()
            await ptz_tracker.cancel_and_wait()
            await active_client.close()
            active_client = None
            LOGGER.warning("KeepPeek session lost source_id=%s; inference paused", source_id)
            active_client, generation = await _reconnect_client(
                config.url,
                access_key,
                source_id,
                stream,
                config.reconnect_delay_seconds,
                generation,
                handle_frame,
            )
            _activate_pipeline(pipeline, active_client, generation)
            if audio_monitor is not None:
                try:
                    await active_client.subscribe_audio(f"audio-{source_id}", handle_audio)
                except ProtocolError as error:
                    LOGGER.warning(
                        "audio subscription unavailable source_id=%s: %s", source_id, error
                    )
            LOGGER.info("KeepPeek session restored source_id=%s", source_id)
    finally:
        stopping = True
        for task in list(audio_tasks):
            task.cancel()
        if pipeline is not None:
            await pipeline.stop()
        await ptz_tracker.cancel_and_wait()
        if active_client is not None:
            await active_client.close()


def _load_suite_config(
    config: ServiceConfig,
) -> tuple[AiSuiteConfig | None, dict[str, object] | None]:
    if config.frigate_config_file is not None:
        suite, report = load_frigate_config(config.frigate_config_file)
        return suite, report.to_dict()
    if config.config_file is not None:
        return load_native_ai_config(config.config_file), None
    return None, None


async def run_service(config: ServiceConfig) -> None:
    suite, report_dict = _load_suite_config(config)
    if config.frigate_report and report_dict is not None:
        print(json.dumps(report_dict, indent=2, sort_keys=True))
        return

    ffmpeg = verify_ffmpeg()
    access_key = load_access_key(config)
    enrichment_config = _build_enrichment_config(config, suite)
    needs_discovery = bool(
        config.all_cameras
        or config.auto_plan
        or config.plan_only
        or (suite is not None and suite.auto_plan)
    )
    if not needs_discovery and len(config.source_ids) <= 1 and suite is None:
        use_universal = _uses_universal_yolo(config, None)
        spec = (
            ModelSpec(
                model=config.model,
                family=config.model_family,
                task=config.model_task,
                device=config.device,
                imgsz=config.imgsz,
                conf=max(0.05, min(config.confidence, 0.5)),
                classes=config.classes,
                track_labels=config.track_labels,
            )
            if use_universal
            else None
        )
        await _run_camera_worker(
            config=config,
            access_key=access_key,
            ffmpeg=ffmpeg,
            source_id=config.source_id,
            stream=config.stream,
            inference_fps=config.inference_fps,
            camera_cfg=None,
            plan=None,
            enrichment_config=enrichment_config,
            model_spec=spec,
        )
        return

    requested_ids = config.source_ids or (
        tuple(c.source_id for c in suite.cameras) if suite else ()
    )
    capabilities = await discover_capabilities(config.url, access_key)
    preferred_model = (
        "auto"
        if (config.auto_plan or config.plan_only)
        else (suite.model_spec.model if suite else config.model)
    )
    plan = plan_cameras(
        capabilities,
        requested_source_ids=requested_ids,
        preferred_stream=config.stream,
        preferred_model=preferred_model,
        model_family=config.model_family,
        preferred_device=config.device,
        want_audio=enrichment_config.audio.enabled,
        want_high_res_snapshots=bool(config.snapshots or (suite and suite.snapshots_enabled)),
        want_high_detail=bool(enrichment_config.face.enabled or enrichment_config.lpr.enabled),
    )
    if config.plan_only:
        print(json.dumps(plan.to_dict(), indent=2, sort_keys=True))
        return
    active_plans = plan.active_cameras[:MAX_CONCURRENT_CAMERAS]
    if not active_plans:
        raise ServiceError("no eligible online KeepPeek cameras were found for AI analysis")

    union_event_types = sorted({et for item in active_plans for et in item.advertised_event_types})
    model_spec = ModelSpec(
        model=plan.recommended_model,
        family=plan.recommended_family,
        task=config.model_task,
        device=plan.recommended_device,
        imgsz=active_plans[0].imgsz,
        conf=max(0.05, min(config.confidence, 0.5)),
        classes=config.classes or (suite.model_spec.classes if suite else ()),
        track_labels=config.track_labels or (suite.model_spec.track_labels if suite else ()),
    )
    shared_detector = await _load_detector(
        config, model_spec=model_spec, allowed_event_types=union_event_types or None
    )
    camera_cfg_map = {cam.source_id: cam for cam in (suite.cameras if suite else ())}

    def _effective_fps(cam_plan: CameraStreamPlan) -> float:
        cam_cfg = camera_cfg_map.get(cam_plan.source_id)
        if cam_cfg is not None and cam_cfg.inference_fps is not None:
            return cam_cfg.inference_fps
        return cam_plan.inference_fps

    workers = [
        _run_camera_worker(
            config=config,
            access_key=access_key,
            ffmpeg=ffmpeg,
            source_id=cam_plan.source_id,
            stream=cam_plan.detect_stream or "auto",
            inference_fps=_effective_fps(cam_plan),
            camera_cfg=camera_cfg_map.get(cam_plan.source_id),
            plan=cam_plan,
            enrichment_config=enrichment_config,
            shared_detector=shared_detector,
        )
        for cam_plan in active_plans
    ]
    await asyncio.gather(*workers)


def main(arguments: Sequence[str] | None = None) -> int:
    logging.basicConfig(level=logging.INFO, format="%(levelname)s %(message)s")
    try:
        config = parse_args(arguments)
        asyncio.run(run_service(config))
    except KeyboardInterrupt:
        LOGGER.info("object-detection service stopped")
    except (ServiceError, ValueError) as error:
        LOGGER.error("%s", error)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
