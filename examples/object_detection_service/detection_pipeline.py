# SPDX-License-Identifier: AGPL-3.0-only
"""Bounded decode, inference, and publication pipeline for the demonstration service."""

from __future__ import annotations

import asyncio
import contextlib
import io
import logging
import math
import shutil
import subprocess
import uuid
from collections.abc import Awaitable, Callable, Mapping, Sequence
from dataclasses import dataclass
from datetime import datetime, timedelta
from pathlib import Path
from typing import TYPE_CHECKING, Literal

import numpy as np
import numpy.typing as npt
from google.protobuf import struct_pb2, timestamp_pb2

from generated import webrtc_pb2 as pb
from yolo_models import EventTypeName, RawDetection

if TYPE_CHECKING:
    from enrichments import EnrichmentEngine, EnrichmentOutcome
    from frigate_cv import MotionConfig, MotionDetector, ObjectTracker, TrackedObject, TrackerConfig

LOGGER = logging.getLogger(__name__)
CodecName = Literal["h264", "h265"]
Image = npt.NDArray[np.uint8]

FFMPEG_INSTALL_HELP = (
    "Install FFmpeg and put ffmpeg on PATH: macOS `brew install ffmpeg`; "
    "Windows `winget install Gyan.FFmpeg` or `choco install ffmpeg`; "
    "Linux `apt install ffmpeg`, `dnf install ffmpeg`, or `pacman -S ffmpeg`."
)
MAX_DECODED_FRAME_BYTES = 24 * 1024 * 1024
MAX_JPEG_EVIDENCE_BYTES = 8 * 1024 * 1024
MAX_PPM_HEADER_BYTES = 1024
MAX_FFMPEG_STDERR_BYTES = 300


class ServiceError(RuntimeError):
    """An actionable service failure safe to display to an operator."""


class DecodeError(ServiceError):
    """An encoded frame or FFmpeg decoder failure."""


class BoundedLatestQueue[T]:
    """A count- and byte-bounded queue that evicts the oldest work first."""

    def __init__(self, max_items: int, max_bytes: int, size_of: Callable[[T], int]) -> None:
        if max_items < 1 or max_bytes < 1:
            raise ValueError("queue limits must be positive")
        self._queue: asyncio.Queue[tuple[T, int]] = asyncio.Queue(maxsize=max_items)
        self._max_bytes = max_bytes
        self._size_of = size_of
        self._bytes = 0
        self.dropped = 0

    @property
    def count(self) -> int:
        return self._queue.qsize()

    @property
    def byte_size(self) -> int:
        return self._bytes

    def put_latest(self, item: T) -> bool:
        item_bytes = self._size_of(item)
        if item_bytes < 0:
            raise ValueError("queue item size must not be negative")
        if item_bytes > self._max_bytes:
            self.dropped += 1
            return False
        while self._queue.full() or self._bytes + item_bytes > self._max_bytes:
            _, removed_bytes = self._queue.get_nowait()
            self._bytes -= removed_bytes
            self.dropped += 1
        self._queue.put_nowait((item, item_bytes))
        self._bytes += item_bytes
        return True

    async def get(self) -> T:
        item, item_bytes = await self._queue.get()
        self._bytes -= item_bytes
        return item

    def clear(self) -> None:
        while not self._queue.empty():
            _, item_bytes = self._queue.get_nowait()
            self._bytes -= item_bytes


@dataclass(frozen=True)
class EncodedFrame:
    codec: CodecName
    timestamp: datetime
    payload: bytes
    key_frame: bool
    generation: int
    frame_number: int | None = None


@dataclass(frozen=True)
class DecodedFrame:
    timestamp: datetime
    image: Image
    generation: int


@dataclass(frozen=True)
class JpegEvidence:
    timestamp: datetime
    width: int
    height: int
    payload: bytes


@dataclass(frozen=True)
class Detection:
    object_class: EventTypeName
    confidence: float
    bounding_box: tuple[float, float, float, float]
    raw_label: str = ""
    sub_label: str | None = None
    zones: tuple[str, ...] = ()
    track_id: int | None = None
    stationary: bool = False
    attributes: Mapping[str, object] | None = None


