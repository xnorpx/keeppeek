# SPDX-License-Identifier: AGPL-3.0-only
"""Forward sampled FFmpeg JPEG frames from KeepPeek to CodeProject.AI or Blue Onyx.

This adapter subscribes to KeepPeek's live WebRTC video stream, decodes and encodes
every Nth frame to JPEG with a single streaming FFmpeg process, sends each JPEG to a
CodeProject.AI-compatible ``/v1/vision/detection`` endpoint (including Blue Onyx), and
publishes normalized ``person`` and ``vehicle`` events back to KeepPeek.
"""

import argparse
import asyncio
import contextlib
import json
import logging
import math
import os
import re
import uuid
from collections.abc import Awaitable, Callable, Mapping, Sequence
from dataclasses import dataclass
from datetime import UTC, datetime, timedelta
from pathlib import Path
from typing import Literal, cast
from urllib.parse import urlsplit, urlunsplit

import aiohttp
from google.protobuf import struct_pb2, timestamp_pb2

from detection_pipeline import (
    MAX_FFMPEG_STDERR_BYTES,
    MAX_JPEG_EVIDENCE_BYTES,
    PUBLICATION_QUEUE_BYTES,
    PUBLICATION_QUEUE_ITEMS,
    BoundedLatestQueue,
    CodecName,
    DecodeError,
    Detection,
    EncodedFrame,
    ServiceError,
    _read_stream_prefix,
    normalize_bounding_box,
    normalize_object_class,
    select_detections,
    verify_ffmpeg,
)
from generated import webrtc_pb2 as pb
from keeppeek_client import (
    KeepPeekClient,
    LiteralStream,
    ProtocolError,
    SessionLostError,
)
from object_detection_service import load_access_key

LOGGER = logging.getLogger(__name__)

DEFAULT_DETECTOR_URL = "http://127.0.0.1:32168"
DEFAULT_DETECTOR_PATH = "/v1/vision/detection"
DEFAULT_FRAME_STEP = 15
MAX_FRAME_STEP = 3600
DEFAULT_JPEG_QUALITY = 4
MIN_JPEG_QUALITY = 2
MAX_JPEG_QUALITY = 31
DEFAULT_DETECTOR_TIMEOUT_SECONDS = 10.0
MAX_DETECTOR_TIMEOUT_SECONDS = 120.0
ENCODED_STREAM_QUEUE_ITEMS = 64
ENCODED_STREAM_QUEUE_BYTES = 8 * 1024 * 1024
JPEG_QUEUE_ITEMS = 1
MAX_DETECTOR_RESPONSE_BYTES = 1 * 1024 * 1024
MAX_PREDICTIONS_PER_RESPONSE = 256
MAX_CUSTOM_MODEL_LENGTH = 128
MAX_METADATA_TEXT_LENGTH = 64
FFMPEG_PROBESIZE_BYTES = 16 * 1024
FFMPEG_WRITE_TIMEOUT_SECONDS = 10.0
FFMPEG_SHUTDOWN_TIMEOUT_SECONDS = 5.0
CUSTOM_MODEL_PATTERN = re.compile(r"^[A-Za-z0-9._-]+$")
_SOF_MARKERS = frozenset(
    {0xC0, 0xC1, 0xC2, 0xC3, 0xC5, 0xC6, 0xC7, 0xC9, 0xCA, 0xCB, 0xCD, 0xCE, 0xCF}
)
_STANDALONE_JPEG_MARKERS = frozenset(
    {0x01, 0xD0, 0xD1, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9}
)
_EXTRA_PERSON_LABELS = frozenset({"people"})
_EXTRA_VEHICLE_LABELS = frozenset({"motorbike", "pickup", "suv", "van", "vehicle"})


@dataclass(frozen=True)
class AdapterConfig:
    url: str
    source_id: str
    stream: LiteralStream
    detector_url: str
    custom_model: str | None
    frame_step: int
    jpeg_quality: int
    confidence: float
    cooldown_seconds: float
    detector_timeout_seconds: float
    reconnect_delay_seconds: float
    access_key_file: Path | None


@dataclass(frozen=True)
class SampledJpeg:
    timestamp: datetime
    width: int
    height: int
    payload: bytes
    generation: int


@dataclass(frozen=True)
class VisionResult:
    detections: list[Detection]
    model_name: str


DetectJpeg = Callable[[SampledJpeg], Awaitable[VisionResult]]
PublishEvent = Callable[[pb.Event, int], Awaitable[None]]


def resolve_detector_endpoint(detector_url: str, custom_model: str | None = None) -> str:
    """Validate and resolve a CodeProject.AI or Blue Onyx detection endpoint URL."""
    parsed = urlsplit(detector_url.strip())
    if parsed.scheme not in {"http", "https"} or not parsed.netloc:
        raise ValueError("detector URL must be an absolute HTTP or HTTPS URL")
    if parsed.username is not None or parsed.password is not None:
        raise ValueError("detector URL must not contain embedded credentials")
    if parsed.query or parsed.fragment:
        raise ValueError("detector URL must not contain query parameters or fragments")
    normalized_path = parsed.path.rstrip("/")
    if custom_model is not None:
        model = custom_model.strip()
        if (
            not model
            or model in {".", ".."}
            or len(model) > MAX_CUSTOM_MODEL_LENGTH
            or not CUSTOM_MODEL_PATTERN.fullmatch(model)
            or ".." in model
        ):
            raise ValueError("custom model name must contain only letters, digits, ., _, or -")
        if normalized_path:
            raise ValueError("cannot combine a detector URL path with --custom-model")
        path = f"/v1/vision/custom/{model}"
    else:
        path = normalized_path or DEFAULT_DETECTOR_PATH
    return urlunsplit((parsed.scheme, parsed.netloc, path, "", ""))


def _validate_adapter_args(
    parser: argparse.ArgumentParser, namespace: argparse.Namespace
) -> tuple[str, str | None]:
    if not namespace.source_id:
        parser.error("--source-id or KEEPPEEK_SOURCE_ID is required")
    custom_model = str(namespace.custom_model).strip() or None if namespace.custom_model else None
    try:
        endpoint = resolve_detector_endpoint(str(namespace.detector_url), custom_model)
    except ValueError as error:
        parser.error(str(error))
    if not 1 <= namespace.frame_step <= MAX_FRAME_STEP:
        parser.error(f"--frame-step must be between 1 and {MAX_FRAME_STEP}")
    if not MIN_JPEG_QUALITY <= namespace.jpeg_quality <= MAX_JPEG_QUALITY:
        parser.error(f"--jpeg-quality must be between {MIN_JPEG_QUALITY} and {MAX_JPEG_QUALITY}")
    if not math.isfinite(namespace.confidence) or not 0.0 <= namespace.confidence <= 1.0:
        parser.error("--confidence must be between 0 and 1")
    if not math.isfinite(namespace.cooldown_seconds) or namespace.cooldown_seconds < 0.0:
        parser.error("--cooldown-seconds must not be negative")
    if (
        not math.isfinite(namespace.detector_timeout_seconds)
        or not 0.1 <= namespace.detector_timeout_seconds <= MAX_DETECTOR_TIMEOUT_SECONDS
    ):
        parser.error(
            f"--detector-timeout-seconds must be between 0.1 and {MAX_DETECTOR_TIMEOUT_SECONDS:g}"
        )
    if (
        not math.isfinite(namespace.reconnect_delay_seconds)
        or namespace.reconnect_delay_seconds <= 0.0
    ):
        parser.error("--reconnect-delay-seconds must be positive")
    return endpoint, custom_model


def _build_arg_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description="CodeProject.AI / Blue Onyx adapter for KeepPeek external analysis"
    )
    parser.add_argument("--url", default=os.environ.get("KEEPPEEK_URL", "http://127.0.0.1:8081"))
    parser.add_argument("--source-id", default=os.environ.get("KEEPPEEK_SOURCE_ID", ""))
    parser.add_argument(
        "--stream",
        choices=("auto", "main", "sub"),
        default=os.environ.get("KEEPPEEK_STREAM", "auto"),
    )
    parser.add_argument(
        "--detector-url",
        default=os.environ.get("KEEPPEEK_DETECTOR_URL", DEFAULT_DETECTOR_URL),
        help="CodeProject.AI or Blue Onyx base URL or full detection endpoint URL",
    )
    parser.add_argument(
        "--custom-model",
        default=os.environ.get("KEEPPEEK_CUSTOM_MODEL", ""),
        help="Optional CodeProject.AI custom model name (uses /v1/vision/custom/<name>)",
    )
    parser.add_argument(
        "--frame-step",
        type=int,
        default=int(os.environ.get("KEEPPEEK_FRAME_STEP", str(DEFAULT_FRAME_STEP))),
        help="Convert every Nth decoded frame to JPEG (1 = every frame)",
    )
    parser.add_argument(
        "--jpeg-quality",
        type=int,
        default=int(os.environ.get("KEEPPEEK_JPEG_QUALITY", str(DEFAULT_JPEG_QUALITY))),
        help="FFmpeg MJPEG quality scale from 2 (highest) to 31 (smallest)",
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
        "--detector-timeout-seconds",
        type=float,
        default=float(
            os.environ.get(
                "KEEPPEEK_DETECTOR_TIMEOUT_SECONDS", str(DEFAULT_DETECTOR_TIMEOUT_SECONDS)
            )
        ),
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
        help="Owner-only file containing the access key; KEEPPEEK_ACCESS_KEY takes precedence",
    )
    return parser