class UltralyticsDetector:
    def __init__(self, model_name: str) -> None:
        from ultralytics import YOLO

        self._model = YOLO(model_name)
        self.model_name = model_name

    def detect(self, image: Image) -> list[Detection]:
        results = self._model.predict(source=image, verbose=False)
        detections: list[Detection] = []
        for result in results:
            boxes = result.boxes
            if boxes is None:
                continue
            classes = boxes.cls.tolist()
            confidences = boxes.conf.tolist()
            coordinates = boxes.xyxy.tolist()
            for class_index, confidence, xyxy in zip(
                classes, confidences, coordinates, strict=True
            ):
                source_class = result.names.get(int(class_index), "")
                object_class = normalize_object_class(source_class)
                if object_class is None:
                    continue
                detections.append(
                    Detection(
                        object_class=object_class,
                        confidence=float(confidence),
                        bounding_box=normalize_bounding_box(xyxy, image.shape[1], image.shape[0]),
                    )
                )
        return detections


def fake_detection(
    image: Image, object_class: Literal["person", "vehicle"] = "person"
) -> list[Detection]:
    if image.size == 0:
        return []
    return [Detection(object_class, 0.9, (0.2, 0.2, 0.5, 0.6))]


def normalize_object_class(value: str) -> Literal["person", "vehicle"] | None:
    normalized = value.casefold()
    if normalized == "person":
        return "person"
    if normalized in {"bicycle", "bus", "car", "motorcycle", "truck"}:
        return "vehicle"
    return None


def normalize_bounding_box(
    xyxy: Sequence[float], width: int, height: int
) -> tuple[float, float, float, float]:
    if len(xyxy) != 4 or width < 1 or height < 1:
        raise ValueError("detection bounding box or image dimensions are invalid")
    coordinates = tuple(float(value) for value in xyxy)
    if not all(math.isfinite(value) for value in coordinates):
        raise ValueError("detection bounding box coordinates must be finite")
    x1, y1, x2, y2 = coordinates
    left = min(max(x1 / width, 0.0), 1.0)
    top = min(max(y1 / height, 0.0), 1.0)
    right = min(max(x2 / width, left), 1.0)
    bottom = min(max(y2 / height, top), 1.0)
    return left, top, right - left, bottom - top


def avcc_to_annex_b(payload: bytes) -> bytes:
    output = bytearray()
    offset = 0
    while offset < len(payload):
        if len(payload) - offset < 4:
            raise DecodeError("encoded access unit ends inside a NAL length")
        nal_length = int.from_bytes(payload[offset : offset + 4], "big")
        offset += 4
        if nal_length < 1 or nal_length > len(payload) - offset:
            raise DecodeError("encoded access unit contains an invalid NAL length")
        output.extend(b"\x00\x00\x00\x01")
        output.extend(payload[offset : offset + nal_length])
        offset += nal_length
    if not output:
        raise DecodeError("encoded access unit is empty")
    return bytes(output)


def verify_ffmpeg(executable: str | None = None) -> Path:
    resolved = executable or shutil.which("ffmpeg")
    if resolved is None:
        raise ServiceError(f"ffmpeg was not found on PATH. {FFMPEG_INSTALL_HELP}")
    path = Path(resolved)
    try:
        completed = subprocess.run(
            [str(path), "-version"],
            check=False,
            capture_output=True,
            text=True,
            timeout=10,
        )
    except (OSError, subprocess.SubprocessError) as error:
        raise ServiceError(f"ffmpeg could not be executed. {FFMPEG_INSTALL_HELP}") from error
    if completed.returncode != 0 or not completed.stdout.startswith("ffmpeg version"):
        raise ServiceError(f"ffmpeg -version failed. {FFMPEG_INSTALL_HELP}")
    return path


async def read_stream_limited(
    stream: asyncio.StreamReader, max_bytes: int, description: str
) -> bytes:
    output = bytearray()
    while True:
        chunk = await stream.read(min(64 * 1024, max_bytes + 1 - len(output)))
        if not chunk:
            return bytes(output)
        output.extend(chunk)
        if len(output) > max_bytes:
            raise DecodeError(f"ffmpeg {description} exceeded {max_bytes} bytes")