def parse_args(arguments: Sequence[str] | None = None) -> AdapterConfig:
    parser = _build_arg_parser()
    namespace = parser.parse_args(arguments)
    endpoint, custom_model = _validate_adapter_args(parser, namespace)
    return AdapterConfig(
        url=str(namespace.url),
        source_id=str(namespace.source_id),
        stream=namespace.stream,
        detector_url=endpoint,
        custom_model=custom_model,
        frame_step=int(namespace.frame_step),
        jpeg_quality=int(namespace.jpeg_quality),
        confidence=float(namespace.confidence),
        cooldown_seconds=float(namespace.cooldown_seconds),
        detector_timeout_seconds=float(namespace.detector_timeout_seconds),
        reconnect_delay_seconds=float(namespace.reconnect_delay_seconds),
        access_key_file=namespace.access_key_file,
    )


def parse_jpeg_dimensions(payload: bytes) -> tuple[int, int]:
    """Read pixel (width, height) from a JPEG SOF marker without decoding pixels."""
    if len(payload) < 4 or payload[:2] != b"\xff\xd8" or payload[-2:] != b"\xff\xd9":
        raise DecodeError("JPEG payload is missing SOI or EOI markers")
    offset = 2
    limit = len(payload)
    while offset < limit:
        if payload[offset] != 0xFF:
            raise DecodeError("JPEG stream lost marker alignment")
        while offset < limit and payload[offset] == 0xFF:
            offset += 1
        if offset >= limit:
            break
        marker = payload[offset]
        offset += 1
        if marker in _STANDALONE_JPEG_MARKERS:
            if marker == 0xD9:
                break
            continue
        if marker == 0xDA:
            break
        if offset + 2 > limit:
            raise DecodeError("JPEG segment length is truncated")
        segment_length = int.from_bytes(payload[offset : offset + 2], "big")
        if segment_length < 2 or offset + segment_length > limit:
            raise DecodeError("JPEG segment length is invalid")
        if marker in _SOF_MARKERS:
            if segment_length < 8:
                raise DecodeError("JPEG SOF segment is truncated")
            height = int.from_bytes(payload[offset + 3 : offset + 5], "big")
            width = int.from_bytes(payload[offset + 5 : offset + 7], "big")
            if width < 1 or height < 1:
                raise DecodeError("JPEG dimensions must be positive")
            return width, height
        offset += segment_length
    raise DecodeError("JPEG payload does not contain a SOF dimension header")


class JpegStreamParser:
    """Incrementally splits an FFmpeg MJPEG pipe into bounded, verified JPEG frames."""

    def __init__(self, max_frame_bytes: int = MAX_JPEG_EVIDENCE_BYTES) -> None:
        if max_frame_bytes < 4:
            raise ValueError("max_frame_bytes must be at least 4")
        self._max_frame_bytes = max_frame_bytes
        self._buffer = bytearray()
        self._offset = 0
        self._in_scan = False

    @property
    def has_buffered_bytes(self) -> bool:
        return bool(self._buffer)

    def feed(self, chunk: bytes) -> list[tuple[bytes, int, int]]:
        if not chunk:
            return []
        self._buffer.extend(chunk)
        frames: list[tuple[bytes, int, int]] = []
        while self._buffer:
            end = self._advance_to_eoi()
            if end is None:
                if len(self._buffer) > self._max_frame_bytes:
                    self._reset()
                    raise DecodeError(f"FFmpeg JPEG frame exceeded {self._max_frame_bytes} bytes")
                break
            if end > self._max_frame_bytes:
                self._reset()
                raise DecodeError(f"FFmpeg JPEG frame exceeded {self._max_frame_bytes} bytes")
            payload = bytes(self._buffer[:end])
            del self._buffer[:end]
            self._offset = 0
            self._in_scan = False
            width, height = parse_jpeg_dimensions(payload)
            frames.append((payload, width, height))
        return frames

    def _reset(self) -> None:
        self._buffer.clear()
        self._offset = 0
        self._in_scan = False

    def _advance_scan(self) -> int | None:
        buffer = self._buffer
        limit = len(buffer)
        while self._offset < limit:
            marker_pos = buffer.find(0xFF, self._offset)
            if marker_pos == -1:
                self._offset = limit
                return None
            if marker_pos + 1 >= limit:
                self._offset = marker_pos
                return None
            next_byte = buffer[marker_pos + 1]
            # 0x00 is byte-stuffed entropy data; 0xFF is fill; 0xD0..0xD7 are restart markers.
            if next_byte == 0x00 or 0xD0 <= next_byte <= 0xD7:
                self._offset = marker_pos + 2
                continue
            if next_byte == 0xFF:
                self._offset = marker_pos + 1
                continue
            if next_byte == 0xD9:
                return marker_pos + 2
            self._in_scan = False
            self._offset = marker_pos
            return None
        return None

    def _advance_to_eoi(self) -> int | None:
        buffer = self._buffer
        limit = len(buffer)
        if self._offset == 0:
            if limit < 2:
                return None
            if buffer[0] != 0xFF or buffer[1] != 0xD8:
                self._reset()
                raise DecodeError("FFmpeg MJPEG stream did not start with JPEG SOI")
            self._offset = 2
        while self._offset < limit:
            if self._in_scan:
                end = self._advance_scan()
                if end is not None or self._in_scan:
                    return end
                continue
            if buffer[self._offset] != 0xFF:
                self._reset()
                raise DecodeError("FFmpeg MJPEG stream lost marker alignment")
            marker_offset = self._offset
            while marker_offset < limit and buffer[marker_offset] == 0xFF:
                marker_offset += 1
            if marker_offset >= limit:
                return None
            marker = buffer[marker_offset]
            after_marker = marker_offset + 1
            if marker == 0xD9:
                return after_marker
            if marker in _STANDALONE_JPEG_MARKERS:
                self._offset = after_marker
                continue
            if after_marker + 2 > limit:
                return None
            segment_length = int.from_bytes(buffer[after_marker : after_marker + 2], "big")
            if segment_length < 2:
                self._reset()
                raise DecodeError("FFmpeg MJPEG stream contained an invalid segment length")
            if after_marker + segment_length > limit:
                return None
            self._offset = after_marker + segment_length
            if marker == 0xDA:
                self._in_scan = True
        return None


def normalize_vision_label(value: str) -> Literal["person", "vehicle"] | None:
    """Map CodeProject.AI and Blue Onyx class labels to KeepPeek event types."""
    mapped = normalize_object_class(value)
    if mapped is not None:
        return mapped
    normalized = value.strip().casefold()
    if normalized in _EXTRA_PERSON_LABELS:
        return "person"
    if normalized in _EXTRA_VEHICLE_LABELS:
        return "vehicle"
    return None


def _finite_number(mapping: Mapping[str, object], key: str) -> float:
    raw = mapping.get(key)
    if isinstance(raw, bool) or not isinstance(raw, int | float):
        raise ServiceError(f"vision API prediction is missing numeric field {key}")
    value = float(raw)
    if not math.isfinite(value):
        raise ServiceError(f"vision API prediction field {key} is not finite")
    return value


def parse_vision_response(
    body: bytes, width: int, height: int, default_model_name: str
) -> VisionResult:
    """Parse a CodeProject.AI / Blue Onyx JSON detection payload into normalized detections."""
    try:
        decoded = cast(object, json.loads(body.decode("utf-8")))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise ServiceError("vision API returned invalid JSON") from error
    if not isinstance(decoded, dict):
        raise ServiceError("vision API response must be a JSON object")
    payload = cast(dict[str, object], decoded)
    if payload.get("success") is False:
        detail = payload.get("error") or payload.get("message") or "unknown error"
        text = str(detail).strip()[:MAX_METADATA_TEXT_LENGTH]
        raise ServiceError(f"vision API reported failure: {text}")
    raw_predictions = payload.get("predictions")
    if raw_predictions is None:
        predictions: list[object] = []
    elif isinstance(raw_predictions, list):
        predictions = raw_predictions
    else:
        raise ServiceError("vision API predictions field must be a list")
    if len(predictions) > MAX_PREDICTIONS_PER_RESPONSE:
        raise ServiceError(
            f"vision API returned more than {MAX_PREDICTIONS_PER_RESPONSE} predictions"
        )
    detections: list[Detection] = []
    for item in predictions:
        if not isinstance(item, dict):
            raise ServiceError("vision API prediction entry must be an object")
        entry = cast(dict[str, object], item)
        raw_label = entry.get("label")
        if not isinstance(raw_label, str):
            continue
        object_class = normalize_vision_label(raw_label)
        if object_class is None:
            continue
        confidence = _finite_number(entry, "confidence")
        if not 0.0 <= confidence <= 1.0:
            raise ServiceError("vision API prediction confidence must be between 0 and 1")
        xyxy = (
            _finite_number(entry, "x_min"),
            _finite_number(entry, "y_min"),
            _finite_number(entry, "x_max"),
            _finite_number(entry, "y_max"),
        )
        detections.append(
            Detection(
                object_class=object_class,
                confidence=confidence,
                bounding_box=normalize_bounding_box(xyxy, width, height),
            )
        )
    module_name = payload.get("moduleName")
    model_name = (
        module_name.strip()[:MAX_METADATA_TEXT_LENGTH]
        if isinstance(module_name, str) and module_name.strip()
        else default_model_name
    )
    return VisionResult(detections=detections, model_name=model_name)


async def _read_detector_response(stream: aiohttp.StreamReader, max_bytes: int) -> bytes:
    output = bytearray()
    while True:
        chunk = await stream.read(min(64 * 1024, max_bytes + 1 - len(output)))
        if not chunk:
            return bytes(output)
        output.extend(chunk)
        if len(output) > max_bytes:
            raise ServiceError(f"vision API response exceeds {max_bytes} bytes")