async def _read_stream_prefix(stream: asyncio.StreamReader, max_bytes: int) -> bytes:
    output = bytearray()
    while chunk := await stream.read(64 * 1024):
        remaining = max_bytes - len(output)
        if remaining > 0:
            output.extend(chunk[:remaining])
    return bytes(output)


async def _communicate_limited(
    process: asyncio.subprocess.Process,
    payload: bytes,
    maximum_output_bytes: int,
    output_description: str,
) -> tuple[bytes, bytes]:
    stdin = process.stdin
    stdout = process.stdout
    stderr = process.stderr
    if stdin is None or stdout is None or stderr is None:
        raise DecodeError("ffmpeg subprocess pipes are unavailable")
    stdout_task = asyncio.create_task(
        read_stream_limited(stdout, maximum_output_bytes, output_description)
    )
    stderr_task = asyncio.create_task(_read_stream_prefix(stderr, MAX_FFMPEG_STDERR_BYTES))
    try:
        try:
            stdin.write(payload)
            await stdin.drain()
        except (BrokenPipeError, ConnectionResetError):
            pass
        finally:
            stdin.close()
        output, error_output = await asyncio.gather(stdout_task, stderr_task)
        await process.wait()
        return output, error_output
    except BaseException:
        if process.returncode is None:
            with contextlib.suppress(ProcessLookupError):
                process.kill()
        await process.wait()
        await asyncio.gather(stdout_task, stderr_task, return_exceptions=True)
        raise