class VisionApiClient:
    """Async HTTP client for CodeProject.AI and Blue Onyx object detection endpoints."""

    def __init__(
        self,
        endpoint_url: str,
        min_confidence: float,
        timeout_seconds: float,
        default_model_name: str,
    ) -> None:
        self._endpoint_url = endpoint_url
        self._min_confidence = min_confidence
        self._timeout = aiohttp.ClientTimeout(total=timeout_seconds)
        self._default_model_name = default_model_name
        self._session: aiohttp.ClientSession | None = None

    async def detect(self, frame: SampledJpeg) -> VisionResult:
        session = self._ensure_session()
        form = aiohttp.FormData()
        form.add_field(
            "image",
            frame.payload,
            filename="frame.jpg",
            content_type="image/jpeg",
        )
        form.add_field("min_confidence", f"{self._min_confidence:.4f}")
        try:
            async with session.post(
                self._endpoint_url, data=form, allow_redirects=False
            ) as response:
                if response.status != 200:
                    raise ServiceError(f"vision API request failed with HTTP {response.status}")
                body = await _read_detector_response(response.content, MAX_DETECTOR_RESPONSE_BYTES)
        except TimeoutError as error:
            raise ServiceError("vision API request timed out") from error
        except aiohttp.ClientError as error:
            raise ServiceError(f"vision API request failed: {error}") from error
        return parse_vision_response(body, frame.width, frame.height, self._default_model_name)

    def _ensure_session(self) -> aiohttp.ClientSession:
        if self._session is None or self._session.closed:
            self._session = aiohttp.ClientSession(timeout=self._timeout)
        return self._session

    async def close(self) -> None:
        if self._session is not None and not self._session.closed:
            await self._session.close()
        self._session = None


def build_ffmpeg_command(
    ffmpeg: Path, codec: CodecName, frame_step: int, jpeg_quality: int
) -> list[str]:
    input_format = "h264" if codec == "h264" else "hevc"
    return [
        str(ffmpeg),
        "-hide_banner",
        "-loglevel",
        "error",
        "-threads",
        "1",
        "-probesize",
        str(FFMPEG_PROBESIZE_BYTES),
        "-analyzeduration",
        "0",
        "-f",
        input_format,
        "-i",
        "pipe:0",
        "-vf",
        f"select='not(mod(n,{frame_step}))'",
        "-fps_mode",
        "vfr",
        "-strict",
        "unofficial",
        "-f",
        "image2pipe",
        "-vcodec",
        "mjpeg",
        "-q:v",
        str(jpeg_quality),
        "-flush_packets",
        "1",
        "pipe:1",
    ]