async def decode_access_unit(ffmpeg: Path, frame: EncodedFrame) -> DecodedFrame:
    if not frame.payload.startswith((b"\x00\x00\x00\x01", b"\x00\x00\x01")):
        raise DecodeError("encoded access unit must be Annex-B")
    annex_b = frame.payload
    input_format = "h264" if frame.codec == "h264" else "hevc"
    process = await asyncio.create_subprocess_exec(
        str(ffmpeg),
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        input_format,
        "-i",
        "pipe:0",
        "-frames:v",
        "1",
        "-f",
        "image2pipe",
        "-vcodec",
        "ppm",
        "pipe:1",
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    try:
        stdout, stderr = await asyncio.wait_for(
            _communicate_limited(
                process,
                annex_b,
                MAX_DECODED_FRAME_BYTES + MAX_PPM_HEADER_BYTES,
                "decoded frame",
            ),
            timeout=10,
        )
    except TimeoutError as error:
        raise DecodeError("ffmpeg timed out while decoding a camera keyframe") from error
    if process.returncode != 0:
        detail = stderr.decode("utf-8", errors="replace")[:300].strip()
        raise DecodeError(f"ffmpeg rejected a camera keyframe: {detail or 'unknown error'}")
    return DecodedFrame(
        timestamp=frame.timestamp,
        image=parse_ppm(stdout),
        generation=frame.generation,
    )


async def encode_jpeg_evidence(ffmpeg: Path, frame: DecodedFrame) -> JpegEvidence:
    if frame.image.ndim != 3 or frame.image.shape[2] != 3 or frame.image.dtype != np.uint8:
        raise DecodeError("high-quality evidence frame must be an RGB image")
    height, width, _ = frame.image.shape
    if width < 1 or height < 1 or frame.image.nbytes > MAX_DECODED_FRAME_BYTES:
        raise DecodeError("high-quality evidence frame has invalid dimensions")
    process = await asyncio.create_subprocess_exec(
        str(ffmpeg),
        "-hide_banner",
        "-loglevel",
        "error",
        "-f",
        "rawvideo",
        "-pixel_format",
        "rgb24",
        "-video_size",
        f"{width}x{height}",
        "-i",
        "pipe:0",
        "-frames:v",
        "1",
        "-f",
        "image2pipe",
        "-vcodec",
        "mjpeg",
        "-q:v",
        "2",
        "pipe:1",
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    try:
        output, error_output = await asyncio.wait_for(
            _communicate_limited(
                process,
                frame.image.tobytes(),
                MAX_JPEG_EVIDENCE_BYTES,
                "JPEG evidence",
            ),
            timeout=10,
        )
    except TimeoutError as error:
        raise DecodeError("ffmpeg timed out while encoding JPEG evidence") from error
    if process.returncode != 0:
        detail = error_output.decode("utf-8", errors="replace")[:300].strip()
        raise DecodeError(f"ffmpeg could not encode JPEG evidence: {detail or 'unknown error'}")
    if not output.startswith(b"\xff\xd8") or not output.endswith(b"\xff\xd9"):
        raise DecodeError("ffmpeg returned invalid JPEG evidence")
    return JpegEvidence(frame.timestamp, width, height, output)


def parse_ppm(payload: bytes) -> Image:
    stream = io.BytesIO(payload)

    def token() -> bytes:
        while True:
            value = stream.read(1)
            if not value:
                raise DecodeError("ffmpeg returned a truncated PPM frame")
            if value == b"#":
                stream.readline()
                continue
            if not value.isspace():
                break
        result = bytearray(value)
        while True:
            value = stream.read(1)
            if not value or value.isspace():
                return bytes(result)
            result.extend(value)

    if token() != b"P6":
        raise DecodeError("ffmpeg did not return a binary PPM frame")
    try:
        width = int(token())
        height = int(token())
        maximum = int(token())
    except ValueError as error:
        raise DecodeError("ffmpeg returned invalid PPM dimensions") from error
    if width < 1 or height < 1 or maximum != 255:
        raise DecodeError("ffmpeg returned an unsupported PPM frame")
    expected_bytes = width * height * 3
    if expected_bytes > MAX_DECODED_FRAME_BYTES:
        raise DecodeError("ffmpeg returned an oversized PPM frame")
    pixels = stream.read()
    if len(pixels) != expected_bytes:
        raise DecodeError("ffmpeg returned a malformed PPM pixel payload")
    return np.frombuffer(pixels, dtype=np.uint8).reshape((height, width, 3)).copy()


def select_detections(
    detections: Sequence[Detection],
    timestamp: datetime,
    last_published: dict[str, datetime],
    cooldown: timedelta,
    confidence_threshold: float,
) -> list[Detection]:
    highest: dict[str, Detection] = {}
    for detection in detections:
        if not math.isfinite(detection.confidence) or detection.confidence < confidence_threshold:
            continue
        previous = highest.get(detection.object_class)
        if previous is None or detection.confidence > previous.confidence:
            highest[detection.object_class] = detection

    selected: list[Detection] = []
    for object_class in sorted(highest):
        last = last_published.get(object_class)
        if last is not None and timestamp - last < cooldown:
            continue
        last_published[object_class] = timestamp
        selected.append(highest[object_class])
    return selected


Detect = Callable[[Image], list[Detection]]
OnDetections = Callable[[Sequence[Detection], int], None]
Publish = Callable[[pb.Event, int], Awaitable[None]]
PublishWithAttachment = Callable[[pb.Event, bytes, datetime, int], Awaitable[None]]
FetchSnapshot = Callable[[], Awaitable[bytes | None]]
OnEventEnriched = Callable[[pb.Event, "EnrichmentOutcome", int], Awaitable[None]]

ENCODED_QUEUE_ITEMS = 4
ENCODED_QUEUE_BYTES = 8 * 1024 * 1024
INFERENCE_QUEUE_ITEMS = 1
INFERENCE_QUEUE_BYTES = MAX_DECODED_FRAME_BYTES
PUBLICATION_QUEUE_ITEMS = 16
PUBLICATION_QUEUE_BYTES = 16 * 1024
MAX_ENRICHMENT_TASKS = 8


def _struct_value(value: object) -> struct_pb2.Value:
    if value is None:
        return struct_pb2.Value(null_value=struct_pb2.NULL_VALUE)
    if isinstance(value, bool):
        return struct_pb2.Value(bool_value=value)
    if isinstance(value, (int, float)):
        return struct_pb2.Value(number_value=float(value))
    if isinstance(value, str):
        return struct_pb2.Value(string_value=value)
    if isinstance(value, Sequence) and not isinstance(value, (bytes, bytearray)):
        return struct_pb2.Value(
            list_value=struct_pb2.ListValue(values=[_struct_value(item) for item in value[:64]])
        )
    if isinstance(value, Mapping):
        return struct_pb2.Value(
            struct_value=struct_pb2.Struct(
                fields={str(k)[:128]: _struct_value(v) for k, v in list(value.items())[:64]}
            )
        )
    return struct_pb2.Value(string_value=str(value))


def build_detection_event(
    *,
    event_id: str,
    revision: int,
    source_id: str,
    source_session_id: str,
    stream_id: str,
    model_name: str,
    event_type: str,
    start_time: datetime,
    confidence: float,
    bounding_box: tuple[float, float, float, float],
    end_time: datetime | None = None,
    zone: str | None = None,
    text: str | None = None,
    raw_label: str = "",
    sub_label: str | None = None,
    zones: Sequence[str] = (),
    entered_zones: Sequence[str] = (),
    track_id: int | None = None,
    stationary: bool = False,
    extra_payload: Mapping[str, object] | None = None,
    media_kind: pb.MediaKind.ValueType = pb.MEDIA_KIND_VIDEO,
) -> pb.Event:
    """Build a bounded KeepPeek protobuf Event with Frigate-compatible metadata."""
    start_ts = timestamp_pb2.Timestamp()
    start_ts.FromDatetime(start_time)
    x, y, width, height = bounding_box
    fields: dict[str, struct_pb2.Value] = {
        "object_class": _struct_value(event_type),
        "stream_id": _struct_value(stream_id),
        "model": _struct_value(model_name),
    }
    if raw_label and raw_label != event_type:
        fields["raw_label"] = _struct_value(raw_label)
    if sub_label:
        fields["sub_label"] = _struct_value(sub_label)
    if zones:
        fields["zones"] = _struct_value(list(zones))
    if entered_zones:
        fields["entered_zones"] = _struct_value(list(entered_zones))
    if track_id is not None:
        fields["track_id"] = _struct_value(track_id)
    if stationary:
        fields["stationary"] = _struct_value(True)
    if extra_payload:
        for key, value in extra_payload.items():
            if key not in fields:
                fields[key] = _struct_value(value)
    event = pb.Event(
        event_id=event_id,
        revision=revision,
        source_id=source_id,
        media_kind=media_kind,
        origin=pb.EVENT_ORIGIN_KEEPPEEK,
        event_type=event_type,
        start_time=start_ts,
        confidence=min(max(float(confidence), 0.0), 1.0),
        bounding_box=pb.EventBoundingBox(x=x, y=y, width=width, height=height),
        payload=struct_pb2.Struct(fields=fields),
        source_session_id=source_session_id,
    )
    if end_time is not None and end_time >= start_time:
        end_ts = timestamp_pb2.Timestamp()
        end_ts.FromDatetime(end_time)
        event.end_time.CopyFrom(end_ts)
    if zone:
        event.zone = zone
    if text:
        event.text = text[:4096]
    return event


class DetectionPipeline:
    def __init__(
        self,
        ffmpeg: Path,
        detect: Detect,
        model_name: str,
        publish: Publish,
        inference_interval: timedelta,
        cooldown: timedelta,
        confidence_threshold: float,
        on_detections: OnDetections | None = None,
        *,
        motion_config: MotionConfig | None = None,
        tracker_config: TrackerConfig | None = None,
        publish_with_attachment: PublishWithAttachment | None = None,
        fetch_snapshot: FetchSnapshot | None = None,
        enrichment_engine: EnrichmentEngine | None = None,
        on_event_enriched: OnEventEnriched | None = None,
    ) -> None:
        self._ffmpeg = ffmpeg
        self._detect = detect
        self._model_name = model_name
        self._publish = publish
        self._publish_with_attachment = publish_with_attachment
        self._fetch_snapshot = fetch_snapshot
        self._enrichment_engine = enrichment_engine
        self._on_event_enriched = on_event_enriched
        self._inference_interval = inference_interval
        self._cooldown = cooldown
        self._confidence_threshold = confidence_threshold
        self._on_detections = on_detections
        self._motion_config = motion_config
        self._motion_detector: MotionDetector | None = None
        self._tracker: ObjectTracker | None = None
        if motion_config is not None:
            from frigate_cv import MotionDetector as _MotionDetector

            self._motion_detector = _MotionDetector(motion_config)
        if tracker_config is not None:
            from frigate_cv import ObjectTracker as _ObjectTracker

            self._tracker = _ObjectTracker(tracker_config)
        self.encoded_queue = BoundedLatestQueue[EncodedFrame](
            ENCODED_QUEUE_ITEMS, ENCODED_QUEUE_BYTES, lambda frame: len(frame.payload)
        )
        self.inference_queue = BoundedLatestQueue[DecodedFrame](
            INFERENCE_QUEUE_ITEMS,
            INFERENCE_QUEUE_BYTES,
            lambda frame: int(frame.image.nbytes),
        )
        self.publication_queue = BoundedLatestQueue[tuple[pb.Event, int]](
            PUBLICATION_QUEUE_ITEMS,
            PUBLICATION_QUEUE_BYTES,
            lambda item: item[0].ByteSize() + 8,
        )
        self._last_published: dict[str, datetime] = {}
        self._generation = 0
        self._source_id = ""
        self._source_session_id = ""
        self._stream_id = ""
        self._last_submitted: datetime | None = None
        self._tasks: list[asyncio.Task[None]] = []
        self._enrichment_tasks: set[asyncio.Task[None]] = set()
        self._pending_snapshots: dict[tuple[str, int], tuple[Image, datetime]] = {}

    def start(self) -> None:
        if self._tasks:
            raise RuntimeError("detection pipeline is already running")
        self._tasks = [
            asyncio.create_task(self._decode_loop(), name="detector-decode"),
            asyncio.create_task(self._inference_loop(), name="detector-inference"),
            asyncio.create_task(self._publication_loop(), name="detector-publication"),
        ]

    async def stop(self) -> None:
        self.deactivate()
        for task in self._tasks:
            task.cancel()
        await asyncio.gather(*self._tasks, return_exceptions=True)
        self._tasks.clear()

    def activate(
        self, generation: int, source_id: str, source_session_id: str, stream_id: str
    ) -> None:
        self.deactivate()
        self._generation = generation
        self._source_id = source_id
        self._source_session_id = source_session_id
        self._stream_id = stream_id

    def deactivate(self) -> None:
        self._generation = 0
        self._source_id = ""
        self._source_session_id = ""
        self._stream_id = ""
        self._last_submitted = None
        # A source-session replacement invalidates partial frames and every queued result.
        self._last_published.clear()
        self._pending_snapshots.clear()
        if self._motion_detector is not None:
            self._motion_detector.reset()
        if self._tracker is not None:
            self._tracker.reset()
        for task in list(self._enrichment_tasks):
            task.cancel()
        self._enrichment_tasks.clear()
        self.encoded_queue.clear()
        self.inference_queue.clear()
        self.publication_queue.clear()

    def submit_frame(self, frame: EncodedFrame) -> None:
        if frame.generation != self._generation or self._generation == 0:
            return
        if not frame.key_frame:
            return
        # A fresh one-shot FFmpeg process needs a random-access unit with parameter sets.
        if (
            self._last_submitted is not None
            and frame.timestamp - self._last_submitted < self._inference_interval
        ):
            return
        self._last_submitted = frame.timestamp
        self.encoded_queue.put_latest(frame)

    async def _decode_loop(self) -> None:
        while True:
            frame = await self.encoded_queue.get()
            if frame.generation != self._generation:
                continue
            try:
                decoded = await decode_access_unit(self._ffmpeg, frame)
            except DecodeError as error:
                LOGGER.warning("camera keyframe decode failed: %s", error)
                continue
            if decoded.generation == self._generation:
                self.inference_queue.put_latest(decoded)

    async def _inference_loop(self) -> None:
        while True:
            frame = await self.inference_queue.get()
            if frame.generation != self._generation:
                continue
            motion_boxes: tuple[tuple[float, float, float, float], ...] = ()
            if self._motion_detector is not None:
                motion = await asyncio.to_thread(self._motion_detector.detect, frame.image)
                motion_boxes = motion.motion_boxes
                has_active_tracks = self._tracker is not None and bool(self._tracker.active_tracks)
                if not motion.has_motion and not has_active_tracks:
                    continue
                if (
                    motion.has_motion
                    and self._motion_config is not None
                    and self._motion_config.emit_motion_events
                    and motion_boxes
                ):
                    self._enqueue_motion_event(frame, motion_boxes[0], motion.motion_ratio)
            try:
                detections = await asyncio.to_thread(self._detect, frame.image)
            except Exception as error:
                LOGGER.warning("detector inference failed: %s", error)
                continue
            if frame.generation != self._generation:
                continue
            if self._tracker is not None:
                self._process_tracked_frame(frame, detections, motion_boxes)
                continue
            if detections and self._on_detections is not None:
                self._on_detections(detections, frame.generation)
            selected = select_detections(
                detections,
                frame.timestamp,
                self._last_published,
                self._cooldown,
                self._confidence_threshold,
            )
            for detection in selected:
                event = build_detection_event(
                    event_id=str(uuid.uuid4()),
                    revision=1,
                    source_id=self._source_id,
                    source_session_id=self._source_session_id,
                    stream_id=self._stream_id,
                    model_name=self._model_name,
                    event_type=detection.object_class,
                    start_time=frame.timestamp,
                    confidence=detection.confidence,
                    bounding_box=detection.bounding_box,
                    zone=detection.zones[0] if detection.zones else None,
                    raw_label=detection.raw_label,
                    sub_label=detection.sub_label,
                    zones=detection.zones,
                    track_id=detection.track_id,
                    stationary=detection.stationary,
                    extra_payload=detection.attributes,
                )
                if self._publish_with_attachment is not None:
                    self._store_pending_snapshot(event, frame.image, frame.timestamp)
                self.publication_queue.put_latest((event, frame.generation))

    def _enqueue_motion_event(
        self, frame: DecodedFrame, box: tuple[float, float, float, float], motion_ratio: float
    ) -> None:
        last = self._last_published.get("motion")
        if last is not None and frame.timestamp - last < self._cooldown:
            return
        self._last_published["motion"] = frame.timestamp
        event = build_detection_event(
            event_id=str(uuid.uuid4()),
            revision=1,
            source_id=self._source_id,
            source_session_id=self._source_session_id,
            stream_id=self._stream_id,
            model_name="pixel-motion",
            event_type="motion",
            start_time=frame.timestamp,
            confidence=min(max(motion_ratio * 10.0, 0.5), 1.0),
            bounding_box=box,
        )
        self.publication_queue.put_latest((event, frame.generation))

    def _process_tracked_frame(
        self,
        frame: DecodedFrame,
        detections: Sequence[Detection],
        motion_boxes: Sequence[tuple[float, float, float, float]],
    ) -> None:
        assert self._tracker is not None
        raw = [
            RawDetection(
                event_type=det.object_class,
                raw_label=det.raw_label or det.object_class,
                confidence=det.confidence,
                bounding_box=det.bounding_box,
                attributes=dict(det.attributes) if det.attributes else {},
            )
            for det in detections
        ]
        lifecycle = self._tracker.update(
            raw, frame.timestamp, motion_boxes=motion_boxes, frame_image=frame.image
        )
        if self._on_detections is not None:
            ptz_view = [
                Detection(
                    object_class=track.event_type,
                    confidence=track.confidence,
                    bounding_box=track.bounding_box,
                    raw_label=track.raw_label,
                    sub_label=track.sub_label,
                    zones=track.current_zones,
                    track_id=track.track_id,
                    stationary=track.stationary,
                )
                for track in self._tracker.active_tracks
                if track.disappeared_frames == 0 and not track.stationary
            ]
            self._on_detections(ptz_view, frame.generation)
        for item in lifecycle:
            track = item.track
            event = self._event_from_track(track, ended=(item.action == "end"))
            snapshot_image = item.best_image if item.best_image is not None else frame.image
            if self._publish_with_attachment is not None:
                self._store_pending_snapshot(event, snapshot_image, track.best_timestamp)
            self.publication_queue.put_latest((event, frame.generation))

    def _event_from_track(self, track: TrackedObject, *, ended: bool) -> pb.Event:
        primary_zone = track.entered_zones[0] if track.entered_zones else None
        return build_detection_event(
            event_id=track.event_id,
            revision=track.revision,
            source_id=self._source_id,
            source_session_id=self._source_session_id,
            stream_id=self._stream_id,
            model_name=self._model_name,
            event_type=track.event_type,
            start_time=track.start_time,
            end_time=track.last_seen if ended else None,
            confidence=track.top_score,
            bounding_box=track.best_box,
            zone=primary_zone,
            text=track.description,
            raw_label=track.raw_label,
            sub_label=track.sub_label,
            zones=track.current_zones,
            entered_zones=track.entered_zones,
            track_id=track.track_id,
            stationary=track.stationary,
            extra_payload=track.attributes,
        )

    def _store_pending_snapshot(self, event: pb.Event, image: Image, timestamp: datetime) -> None:
        while len(self._pending_snapshots) >= PUBLICATION_QUEUE_ITEMS:
            oldest = next(iter(self._pending_snapshots))
            self._pending_snapshots.pop(oldest, None)
        self._pending_snapshots[(event.event_id, int(event.revision))] = (image.copy(), timestamp)

    async def _publication_loop(self) -> None:
        while True:
            event, generation = await self.publication_queue.get()
            if generation != self._generation:
                continue
            snap_entry = self._pending_snapshots.pop((event.event_id, int(event.revision)), None)
            jpeg_bytes: bytes | None = None
            try:
                if self._publish_with_attachment is not None and snap_entry is not None:
                    image, snap_ts = snap_entry
                    jpeg_bytes = await self._prepare_snapshot_jpeg(image, snap_ts, generation)
                    if jpeg_bytes is not None:
                        await self._publish_with_attachment(event, jpeg_bytes, snap_ts, generation)
                    elif event.revision == 1:
                        await self._publish(event, generation)
                    else:
                        continue
                elif event.revision == 1:
                    await self._publish(event, generation)
                else:
                    continue
            except Exception as error:
                LOGGER.warning(
                    "event publication failed event_id=%s class=%s: %s",
                    event.event_id,
                    event.event_type,
                    error,
                )
                continue
            LOGGER.info(
                "published detection event_id=%s rev=%d class=%s confidence=%.3f",
                event.event_id,
                event.revision,
                event.event_type,
                event.confidence,
            )
            if (
                event.revision == 1
                and snap_entry is not None
                and self._enrichment_engine is not None
                and self._on_event_enriched is not None
                and len(self._enrichment_tasks) < MAX_ENRICHMENT_TASKS
            ):
                image, _ = snap_entry
                task = asyncio.create_task(
                    self._run_enrichment(event, image, jpeg_bytes, generation),
                    name=f"enrich-{event.event_id[:8]}",
                )
                self._enrichment_tasks.add(task)
                task.add_done_callback(self._enrichment_tasks.discard)

    async def _prepare_snapshot_jpeg(
        self, image: Image, timestamp: datetime, generation: int
    ) -> bytes | None:
        if self._fetch_snapshot is not None:
            try:
                fetched = await self._fetch_snapshot()
                if fetched and fetched.startswith(b"\xff\xd8"):
                    return fetched
            except Exception as error:
                LOGGER.debug("high-res camera snapshot fallback to decoded frame: %s", error)
        try:
            evidence = await encode_jpeg_evidence(
                self._ffmpeg, DecodedFrame(timestamp, image, generation)
            )
            return evidence.payload
        except DecodeError as error:
            LOGGER.warning("snapshot JPEG encoding failed: %s", error)
            return None

    async def _run_enrichment(
        self,
        event: pb.Event,
        image: Image,
        jpeg_bytes: bytes | None,
        generation: int,
    ) -> None:
        assert self._enrichment_engine is not None
        assert self._on_event_enriched is not None
        if generation != self._generation:
            return
        bbox = (
            event.bounding_box.x,
            event.bounding_box.y,
            event.bounding_box.width,
            event.bounding_box.height,
        )
        raw_field = event.payload.fields.get("raw_label")
        raw_label = raw_field.string_value if raw_field is not None else event.event_type
        zones = [event.zone] if event.zone else []

        async def encode_crop(crop: Image) -> bytes:
            ev = await encode_jpeg_evidence(
                self._ffmpeg, DecodedFrame(event.start_time.ToDatetime(), crop, generation)
            )
            return ev.payload

        try:
            outcome = await self._enrichment_engine.enrich(
                image=image,
                jpeg_bytes=jpeg_bytes,
                box=bbox,
                event_type=event.event_type,
                raw_label=raw_label,
                zones=zones,
                encode_crop_jpeg=encode_crop,
            )
            if generation == self._generation:
                await self._on_event_enriched(event, outcome, generation)
        except Exception as error:
            LOGGER.warning("event enrichment failed event_id=%s: %s", event.event_id, error)