class FfmpegJpegTranscoder:
    """Runs one persistent FFmpeg process to decode H.264/H.265 and encode every Nth frame."""

    def __init__(
        self,
        ffmpeg: Path,
        codec: CodecName,
        frame_step: int,
        jpeg_quality: int,
        generation: int,
        on_jpeg: Callable[[SampledJpeg], None],
    ) -> None:
        self._ffmpeg = ffmpeg
        self._codec = codec
        self._frame_step = frame_step
        self._jpeg_quality = jpeg_quality
        self._generation = generation
        self._on_jpeg = on_jpeg
        self._process: asyncio.subprocess.Process | None = None
        self._stdout_task: asyncio.Task[None] | None = None
        self._stderr_task: asyncio.Task[bytes] | None = None
        self._latest_timestamp: datetime = datetime.now(UTC)

    @property
    def codec(self) -> CodecName:
        return self._codec

    @property
    def generation(self) -> int:
        return self._generation

    @property
    def running(self) -> bool:
        return self._process is not None and self._process.returncode is None

    async def start(self) -> None:
        if self._process is not None:
            raise RuntimeError("FFmpeg transcoder is already running")
        command = build_ffmpeg_command(
            self._ffmpeg, self._codec, self._frame_step, self._jpeg_quality
        )
        process = await asyncio.create_subprocess_exec(
            *command,
            stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE,
            stderr=asyncio.subprocess.PIPE,
        )
        if process.stdin is None or process.stdout is None or process.stderr is None:
            await self._terminate(process)
            raise DecodeError("FFmpeg subprocess pipes are unavailable")
        self._process = process
        self._stdout_task = asyncio.create_task(self._read_stdout(process.stdout))
        self._stderr_task = asyncio.create_task(
            _read_stream_prefix(process.stderr, MAX_FFMPEG_STDERR_BYTES)
        )

    async def write_frame(self, frame: EncodedFrame) -> None:
        if not frame.payload.startswith((b"\x00\x00\x00\x01", b"\x00\x00\x01")):
            raise DecodeError("encoded access unit must be Annex-B")
        process = self._process
        if process is None or process.stdin is None or process.returncode is not None:
            raise DecodeError("FFmpeg transcoder is not running")
        self._latest_timestamp = frame.timestamp
        try:
            process.stdin.write(frame.payload)
            await asyncio.wait_for(process.stdin.drain(), timeout=FFMPEG_WRITE_TIMEOUT_SECONDS)
        except TimeoutError as error:
            raise DecodeError("FFmpeg stdin write timed out") from error
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError, OSError) as error:
            raise DecodeError("FFmpeg stdin closed unexpectedly") from error

    async def finish_input(self) -> None:
        """Close FFmpeg stdin and wait for remaining sampled JPEGs to flush."""
        process = self._process
        if process is None:
            return
        if process.stdin is not None and not process.stdin.is_closing():
            process.stdin.close()
        if self._stdout_task is not None:
            await asyncio.wait_for(self._stdout_task, timeout=FFMPEG_SHUTDOWN_TIMEOUT_SECONDS)
        stderr = b""
        if self._stderr_task is not None:
            stderr = await asyncio.wait_for(
                self._stderr_task, timeout=FFMPEG_SHUTDOWN_TIMEOUT_SECONDS
            )
        await asyncio.wait_for(process.wait(), timeout=FFMPEG_SHUTDOWN_TIMEOUT_SECONDS)
        if process.returncode not in {0, None}:
            detail = stderr.decode("utf-8", errors="replace").strip()
            raise DecodeError(f"FFmpeg exited with code {process.returncode}: {detail or 'error'}")

    async def close(self) -> None:
        process = self._process
        self._process = None
        stdout_task = self._stdout_task
        stderr_task = self._stderr_task
        self._stdout_task = None
        self._stderr_task = None
        if process is not None:
            await self._terminate(process)
        for task in (stdout_task, stderr_task):
            if task is not None and not task.done():
                task.cancel()
        tasks = [task for task in (stdout_task, stderr_task) if task is not None]
        if tasks:
            await asyncio.gather(*tasks, return_exceptions=True)

    async def _read_stdout(self, stdout: asyncio.StreamReader) -> None:
        parser = JpegStreamParser(MAX_JPEG_EVIDENCE_BYTES)
        try:
            while chunk := await stdout.read(64 * 1024):
                for payload, width, height in parser.feed(chunk):
                    # ponytail: tags emitted JPEGs with latest fed frame timestamp;
                    # use a bounded timestamp FIFO if sub-frame reorder precision matters.
                    self._on_jpeg(
                        SampledJpeg(
                            timestamp=self._latest_timestamp,
                            width=width,
                            height=height,
                            payload=payload,
                            generation=self._generation,
                        )
                    )
            if parser.has_buffered_bytes:
                LOGGER.warning("FFmpeg MJPEG stream ended with truncated JPEG bytes")
        except DecodeError as error:
            LOGGER.warning("FFmpeg JPEG stream error: %s", error)
            process = self._process
            if process is not None and process.returncode is None:
                with contextlib.suppress(ProcessLookupError):
                    process.kill()

    async def _terminate(self, process: asyncio.subprocess.Process) -> None:
        if process.stdin is not None and not process.stdin.is_closing():
            process.stdin.close()
        if process.returncode is None:
            with contextlib.suppress(ProcessLookupError):
                process.kill()
        try:
            await asyncio.wait_for(process.wait(), timeout=FFMPEG_SHUTDOWN_TIMEOUT_SECONDS)
        except TimeoutError:
            LOGGER.warning("FFmpeg process did not exit within shutdown timeout")


class AdapterPipeline:
    """Bounded FFmpeg JPEG sampling, external vision HTTP inference, and KeepPeek publication."""

    def __init__(
        self,
        ffmpeg: Path,
        detect: DetectJpeg,
        publish: PublishEvent,
        frame_step: int,
        jpeg_quality: int,
        cooldown: timedelta,
        confidence_threshold: float,
    ) -> None:
        self._ffmpeg = ffmpeg
        self._detect = detect
        self._publish = publish
        self._frame_step = frame_step
        self._jpeg_quality = jpeg_quality
        self._cooldown = cooldown
        self._confidence_threshold = confidence_threshold
        self.encoded_queue = BoundedLatestQueue[EncodedFrame](
            ENCODED_STREAM_QUEUE_ITEMS, ENCODED_STREAM_QUEUE_BYTES, lambda frame: len(frame.payload)
        )
        self.jpeg_queue = BoundedLatestQueue[SampledJpeg](
            JPEG_QUEUE_ITEMS, MAX_JPEG_EVIDENCE_BYTES, lambda frame: len(frame.payload)
        )
        self.publication_queue = BoundedLatestQueue[tuple[pb.Event, int]](
            PUBLICATION_QUEUE_ITEMS,
            PUBLICATION_QUEUE_BYTES,
            lambda item: item[0].ByteSize() + 8,
        )
        self._generation = 0
        self._source_id = ""
        self._source_session_id = ""
        self._stream_id = ""
        self._awaiting_keyframe = True
        self._last_published: dict[str, datetime] = {}
        self._transcoder: FfmpegJpegTranscoder | None = None
        self._tasks: list[asyncio.Task[None]] = []

    def start(self) -> None:
        if self._tasks:
            raise RuntimeError("adapter pipeline is already running")
        self._tasks = [
            asyncio.create_task(self._transcode_loop(), name="adapter-transcode"),
            asyncio.create_task(self._inference_loop(), name="adapter-inference"),
            asyncio.create_task(self._publication_loop(), name="adapter-publication"),
        ]

    async def stop(self) -> None:
        await self.deactivate()
        for task in self._tasks:
            task.cancel()
        await asyncio.gather(*self._tasks, return_exceptions=True)
        self._tasks.clear()

    async def activate(
        self, generation: int, source_id: str, source_session_id: str, stream_id: str
    ) -> None:
        await self.deactivate()
        self._generation = generation
        self._source_id = source_id
        self._source_session_id = source_session_id
        self._stream_id = stream_id
        self._awaiting_keyframe = True

    async def deactivate(self) -> None:
        self._generation = 0
        self._source_id = ""
        self._source_session_id = ""
        self._stream_id = ""
        self._awaiting_keyframe = True
        self._last_published.clear()
        self.encoded_queue.clear()
        self.jpeg_queue.clear()
        self.publication_queue.clear()
        await self._reset_transcoder()

    def submit_frame(self, frame: EncodedFrame) -> None:
        if frame.generation != self._generation or self._generation == 0:
            return
        if self._awaiting_keyframe:
            if not frame.key_frame:
                return
            self._awaiting_keyframe = False
        dropped_before = self.encoded_queue.dropped
        accepted = self.encoded_queue.put_latest(frame)
        if not accepted or self.encoded_queue.dropped > dropped_before:
            # Drop orphaned delta frames after a queue gap until the next keyframe arrives.
            self.encoded_queue.clear()
            if frame.key_frame and accepted:
                self.encoded_queue.put_latest(frame)
                self._awaiting_keyframe = False
            else:
                self._awaiting_keyframe = True

    def _enqueue_jpeg(self, frame: SampledJpeg) -> None:
        if frame.generation == self._generation:
            self.jpeg_queue.put_latest(frame)

    async def _reset_transcoder(self, target: FfmpegJpegTranscoder | None = None) -> None:
        transcoder = self._transcoder
        if transcoder is None or (target is not None and transcoder is not target):
            return
        self._transcoder = None
        await transcoder.close()

    async def _ensure_transcoder(self, frame: EncodedFrame) -> FfmpegJpegTranscoder | None:
        transcoder = self._transcoder
        if (
            transcoder is not None
            and transcoder.running
            and transcoder.codec == frame.codec
            and transcoder.generation == frame.generation
        ):
            return transcoder
        await self._reset_transcoder()
        if frame.generation != self._generation or not frame.key_frame:
            return None
        created = FfmpegJpegTranscoder(
            self._ffmpeg,
            frame.codec,
            self._frame_step,
            self._jpeg_quality,
            frame.generation,
            self._enqueue_jpeg,
        )
        try:
            await created.start()
        except BaseException:
            await created.close()
            raise
        if frame.generation != self._generation:
            await created.close()
            return None
        self._transcoder = created
        return created

    async def _transcode_loop(self) -> None:
        while True:
            frame = await self.encoded_queue.get()
            if frame.generation != self._generation:
                continue
            transcoder = self._transcoder
            if (transcoder is None or not transcoder.running) and not frame.key_frame:
                self._awaiting_keyframe = True
                await self._reset_transcoder(transcoder)
                continue
            active_transcoder: FfmpegJpegTranscoder | None = None
            try:
                active_transcoder = await self._ensure_transcoder(frame)
                if active_transcoder is None or frame.generation != self._generation:
                    continue
                await active_transcoder.write_frame(frame)
            except DecodeError as error:
                if frame.generation != self._generation:
                    continue
                LOGGER.warning("FFmpeg frame transcode failed: %s", error)
                self._awaiting_keyframe = True
                await self._reset_transcoder(active_transcoder)

    async def _inference_loop(self) -> None:
        while True:
            frame = await self.jpeg_queue.get()
            if frame.generation != self._generation:
                continue
            try:
                result = await self._detect(frame)
            except Exception as error:
                LOGGER.warning("vision API inference failed: %s", error)
                continue
            if frame.generation != self._generation:
                continue
            selected = select_detections(
                result.detections,
                frame.timestamp,
                self._last_published,
                self._cooldown,
                self._confidence_threshold,
            )
            for detection in selected:
                self._queue_detection_event(detection, frame, result.model_name)

    def _queue_detection_event(
        self, detection: Detection, frame: SampledJpeg, model_name: str
    ) -> None:
        timestamp = timestamp_pb2.Timestamp()
        timestamp.FromDatetime(frame.timestamp)
        x, y, width, height = detection.bounding_box
        event = pb.Event(
            event_id=str(uuid.uuid4()),
            revision=1,
            source_id=self._source_id,
            media_kind=pb.MEDIA_KIND_VIDEO,
            origin=pb.EVENT_ORIGIN_KEEPPEEK,
            event_type=detection.object_class,
            start_time=timestamp,
            confidence=detection.confidence,
            bounding_box=pb.EventBoundingBox(x=x, y=y, width=width, height=height),
            payload=struct_pb2.Struct(
                fields={
                    "object_class": struct_pb2.Value(string_value=detection.object_class),
                    "stream_id": struct_pb2.Value(string_value=self._stream_id),
                    "model": struct_pb2.Value(string_value=model_name),
                }
            ),
            source_session_id=self._source_session_id,
        )
        self.publication_queue.put_latest((event, frame.generation))

    async def _publication_loop(self) -> None:
        while True:
            event, generation = await self.publication_queue.get()
            if generation != self._generation:
                continue
            try:
                await self._publish(event, generation)
            except Exception as error:
                LOGGER.warning(
                    "event publication failed event_id=%s class=%s: %s",
                    event.event_id,
                    event.event_type,
                    error,
                )
                continue
            LOGGER.info(
                "published detection event_id=%s class=%s confidence=%.3f",
                event.event_id,
                event.event_type,
                event.confidence,
            )


async def _connect_client(
    config: AdapterConfig,
    access_key: str,
    generation: int,
    frame_handler: Callable[[EncodedFrame], None],
) -> KeepPeekClient:
    client = KeepPeekClient(
        config.url,
        access_key,
        config.source_id,
        config.stream,
        generation,
        frame_handler,
    )
    try:
        await client.connect()
    except Exception:
        await client.close()
        raise
    return client


async def _reconnect_client(
    config: AdapterConfig,
    access_key: str,
    generation: int,
    frame_handler: Callable[[EncodedFrame], None],
) -> tuple[KeepPeekClient, int]:
    while True:
        await asyncio.sleep(config.reconnect_delay_seconds)
        generation += 1
        try:
            client = await _connect_client(config, access_key, generation, frame_handler)
        except (ProtocolError, SessionLostError, OSError, ValueError) as error:
            LOGGER.warning("KeepPeek reconnect failed: %s", error)
            continue
        return client, generation


async def run_adapter(config: AdapterConfig) -> None:
    ffmpeg = verify_ffmpeg()
    access_key = load_access_key(config)
    default_model = config.custom_model or "vision-api"
    detector = VisionApiClient(
        config.detector_url,
        config.confidence,
        config.detector_timeout_seconds,
        default_model,
    )
    pipeline: AdapterPipeline | None = None
    active_client: KeepPeekClient | None = None
    generation = 1

    def handle_frame(frame: EncodedFrame) -> None:
        if pipeline is not None:
            pipeline.submit_frame(frame)

    async def publish(event: pb.Event, event_generation: int) -> None:
        client = active_client
        if client is None or client.generation != event_generation:
            raise SessionLostError("no active KeepPeek session for detection publication")
        await client.publish_event(event, event_generation)

    try:
        active_client = await _connect_client(config, access_key, generation, handle_frame)
        pipeline = AdapterPipeline(
            ffmpeg=ffmpeg,
            detect=detector.detect,
            publish=publish,
            frame_step=config.frame_step,
            jpeg_quality=config.jpeg_quality,
            cooldown=timedelta(seconds=config.cooldown_seconds),
            confidence_threshold=config.confidence,
        )
        pipeline.start()
        sub = active_client.subscription
        await pipeline.activate(generation, sub.source_id, sub.source_session_id, sub.stream_id)
        LOGGER.info(
            "forwarding every %d decoded frame(s) to %s",
            config.frame_step,
            config.detector_url,
        )
        while True:
            await active_client.wait_until_lost()
            await pipeline.deactivate()
            await active_client.close()
            active_client = None
            LOGGER.warning("KeepPeek session lost; JPEG sampling and publication paused")
            active_client, generation = await _reconnect_client(
                config, access_key, generation, handle_frame
            )
            sub = active_client.subscription
            await pipeline.activate(generation, sub.source_id, sub.source_session_id, sub.stream_id)
            LOGGER.info("KeepPeek session and media subscription restored")
    finally:
        if pipeline is not None:
            await pipeline.stop()
        await detector.close()
        if active_client is not None:
            await active_client.close()


def main(arguments: Sequence[str] | None = None) -> int:
    logging.basicConfig(level=logging.INFO, format="%(levelname)s %(message)s")
    try:
        config = parse_args(arguments)
        asyncio.run(run_adapter(config))
    except KeyboardInterrupt:
        LOGGER.info("CodeProject.AI / Blue Onyx adapter stopped")
    except (ServiceError, ValueError) as error:
        LOGGER.error("%s", error)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
