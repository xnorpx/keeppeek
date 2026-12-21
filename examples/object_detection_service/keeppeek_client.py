# SPDX-License-Identifier: AGPL-3.0-only
"""Typed aiortc client for KeepPeek's HTTP and protobuf WebRTC API."""

import asyncio
import gzip
import hashlib
import io
import ipaddress
import json
import logging
import math
from collections.abc import Awaitable, Callable, Mapping, Sequence
from dataclasses import dataclass
from datetime import UTC, datetime
from typing import Any, Literal, Protocol, cast
from urllib.parse import urlsplit

import aiohttp
from aiortc import RTCPeerConnection, RTCSessionDescription
from aiortc import codecs as aiortc_codecs
from aiortc.rtcrtpparameters import RTCRtpCodecParameters
from aiortc.rtp import RtpPacket, unwrap_rtx
from google.protobuf import duration_pb2, timestamp_pb2
from google.protobuf.message import DecodeError as ProtobufDecodeError

from detection_pipeline import CodecName, EncodedFrame, ServiceError
from generated import webrtc_pb2 as pb
from rtp_video import (
    DependencyDescriptor,
    RtpVideoAssembler,
    register_aiortc_video_extensions,
)

LOGGER = logging.getLogger(__name__)
EVENT_PUBLICATION_CAPABILITY = "keeppeek.event-publication.v1"
SEMANTIC_SEARCH_CAPABILITY = "keeppeek.event-search.semantic.v1"
SUPPORTED_DETECTION_EVENT_TYPES = frozenset(
    {"person", "vehicle", "animal", "package", "motion", "sound"}
)
MAX_ATOMIC_PUBLICATIONS_PER_SESSION = 60
MAX_CAMERA_SNAPSHOT_BYTES = 8 * 1024 * 1024
MAX_CAMERA_SNAPSHOT_CHUNKS = 256
MAX_AUDIO_FRAME_BYTES = 1024 * 1024
MAX_SEARCH_TERMS_PER_EVENT = 64
CONTROL_TIMEOUT_SECONDS = 10.0
CONNECT_TIMEOUT_SECONDS = 15.0
EVENT_COMMIT_WAIT_SECONDS = 5
EVENT_COMMIT_ATTEMPTS = 3
MAX_SESSION_RESPONSE_BYTES = 4 * 1024 * 1024
MAX_LIVE_EVENT_ATTACHMENT_BYTES = 8 * 1024 * 1024
MAX_LIVE_EVENT_ATTACHMENT_CHUNKS = 256
LiteralStream = Literal["auto", "main", "sub"]


class ProtocolError(ServiceError):
    """KeepPeek rejected or violated the documented protocol."""


class RequestRejectedError(ProtocolError):
    def __init__(self, request_id: int, error: pb.Error) -> None:
        message = error.message or "unknown error"
        super().__init__(f"KeepPeek rejected request {request_id}: {message}")
        self.error = pb.Error()
        self.error.CopyFrom(error)


class SessionLostError(ServiceError):
    """The active KeepPeek WebRTC session ended."""


@dataclass(frozen=True)
class ActiveSubscription:
    source_id: str
    source_session_id: str
    stream_id: str
    mid: str
    codec: CodecName


@dataclass(frozen=True)
class PtzCapabilities:
    supported: bool = False
    continuous: bool = False
    relative: bool = False
    presets: bool = False
    zoom: bool = False


@dataclass(frozen=True)
class PtzPresetInfo:
    preset_id: int
    name: str


PTZ_PRESET_ID_MAX = 0xFFFFFFFF


def _require_ptz_source_id(source_id: str) -> str:
    if not source_id or not source_id.strip():
        raise ValueError("PTZ source ID is required")
    return source_id


def _clamp_ptz_axis(axis_name: str, value: float) -> float:
    if isinstance(value, bool) or not math.isfinite(value):
        raise ValueError(f"PTZ {axis_name} must be finite")
    clamped = min(max(float(value), -1.0), 1.0)
    assert -1.0 <= clamped <= 1.0
    return 0.0 if clamped == 0.0 else clamped


class _NoopDecodeJitterBuffer:
    def __init__(self, inner: Any) -> None:
        self._inner = inner

    def add(self, *args: Any, **kwargs: Any) -> tuple[bool, Any]:
        # Support aiortc 1.15 (frame|None) and 1.16+ (retransmitted=..., list[frame]).
        pli_flag, encoded = self._inner.add(*args, **kwargs)
        if isinstance(encoded, list):
            return bool(pli_flag), []
        if isinstance(encoded, tuple):
            return bool(pli_flag), ()
        return bool(pli_flag), None

    def __getattr__(self, name: str) -> Any:
        return getattr(self._inner, name)


FrameHandler = Callable[[EncodedFrame], None]
RequestSender = Callable[[pb.Request], Awaitable[pb.Response]]


@dataclass(frozen=True)
class AudioPacket:
    timestamp: datetime
    payload: bytes
    codec: str
    sample_rate_hz: int
    channel_count: int
    decoder_config: bytes


AudioHandler = Callable[[AudioPacket], None]


class _SnapshotTransferAssembler:
    def __init__(self, transfer_id: str, chunk_count: int, total_bytes: int) -> None:
        self._transfer_id = transfer_id
        self._chunk_count = chunk_count
        self._total_bytes = total_bytes
        self._chunks: dict[int, bytes] = {}
        self._received_bytes = 0
        self.future: asyncio.Future[bytes] = asyncio.get_running_loop().create_future()

    def receive_chunk(self, chunk: pb.CameraSnapshotChunk) -> None:
        if chunk.transfer_id != self._transfer_id or self.future.done():
            return
        if (
            chunk.chunk_count != self._chunk_count
            or chunk.chunk_index >= self._chunk_count
            or chunk.chunk_index in self._chunks
        ):
            self.future.set_exception(ProtocolError("KeepPeek sent invalid camera snapshot chunk"))
            return
        next_bytes = self._received_bytes + len(chunk.payload)
        if next_bytes > MAX_CAMERA_SNAPSHOT_BYTES:
            self.future.set_exception(ProtocolError("KeepPeek camera snapshot exceeded byte limit"))
            return
        self._chunks[chunk.chunk_index] = bytes(chunk.payload)
        self._received_bytes = next_bytes
        if len(self._chunks) == self._chunk_count:
            payload = b"".join(self._chunks[idx] for idx in range(self._chunk_count))
            if self._total_bytes and len(payload) != self._total_bytes:
                self.future.set_exception(ProtocolError("KeepPeek camera snapshot length mismatch"))
                return
            self.future.set_result(payload)


class _AudioStreamReceiver:
    def __init__(
        self,
        binding_id: str,
        codec: str,
        sample_rate_hz: int,
        channel_count: int,
        decoder_config: bytes,
        handler: AudioHandler,
    ) -> None:
        self.binding_id = binding_id
        self.codec = codec
        self.sample_rate_hz = sample_rate_hz
        self.channel_count = channel_count
        self.decoder_config = decoder_config
        self._handler = handler
        self._frame_id: int | None = None
        self._fragments: dict[int, bytes] = {}
        self._byte_size = 0

    def receive_frame(self, frame: pb.AudioDataFrame) -> None:
        if frame.stream_binding_id != self.binding_id or frame.fragment_count < 1:
            return
        if frame.fragment_count == 1:
            self._emit(frame.timestamp.ToDatetime(tzinfo=UTC), bytes(frame.payload))
            return
        if self._frame_id != frame.frame_id:
            self._frame_id = frame.frame_id
            self._fragments.clear()
            self._byte_size = 0
        if frame.fragment_index >= frame.fragment_count or frame.fragment_index in self._fragments:
            return
        next_bytes = self._byte_size + len(frame.payload)
        if next_bytes > MAX_AUDIO_FRAME_BYTES:
            self._fragments.clear()
            self._byte_size = 0
            return
        self._fragments[frame.fragment_index] = bytes(frame.payload)
        self._byte_size = next_bytes
        if len(self._fragments) == frame.fragment_count:
            payload = b"".join(self._fragments[idx] for idx in range(frame.fragment_count))
            self._fragments.clear()
            self._byte_size = 0
            self._emit(frame.timestamp.ToDatetime(tzinfo=UTC), payload)

    def _emit(self, timestamp: datetime, payload: bytes) -> None:
        if not payload:
            return
        self._handler(
            AudioPacket(
                timestamp=timestamp,
                payload=payload,
                codec=self.codec,
                sample_rate_hz=self.sample_rate_hz,
                channel_count=self.channel_count,
                decoder_config=self.decoder_config,
            )
        )


@dataclass(frozen=True)
class EventAttachment:
    attachment_id: str
    attachment_type: str
    content_type: str
    timestamp: datetime
    payload: bytes


@dataclass(frozen=True)
class LiveEventDelivery:
    event: pb.Event
    attachment: bytes


class LiveEventAssembler:
    def __init__(self, subscription_id: str) -> None:
        if not subscription_id:
            raise ValueError("event subscription ID is required")
        self._subscription_id = subscription_id
        self._event: pb.Event | None = None
        self._chunk_identity: tuple[object, ...] | None = None
        self._chunk_count: int | None = None
        self._chunks: dict[int, bytes] = {}
        self._attachment_bytes = 0
        self._future: asyncio.Future[LiveEventDelivery] = asyncio.get_running_loop().create_future()

    @property
    def subscription_id(self) -> str:
        return self._subscription_id

    def receive_event(self, event: pb.Event) -> None:
        if event.subscription_id != self._subscription_id or self._future.done():
            return
        try:
            if self._event is not None:
                raise ProtocolError("KeepPeek repeated a live event notification")
            if not event.event_id or event.revision < 1:
                raise ProtocolError("KeepPeek sent invalid live event identity")
            descriptor = canonical_attachment(event)
            if descriptor.byte_len < 1 or descriptor.byte_len > MAX_LIVE_EVENT_ATTACHMENT_BYTES:
                raise ProtocolError("KeepPeek live event attachment exceeds bounds")
            copied = pb.Event()
            copied.CopyFrom(event)
            self._event = copied
            self._finish_if_complete()
        except ProtocolError as error:
            self._future.set_exception(error)

    def receive_chunk(self, chunk: pb.EventAttachmentChunk) -> None:
        if chunk.WhichOneof("context") != "subscription_id":
            return
        if chunk.subscription_id != self._subscription_id or self._future.done():
            return
        try:
            identity = live_chunk_identity(chunk)
            if self._chunk_identity is not None and identity != self._chunk_identity:
                raise ProtocolError("KeepPeek changed live attachment identity")
            if chunk.chunk_index in self._chunks:
                raise ProtocolError("KeepPeek repeated a live attachment chunk")
            next_bytes = self._attachment_bytes + len(chunk.payload)
            if next_bytes > MAX_LIVE_EVENT_ATTACHMENT_BYTES:
                raise ProtocolError("KeepPeek live event attachment exceeds bounds")
            self._chunk_identity = identity
            self._chunk_count = chunk.chunk_count
            self._chunks[chunk.chunk_index] = bytes(chunk.payload)
            self._attachment_bytes = next_bytes
            self._finish_if_complete()
        except ProtocolError as error:
            self._future.set_exception(error)

    async def wait(self, timeout_seconds: float) -> LiveEventDelivery:
        return await asyncio.wait_for(asyncio.shield(self._future), timeout_seconds)

    def _finish_if_complete(self) -> None:
        event = self._event
        chunk_count = self._chunk_count
        if event is None or chunk_count is None or len(self._chunks) != chunk_count:
            return
        descriptor = canonical_attachment(event)
        identity = self._chunk_identity
        if identity is None or identity[:5] != (
            event.event_id,
            event.revision,
            descriptor.attachment_id,
            descriptor.attachment_type,
            descriptor.content_type,
        ):
            raise ProtocolError("KeepPeek live event and attachment identities differ")
        attachment = b"".join(self._chunks[index] for index in range(chunk_count))
        if len(attachment) != descriptor.byte_len:
            raise ProtocolError("KeepPeek live event descriptor length does not match its bytes")
        self._future.set_result(LiveEventDelivery(event, attachment))


def canonical_attachment(event: pb.Event) -> pb.EventAttachmentDescriptor:
    matches = [
        descriptor
        for descriptor in event.attachments
        if descriptor.attachment_id == event.canonical_attachment_id
    ]
    if len(matches) != 1:
        raise ProtocolError("KeepPeek live event canonical attachment is invalid")
    descriptor = matches[0]
    if descriptor.attachment_type != "snapshot" or descriptor.content_type != "image/jpeg":
        raise ProtocolError("KeepPeek live event attachment type is invalid")
    return descriptor


def live_chunk_identity(chunk: pb.EventAttachmentChunk) -> tuple[object, ...]:
    if (
        not chunk.event_id
        or chunk.revision < 1
        or not chunk.attachment_id
        or chunk.attachment_type != "snapshot"
        or chunk.content_type != "image/jpeg"
        or chunk.sequence != 1
        or chunk.chunk_count < 1
        or chunk.chunk_count > MAX_LIVE_EVENT_ATTACHMENT_CHUNKS
        or chunk.chunk_index >= chunk.chunk_count
        or not chunk.payload
    ):
        raise ProtocolError("KeepPeek sent an invalid live attachment chunk")
    return (
        chunk.event_id,
        chunk.revision,
        chunk.attachment_id,
        chunk.attachment_type,
        chunk.content_type,
        chunk.ordinal,
        chunk.timestamp.seconds,
        chunk.timestamp.nanos,
        chunk.chunk_count,
    )


class AtomicEventPublisher:
    """Publishes one deterministic event revision and attachment atomically."""

    CHUNK_BYTES = 60 * 1024
    MAXIMUM_CHUNKS = 256

    def __init__(
        self,
        request: RequestSender,
        send: Callable[[pb.Message], None],
    ) -> None:
        self._request = request
        self._send = send

    async def publish(self, event: pb.Event, attachment: EventAttachment) -> None:
        if event.attachments:
            raise ProtocolError("event already contains attachment descriptors")
        if not attachment.payload:
            raise ProtocolError("event attachment is empty")
        if attachment.timestamp.tzinfo is None:
            raise ProtocolError("event attachment timestamp must include a timezone")
        chunk_count = (len(attachment.payload) + self.CHUNK_BYTES - 1) // self.CHUNK_BYTES
        if chunk_count > self.MAXIMUM_CHUNKS:
            raise ProtocolError("event attachment requires too many chunks")
        publication_id = publication_identity(event)
        publication_event = event_with_attachment(event, attachment)
        response = await self._request(
            pb.Request(
                event_publication_command=pb.EventPublicationCommand(
                    start=pb.StartEventPublication(
                        publication_id=publication_id,
                        event=publication_event,
                        attachment_channel=pb.DATA_CHANNEL_KIND_RELIABLE_DATA,
                    )
                )
            )
        )
        state = publication_state(response, publication_id, event)
        if state.status == pb.EVENT_PUBLICATION_STATUS_COMMITTED:
            return
        if state.status != pb.EVENT_PUBLICATION_STATUS_ACCEPTING_ATTACHMENTS:
            raise ProtocolError("KeepPeek returned an invalid event publication state")
        if (
            len(attachment.payload) > state.max_attachment_bytes
            or len(attachment.payload) > state.max_event_attachment_bytes
        ):
            raise ProtocolError("event attachment exceeds the server publication limit")
        timestamp = timestamp_pb2.Timestamp()
        timestamp.FromDatetime(attachment.timestamp.astimezone(UTC))
        for chunk_index in range(chunk_count):
            start = chunk_index * self.CHUNK_BYTES
            payload = attachment.payload[start : start + self.CHUNK_BYTES]
            self._send(
                pb.Message(
                    event=pb.EventMessage(
                        attachment=pb.EventAttachmentChunk(
                            publication_id=publication_id,
                            event_id=event.event_id,
                            revision=event.revision,
                            attachment_id=attachment.attachment_id,
                            attachment_type=attachment.attachment_type,
                            content_type=attachment.content_type,
                            ordinal=0,
                            timestamp=timestamp,
                            sequence=1,
                            chunk_index=chunk_index,
                            chunk_count=chunk_count,
                            payload=payload,
                        )
                    )
                )
            )
        await self._commit(publication_id, event)

    async def _commit(self, publication_id: str, event: pb.Event) -> None:
        last_error: Exception | None = None
        for attempt in range(EVENT_COMMIT_ATTEMPTS):
            try:
                response = await self._request(
                    pb.Request(
                        event_publication_command=pb.EventPublicationCommand(
                            commit=pb.CommitEventPublication(
                                publication_id=publication_id,
                                wait_timeout=duration_pb2.Duration(
                                    seconds=EVENT_COMMIT_WAIT_SECONDS
                                ),
                            )
                        )
                    )
                )
                state = publication_state(response, publication_id, event)
                if state.status != pb.EVENT_PUBLICATION_STATUS_COMMITTED:
                    raise ProtocolError("KeepPeek did not confirm durable event publication")
                return
            except TimeoutError as error:
                last_error = error
            except RequestRejectedError as error:
                if event_publication_error_code(error) not in {
                    pb.EVENT_PUBLICATION_ERROR_CODE_ATTACHMENTS_INCOMPLETE,
                    pb.EVENT_PUBLICATION_ERROR_CODE_STORAGE_UNAVAILABLE,
                }:
                    raise
                last_error = error
            if attempt + 1 < EVENT_COMMIT_ATTEMPTS:
                await asyncio.sleep(0.2 * (attempt + 1))
        raise ProtocolError("KeepPeek did not confirm durable event publication") from last_error


def publication_identity(event: pb.Event) -> str:
    if not event.event_id or event.revision < 1:
        raise ProtocolError("event publication identity is invalid")
    digest = hashlib.sha256(f"{event.event_id}\0{event.revision}".encode()).hexdigest()
    return f"ep-{digest[:61]}"


def event_with_attachment(event: pb.Event, attachment: EventAttachment) -> pb.Event:
    timestamp = timestamp_pb2.Timestamp()
    timestamp.FromDatetime(attachment.timestamp.astimezone(UTC))
    result = pb.Event()
    result.CopyFrom(event)
    result.attachments.append(
        pb.EventAttachmentDescriptor(
            attachment_id=attachment.attachment_id,
            attachment_type=attachment.attachment_type,
            content_type=attachment.content_type,
            byte_len=len(attachment.payload),
            ordinal=0,
            timestamp=timestamp,
        )
    )
    result.canonical_attachment_id = attachment.attachment_id
    result.bounding_box_attachment_id = attachment.attachment_id
    result.image_availability = pb.EVENT_IMAGE_AVAILABILITY_AVAILABLE
    return result


def publication_state(
    response: object, publication_id: str, event: pb.Event
) -> pb.EventPublicationState:
    if not isinstance(response, pb.Response):
        raise ProtocolError("KeepPeek returned an invalid publication response")
    if response.ok.WhichOneof("result") != "event_publication_state":
        raise ProtocolError("KeepPeek publication response omitted its state")
    state = response.ok.event_publication_state
    if (
        state.publication_id != publication_id
        or state.event_id != event.event_id
        or state.revision != event.revision
        or state.attachment_channel != pb.DATA_CHANNEL_KIND_RELIABLE_DATA
    ):
        raise ProtocolError("KeepPeek changed the event publication identity")
    return state


def event_publication_error_code(error: RequestRejectedError) -> int | None:
    for detail in error.error.details:
        if detail.type_url != "type.googleapis.com/keeppeek.webrtc.v1.EventPublicationError":
            continue
        publication_error = pb.EventPublicationError()
        try:
            publication_error.ParseFromString(detail.value)
        except ProtobufDecodeError:
            return None
        return int(publication_error.code)
    return None


class AsyncReader(Protocol):
    async def read(self, n: int = -1) -> bytes: ...


async def read_stream_limited(stream: AsyncReader, max_bytes: int) -> bytes:
    output = bytearray()
    while True:
        chunk = await stream.read(min(64 * 1024, max_bytes + 1 - len(output)))
        if not chunk:
            return bytes(output)
        output.extend(chunk)
        if len(output) > max_bytes:
            raise ProtocolError(f"KeepPeek session response exceeds {max_bytes} bytes")


def decode_session_body(body: bytes, max_bytes: int) -> bytes:
    if not body.startswith(b"\x1f\x8b"):
        if len(body) > max_bytes:
            raise ProtocolError(f"KeepPeek session response exceeds {max_bytes} bytes")
        return body
    try:
        with gzip.GzipFile(fileobj=io.BytesIO(body)) as stream:
            decoded = stream.read(max_bytes + 1)
    except (EOFError, OSError) as error:
        raise ProtocolError("KeepPeek returned invalid gzip session data") from error
    if len(decoded) > max_bytes:
        raise ProtocolError(f"KeepPeek decompressed response exceeds {max_bytes} bytes")
    return decoded


def _mapping(value: object, name: str) -> Mapping[str, object]:
    if not isinstance(value, dict) or not all(isinstance(key, str) for key in value):
        raise ProtocolError(f"KeepPeek returned an invalid {name}")
    return cast(dict[str, object], value)


def _required_string(mapping: Mapping[str, object], key: str) -> str:
    value = mapping.get(key)
    if not isinstance(value, str) or not value:
        raise ProtocolError(f"KeepPeek response is missing {key}")
    return value


_LOCAL_NETWORKS: tuple[ipaddress.IPv4Network | ipaddress.IPv6Network, ...] = (
    ipaddress.ip_network("127.0.0.0/8"),
    ipaddress.ip_network("10.0.0.0/8"),
    ipaddress.ip_network("172.16.0.0/12"),
    ipaddress.ip_network("192.168.0.0/16"),
    ipaddress.ip_network("169.254.0.0/16"),
    ipaddress.ip_network("::1/128"),
    ipaddress.ip_network("fc00::/7"),
    ipaddress.ip_network("fe80::/10"),
)


def loopback_hostname(hostname: str | None) -> bool:
    if hostname == "localhost":
        return True
    if hostname is None:
        return False
    try:
        return ipaddress.ip_address(hostname).is_loopback
    except ValueError:
        return False


def local_network_hostname(hostname: str | None) -> bool:
    """Return whether hostname matches KeepPeek's default trusted local networks or mDNS .local."""
    if loopback_hostname(hostname):
        return True
    if hostname is None:
        return False
    normalized = hostname.rstrip(".").casefold()
    if normalized.endswith(".local") and len(normalized) > len(".local"):
        return True
    try:
        addr = ipaddress.ip_address(hostname)
    except ValueError:
        return False
    if isinstance(addr, ipaddress.IPv6Address) and addr.ipv4_mapped is not None:
        addr = addr.ipv4_mapped
    return any(addr in network for network in _LOCAL_NETWORKS)


class KeepPeekClient:
    def __init__(
        self,
        base_url: str,
        access_key: str,
        source_id: str,
        stream: LiteralStream,
        generation: int,
        frame_handler: FrameHandler,
    ) -> None:
        parsed = urlsplit(base_url)
        if parsed.scheme not in {"http", "https"} or not parsed.netloc:
            raise ValueError("KeepPeek URL must be an absolute HTTP or HTTPS URL")
        if parsed.username is not None or parsed.password is not None:
            raise ValueError("KeepPeek URL must not contain credentials")
        if not access_key and not local_network_hostname(parsed.hostname):
            raise ValueError("KeepPeek access key is required")
        if not source_id:
            raise ValueError("KeepPeek source ID is required")
        self._base_url = base_url.rstrip("/")
        self._access_key = access_key or None
        self._source_id = source_id
        self._stream = stream
        self._generation = generation
        self._frame_handler = frame_handler
        register_aiortc_video_extensions()
        self._peer = RTCPeerConnection()
        self._video_transceiver = self._peer.addTransceiver("video", direction="recvonly")
        # KeepPeek requires these exact pre-negotiated IDs and reliability modes.
        self._control = self._peer.createDataChannel(
            "control-channel", negotiated=True, id=0, ordered=True
        )
        self._reliable = self._peer.createDataChannel(
            "reliable-data", negotiated=True, id=1, ordered=True
        )
        self._unreliable = self._peer.createDataChannel(
            "unreliable-data",
            negotiated=True,
            id=2,
            ordered=False,
            maxRetransmits=0,
        )
        self._control_open = asyncio.Event()
        self._reliable_open = asyncio.Event()
        self._unreliable_open = asyncio.Event()
        self._capabilities_ready = asyncio.Event()
        self._lost = asyncio.Event()
        self._pending: dict[int, asyncio.Future[pb.Response]] = {}
        self._next_request_id = 1
        self._capabilities: pb.ServerCapabilities | None = None
        self._subscription: ActiveSubscription | None = None
        self._live_events: LiveEventAssembler | None = None
        self._snapshot_transfers: dict[str, _SnapshotTransferAssembler] = {}
        self._audio_receivers: dict[str, _AudioStreamReceiver] = {}
        self._published_atomic_ids: set[str] = set()
        self._rtp_assembler = RtpVideoAssembler()
        self._rtp_codec: CodecName | None = None
        self._rtp_hook_installed = False
        self._active_variant_id: str | None = None
        self._awaiting_variant_keyframe = False
        self._event_publisher = AtomicEventPublisher(self._request, self._send_reliable_message)
        self._session_id: str | None = None
        self._closed = False
        self._control.on("open", self._control_open.set)
        self._reliable.on("open", self._reliable_open.set)
        self._unreliable.on("open", self._unreliable_open.set)
        self._control.on("message", self._on_control_message)
        self._reliable.on("message", self._on_data_message)
        self._peer.on("connectionstatechange", self._on_connection_state_change)

    @property
    def generation(self) -> int:
        return self._generation

    @property
    def subscription(self) -> ActiveSubscription:
        if self._subscription is None:
            raise RuntimeError("KeepPeek media subscription is not active")
        return self._subscription

    @property
    def capabilities(self) -> pb.ServerCapabilities | None:
        return self._capabilities

    @property
    def atomic_publications_used(self) -> int:
        return len(self._published_atomic_ids)

    @property
    def needs_session_rotation(self) -> bool:
        return len(self._published_atomic_ids) >= MAX_ATOMIC_PUBLICATIONS_PER_SESSION

    @property
    def semantic_search_supported(self) -> bool:
        caps = self._capabilities
        return caps is not None and SEMANTIC_SEARCH_CAPABILITY in caps.capability_ids

    def advertised_event_types(self, source_id: str | None = None) -> tuple[str, ...]:
        caps = self._capabilities
        if caps is None:
            return ()
        target = source_id or (
            self._subscription.source_id if self._subscription else self._source_id
        )
        source = next((item for item in caps.source_sessions if item.source_id == target), None)
        if source is None:
            return ()
        return tuple(sorted({et.event_type for et in source.event_types}))

    async def connect_control_only(self) -> pb.ServerCapabilities:
        """Open a control-only WebRTC session to inspect KeepPeek ServerCapabilities."""
        offer = await self._peer.createOffer()
        await self._peer.setLocalDescription(offer)
        answer = await self._create_session(self._peer.localDescription)
        await self._peer.setRemoteDescription(answer)
        await self._wait_for(self._control_open, "control data channel")
        await self._wait_for(self._reliable_open, "reliable data channel")
        await self._wait_for(self._unreliable_open, "unreliable data channel")
        await self._wait_for(self._capabilities_ready, "ServerCapabilities")
        capabilities = self._capabilities
        if capabilities is None:
            raise ProtocolError("KeepPeek did not provide ServerCapabilities")
        return capabilities

    async def connect(self) -> ActiveSubscription:
        offer = await self._peer.createOffer()
        await self._peer.setLocalDescription(offer)
        answer = await self._create_session(self._peer.localDescription)
        await self._peer.setRemoteDescription(answer)
        # Hook the video receiver before subscribing so it catches initial keyframe packets.
        self._install_rtp_receiver(self._video_transceiver.mid, None)
        await self._wait_for(self._control_open, "control data channel")
        await self._wait_for(self._reliable_open, "reliable data channel")
        await self._wait_for(self._unreliable_open, "unreliable data channel")
        await self._wait_for(self._capabilities_ready, "ServerCapabilities")
        capabilities = self._capabilities
        if capabilities is None:
            raise ProtocolError("KeepPeek did not provide ServerCapabilities")
        source = self._select_source(capabilities)
        subscription = await self._subscribe(source)
        self._subscription = subscription
        LOGGER.info(
            "subscribed source_id=%s stream=%s codec=%s",
            subscription.source_id,
            subscription.stream_id,
            subscription.codec,
        )
        return subscription

    async def wait_until_lost(self) -> None:
        await self._lost.wait()

    async def subscribe_events(self, subscription_id: str) -> None:
        if self._live_events is not None:
            raise RuntimeError("KeepPeek event subscription is already active")
        subscription = self.subscription
        assembler = LiveEventAssembler(subscription_id)
        self._live_events = assembler
        try:
            response = await self._request(
                pb.Request(
                    subscribe_events=pb.SubscribeEvents(
                        subscription_id=subscription_id,
                        source_ids=[subscription.source_id],
                        event_types=["person", "vehicle"],
                        media_kinds=[pb.MEDIA_KIND_VIDEO],
                        attachment_routes=[
                            pb.EventAttachmentRoute(
                                attachment_type="snapshot",
                                content_type="image/jpeg",
                                channel=pb.DATA_CHANNEL_KIND_RELIABLE_DATA,
                            )
                        ],
                    )
                )
            )
            if response.ok.WhichOneof("result") != "subscription_result":
                raise ProtocolError("KeepPeek event subscription response omitted its result")
            result = response.ok.subscription_result
            if (
                result.subscription_id != subscription_id
                or result.WhichOneof("delivery") != "events"
            ):
                raise ProtocolError("KeepPeek changed the event subscription identity")
            routes = result.events.attachment_routes
            if len(routes) != 1 or routes[0] != pb.EventAttachmentRoute(
                attachment_type="snapshot",
                content_type="image/jpeg",
                channel=pb.DATA_CHANNEL_KIND_RELIABLE_DATA,
            ):
                raise ProtocolError("KeepPeek changed the event attachment route")
        except Exception:
            self._live_events = None
            raise

    async def wait_for_live_event(self, timeout_seconds: float) -> LiveEventDelivery:
        assembler = self._live_events
        if assembler is None:
            raise RuntimeError("KeepPeek event subscription is not active")
        delivery = await assembler.wait(timeout_seconds)
        if self._live_events is assembler:
            self._live_events = LiveEventAssembler(assembler.subscription_id)
        return delivery

    async def publish_event(self, event: pb.Event, generation: int) -> None:
        subscription = self.subscription
        if generation != self._generation or self._lost.is_set():
            raise SessionLostError("detection belongs to an inactive KeepPeek session")
        if (
            event.source_id != subscription.source_id
            or event.source_session_id != subscription.source_session_id
        ):
            raise ProtocolError("detection identity does not match the active media subscription")
        last_error: Exception | None = None
        for attempt in range(3):
            try:
                await self._request(pb.Request(publish_event=pb.PublishEvent(event=event)))
                return
            except (TimeoutError, SessionLostError) as error:
                last_error = error
                if self._lost.is_set() or attempt == 2:
                    break
                await asyncio.sleep(0.2 * (attempt + 1))
        raise SessionLostError("unable to confirm detection publication") from last_error

    async def publish_event_with_attachment(
        self, event: pb.Event, attachment: EventAttachment, generation: int
    ) -> None:
        subscription = self.subscription
        if generation != self._generation or self._lost.is_set():
            raise SessionLostError("detection belongs to an inactive KeepPeek session")
        if (
            event.source_id != subscription.source_id
            or event.source_session_id != subscription.source_session_id
        ):
            raise ProtocolError("detection identity does not match the active media subscription")
        self._published_atomic_ids.add(publication_identity(event))
        await self._event_publisher.publish(event, attachment)

    async def get_camera_snapshot(
        self, source_id: str, *, max_dimension: int = 1920
    ) -> bytes | None:
        """Request a high-resolution JPEG snapshot over KeepPeek's control/data channel."""
        response = await self._request(
            pb.Request(
                camera_control_command=pb.CameraControlCommand(
                    get_snapshot=pb.GetCameraSnapshot(
                        source_id=source_id,
                        max_dimension=max(64, min(max_dimension, 4096)),
                        allow_data_channel_chunking=True,
                    )
                )
            )
        )
        if response.ok.WhichOneof("result") != "camera_snapshot_result":
            return None
        result = response.ok.camera_snapshot_result
        if result.payload:
            return bytes(result.payload)
        transfer_id = result.transfer_id
        chunk_count = result.chunk_count
        if not transfer_id or chunk_count < 1 or chunk_count > MAX_CAMERA_SNAPSHOT_CHUNKS:
            return None
        assembler = self._snapshot_transfers.get(transfer_id)
        if assembler is None:
            assembler = _SnapshotTransferAssembler(
                transfer_id, int(chunk_count), int(result.total_bytes)
            )
            self._snapshot_transfers[transfer_id] = assembler
        try:
            return await asyncio.wait_for(assembler.future, timeout=CONTROL_TIMEOUT_SECONDS)
        finally:
            self._snapshot_transfers.pop(transfer_id, None)

    async def replace_event_search_terms(
        self,
        event_id: str,
        source_id: str,
        terms: Sequence[tuple[pb.EventSearchField.ValueType, str]],
    ) -> None:
        """Replace searchable face, object-class, or text terms on a committed event."""
        proto_terms: list[pb.EventSearchTerm] = []
        for field_enum, raw_value in terms:
            cleaned = " ".join(raw_value.split()).strip()
            if not cleaned:
                continue
            encoded = cleaned.encode("utf-8")[:256].decode("utf-8", errors="ignore").strip()
            if not encoded:
                continue
            proto_terms.append(pb.EventSearchTerm(field=field_enum, value=encoded))
            if len(proto_terms) >= MAX_SEARCH_TERMS_PER_EVENT:
                break
        if not proto_terms:
            return
        await self._request(
            pb.Request(
                event_search_command=pb.EventSearchCommand(
                    replace_terms=pb.ReplaceEventSearchTerms(
                        event_id=event_id,
                        source_id=source_id,
                        terms=proto_terms,
                    )
                )
            )
        )

    async def set_event_search_embedding(
        self,
        event_id: str,
        source_id: str,
        model_id: str,
        values: Sequence[float],
        *,
        model_version: str = "1",
        producer_id: str = "keeppeek-ai",
        event_revision: int | None = None,
    ) -> None:
        """Store a normalized semantic vector embedding for a committed KeepPeek event."""
        if not self.semantic_search_supported or not values or len(values) > 4096:
            return
        created = timestamp_pb2.Timestamp()
        created.FromDatetime(datetime.now(UTC))
        embedding = pb.EventSearchEmbedding(
            model_id=model_id.strip()[:128],
            values=[float(v) for v in values],
            model_version=model_version.strip()[:128],
            producer_id=producer_id.strip()[:128],
            created_at=created,
        )
        if event_revision is not None and event_revision >= 1:
            embedding.event_revision = event_revision
        await self._request(
            pb.Request(
                event_search_command=pb.EventSearchCommand(
                    set_embedding=pb.SetEventSearchEmbedding(
                        event_id=event_id,
                        source_id=source_id,
                        embedding=embedding,
                    )
                )
            )
        )

    async def subscribe_audio(
        self,
        subscription_id: str,
        audio_handler: AudioHandler,
        *,
        variant_id: str = "",
    ) -> str | None:
        """Subscribe to live camera audio over KeepPeek reliable-data delivery."""
        subscription = self.subscription
        response = await self._request(
            pb.Request(
                subscribe_media=pb.SubscribeMedia(
                    subscription_id=subscription_id,
                    source_session_id=subscription.source_session_id,
                    kind=pb.MEDIA_KIND_AUDIO,
                    requested_delivery_transport=pb.DELIVERY_TRANSPORT_RELIABLE_DATA,
                    variant_id=variant_id,
                )
            )
        )
        if response.ok.WhichOneof("result") != "subscription_result":
            return None
        result = response.ok.subscription_result
        if result.WhichOneof("delivery") != "media_data":
            return None
        delivery = result.media_data
        audio_fmt = delivery.format.audio if delivery.HasField("format") else pb.AudioDataFormat()
        receiver = _AudioStreamReceiver(
            binding_id=delivery.stream_binding_id,
            codec=delivery.codec.name.casefold() if delivery.HasField("codec") else "aac",
            sample_rate_hz=int(audio_fmt.sample_rate_hz) or 16000,
            channel_count=int(audio_fmt.channel_count) or 1,
            decoder_config=bytes(audio_fmt.decoder_config),
            handler=audio_handler,
        )
        self._audio_receivers[delivery.stream_binding_id] = receiver
        return delivery.stream_binding_id

    def ptz_capability(self, source_id: str | None = None) -> PtzCapabilities:
        if source_id is not None:
            target_id = _require_ptz_source_id(source_id)
        elif self._subscription is not None:
            target_id = self._subscription.source_id
        else:
            target_id = self._source_id
        capabilities = self._capabilities
        if capabilities is None:
            return PtzCapabilities()
        camera = next(
            (item for item in capabilities.cameras if item.source_id == target_id),
            None,
        )
        if camera is None or not camera.HasField("ptz"):
            return PtzCapabilities()
        return PtzCapabilities(
            supported=bool(camera.ptz.supported),
            continuous=bool(camera.ptz.continuous),
            relative=bool(camera.ptz.relative),
            presets=bool(camera.ptz.presets),
            zoom=bool(camera.ptz.zoom),
        )

    async def ptz_continuous(
        self, source_id: str, pan: float, tilt: float, zoom: float = 0.0
    ) -> None:
        target_id = _require_ptz_source_id(source_id)
        clamped_pan = _clamp_ptz_axis("pan", pan)
        clamped_tilt = _clamp_ptz_axis("tilt", tilt)
        clamped_zoom = _clamp_ptz_axis("zoom", zoom)
        if clamped_pan == 0.0 and clamped_tilt == 0.0 and clamped_zoom == 0.0:
            raise ValueError("PTZ continuous movement must include a nonzero axis")
        await self._ptz_request(
            pb.PtzCommand(
                source_id=target_id,
                continuous=pb.PtzContinuous(
                    pan=clamped_pan,
                    tilt=clamped_tilt,
                    zoom=clamped_zoom,
                ),
            )
        )

    async def ptz_stop(self, source_id: str) -> None:
        target_id = _require_ptz_source_id(source_id)
        await self._ptz_request(pb.PtzCommand(source_id=target_id, stop=pb.PtzStop()))

    async def ptz_list_presets(self, source_id: str) -> list[PtzPresetInfo]:
        target_id = _require_ptz_source_id(source_id)
        result = await self._ptz_request(
            pb.PtzCommand(source_id=target_id, list_presets=pb.PtzPresetList())
        )
        return [
            PtzPresetInfo(preset_id=int(preset.preset_id), name=str(preset.name))
            for preset in result.presets
        ]

    async def ptz_goto_preset(self, source_id: str, preset_id: int) -> None:
        target_id = _require_ptz_source_id(source_id)
        if isinstance(preset_id, bool) or not 1 <= preset_id <= PTZ_PRESET_ID_MAX:
            raise ValueError(f"PTZ preset ID must be between 1 and {PTZ_PRESET_ID_MAX}")
        await self._ptz_request(
            pb.PtzCommand(
                source_id=target_id,
                goto_preset=pb.PtzPresetGoto(preset_id=preset_id),
            )
        )

    async def _ptz_request(self, command: pb.PtzCommand) -> pb.PtzResult:
        assert command.source_id
        assert command.WhichOneof("action") is not None
        response = await self._request(
            pb.Request(camera_control_command=pb.CameraControlCommand(ptz=command))
        )
        if response.ok.WhichOneof("result") != "ptz_result":
            raise ProtocolError("KeepPeek PTZ response omitted its result")
        result = response.ok.ptz_result
        if result.source_id != command.source_id:
            raise ProtocolError("KeepPeek PTZ response source ID mismatch")
        return result

    def _send_reliable_message(self, message: pb.Message) -> None:
        if self._lost.is_set() or self._reliable.readyState != "open":
            raise SessionLostError("KeepPeek reliable data channel is unavailable")
        self._reliable.send(message.SerializeToString())

    async def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        session_id = self._session_id
        self._session_id = None
        if session_id is not None:
            try:
                await self._delete_session(session_id)
            except (aiohttp.ClientError, TimeoutError):
                LOGGER.debug("unable to delete ended KeepPeek session")
        await self._peer.close()
        self._signal_lost("KeepPeek session closed")

    async def _create_session(self, offer: RTCSessionDescription) -> RTCSessionDescription:
        body = gzip.compress(
            json.dumps({"offer": {"type": offer.type, "sdp": offer.sdp}}).encode("utf-8")
        )
        headers = {
            "Content-Encoding": "gzip",
            "Content-Type": "application/json",
        }
        if self._access_key is not None:
            headers["Authorization"] = f"Bearer {self._access_key}"
        timeout = aiohttp.ClientTimeout(total=CONNECT_TIMEOUT_SECONDS)
        try:
            async with (
                aiohttp.ClientSession(timeout=timeout) as session,
                session.post(f"{self._base_url}/create", data=body, headers=headers) as response,
            ):
                if response.status != 201:
                    raise ProtocolError(
                        f"KeepPeek session creation failed with HTTP {response.status}; "
                        "check the URL, access key, and server logs"
                    )
                response_body = await read_stream_limited(
                    response.content, MAX_SESSION_RESPONSE_BYTES
                )
        except aiohttp.ClientError as error:
            raise ProtocolError(
                "unable to connect to KeepPeek; check the URL and that the server is running"
            ) from error
        response_body = decode_session_body(response_body, MAX_SESSION_RESPONSE_BYTES)
        try:
            decoded = cast(object, json.loads(response_body.decode("utf-8")))
        except (UnicodeDecodeError, json.JSONDecodeError) as error:
            raise ProtocolError("KeepPeek returned invalid session JSON") from error
        create = _mapping(decoded, "create response")
        answer = _mapping(create.get("answer"), "SDP answer")
        self._session_id = _required_string(create, "session_id")
        if _required_string(answer, "type") != "answer":
            raise ProtocolError("KeepPeek returned a non-answer SDP description")
        return RTCSessionDescription(sdp=_required_string(answer, "sdp"), type="answer")

    async def _delete_session(self, session_id: str) -> None:
        headers = {"Content-Type": "application/json"}
        if self._access_key is not None:
            headers["Authorization"] = f"Bearer {self._access_key}"
        timeout = aiohttp.ClientTimeout(total=5)
        async with (
            aiohttp.ClientSession(timeout=timeout) as session,
            session.post(
                f"{self._base_url}/delete",
                json={"session_id": session_id},
                headers=headers,
            ) as response,
        ):
            if response.status not in {204, 404}:
                raise ProtocolError(f"KeepPeek session deletion failed with HTTP {response.status}")

    async def _wait_for(self, event: asyncio.Event, name: str) -> None:
        try:
            await asyncio.wait_for(event.wait(), timeout=CONNECT_TIMEOUT_SECONDS)
        except TimeoutError as error:
            raise ProtocolError(f"timed out waiting for KeepPeek {name}") from error
        if self._lost.is_set():
            raise SessionLostError(f"KeepPeek session ended before {name} became ready")

    def _select_source(self, capabilities: pb.ServerCapabilities) -> pb.SourceSession:
        if EVENT_PUBLICATION_CAPABILITY not in capabilities.capability_ids:
            raise ProtocolError(
                f"KeepPeek does not advertise required capability {EVENT_PUBLICATION_CAPABILITY}"
            )
        source = next(
            (
                candidate
                for candidate in capabilities.source_sessions
                if candidate.source_id == self._source_id
            ),
            None,
        )
        if source is None:
            known = any(camera.source_id == self._source_id for camera in capabilities.cameras)
            state = "offline" if known else "unknown"
            raise ProtocolError(f"configured KeepPeek source is {state}: {self._source_id}")
        if not source.HasField("video"):
            raise ProtocolError("configured KeepPeek source has no active video stream")
        event_types = {event_type.event_type for event_type in source.event_types}
        if not event_types.intersection(SUPPORTED_DETECTION_EVENT_TYPES):
            raise ProtocolError("configured KeepPeek source accepts no detector event type")
        eligible = [
            variant
            for variant in source.video.variants
            if pb.DELIVERY_TRANSPORT_RTP in variant.delivery_transports
            and variant.HasField("codec")
            and variant.codec.name.casefold() in {"h264", "h265"}
        ]
        if self._stream != "auto" and not any(
            variant.variant_id == self._stream for variant in eligible
        ):
            raise ProtocolError(f"configured stream {self._stream} has no RTP H.264/H.265 variant")
        if not eligible:
            raise ProtocolError("configured source has no RTP H.264/H.265 variant")
        return source

    async def _subscribe(self, source: pb.SourceSession) -> ActiveSubscription:
        exact_variant = "" if self._stream == "auto" else self._stream
        quality = pb.VIDEO_QUALITY_LOW if not exact_variant else pb.VIDEO_QUALITY_AUTO
        response = await self._request(
            pb.Request(
                subscribe_media=pb.SubscribeMedia(
                    subscription_id="object-detector-input",
                    source_session_id=source.source_session_id,
                    kind=pb.MEDIA_KIND_VIDEO,
                    requested_delivery_transport=pb.DELIVERY_TRANSPORT_RTP,
                    video_quality=quality,
                    variant_id=exact_variant,
                )
            )
        )
        if response.ok.WhichOneof("result") != "subscription_result":
            raise ProtocolError("KeepPeek subscription response omitted its media result")
        result = response.ok.subscription_result
        if result.WhichOneof("delivery") != "rtp" or not result.rtp.mid:
            raise ProtocolError("KeepPeek did not accept RTP video delivery")
        variant = next(
            (
                candidate
                for candidate in source.video.variants
                if candidate.variant_id == result.selected_variant_id
            ),
            None,
        )
        codec_name = variant.codec.name.casefold() if variant is not None else "h264"
        if codec_name not in {"h264", "h265"}:
            raise ProtocolError(f"KeepPeek selected unsupported codec {codec_name}")
        codec = cast(CodecName, codec_name)
        initial_variant = (
            result.live_quality.active_variant_id
            if result.HasField("live_quality")
            else result.selected_variant_id
        )
        if self._active_variant_id is None:
            self._active_variant_id = initial_variant
        if self._stream != "auto" and self._active_variant_id != self._stream:
            self._awaiting_variant_keyframe = True
        self._install_rtp_receiver(result.rtp.mid, codec)
        return ActiveSubscription(
            source_id=source.source_id,
            source_session_id=source.source_session_id,
            stream_id=result.selected_variant_id,
            mid=result.rtp.mid,
            codec=codec,
        )

    def _install_rtp_receiver(self, mid: str | None, codec: CodecName | None) -> None:
        if codec is not None:
            self._rtp_codec = codec
        if self._rtp_hook_installed:
            return
        self._rtp_hook_installed = True
        transceiver = next(
            (
                candidate
                for candidate in self._peer.getTransceivers()
                if mid is not None and candidate.mid == mid
            ),
            self._video_transceiver,
        )
        receiver = transceiver.receiver
        jb_attr = "_RTCRtpReceiver__jitter_buffer"
        jitter_buffer = getattr(receiver, jb_attr, None)
        if jitter_buffer is not None:
            setattr(receiver, jb_attr, _NoopDecodeJitterBuffer(jitter_buffer))

        original_handle_rtp_packet = receiver._handle_rtp_packet

        async def wrapped_handle_rtp_packet(packet: RtpPacket, arrival_time_ms: int) -> None:
            if not getattr(receiver, "_enabled", True):
                await original_handle_rtp_packet(packet, arrival_time_ms)
                return
            # Read __codecs and __rtx_ssrc per packet: aiortc 1.17+ replaces both dicts
            # inside receive() (and on renegotiation) after setRemoteDescription.
            codecs_map = cast(
                dict[int, RTCRtpCodecParameters],
                getattr(receiver, "_RTCRtpReceiver__codecs", {}),
            )
            rtx_ssrc_map = cast(
                dict[int, int],
                getattr(receiver, "_RTCRtpReceiver__rtx_ssrc", {}),
            )
            media_packet = packet
            codec_params = codecs_map.get(packet.payload_type)
            if codec_params is None:
                await original_handle_rtp_packet(packet, arrival_time_ms)
                return
            if aiortc_codecs.is_rtx(codec_params):
                orig_ssrc = rtx_ssrc_map.get(packet.ssrc)
                apt = codec_params.parameters.get("apt")
                if (
                    orig_ssrc is None
                    or not isinstance(apt, int)
                    or apt not in codecs_map
                    or len(packet.payload) < 2
                ):
                    await original_handle_rtp_packet(packet, arrival_time_ms)
                    return
                media_packet = unwrap_rtx(packet, payload_type=apt, ssrc=orig_ssrc)
                codec_params = codecs_map[apt]
            # Populated by the aiortc HeaderExtensionsMap DD monkey patch in rtp_video.
            dd = cast(
                DependencyDescriptor | None,
                getattr(media_packet.extensions, "dependency_descriptor", None),
            )
            resolved_codec = self._rtp_codec
            if codec_params.name.casefold() in {"h264", "h265"}:
                resolved_codec = cast(CodecName, codec_params.name.casefold())
            if resolved_codec is not None and media_packet.payload:
                assembled = self._rtp_assembler.push(
                    payload=media_packet.payload,
                    sequence_number=media_packet.sequence_number,
                    timestamp_90khz=media_packet.timestamp,
                    marker=bool(media_packet.marker),
                    dd=dd,
                    codec=resolved_codec,
                    received_at=datetime.now(UTC),
                    generation=self._generation,
                )
                if assembled is not None:
                    if self._stream != "auto" and self._active_variant_id != self._stream:
                        pass
                    elif self._awaiting_variant_keyframe:
                        if assembled.key_frame:
                            self._awaiting_variant_keyframe = False
                            self._frame_handler(assembled)
                    else:
                        self._frame_handler(assembled)
            await original_handle_rtp_packet(packet, arrival_time_ms)

        cast(Any, receiver)._handle_rtp_packet = wrapped_handle_rtp_packet

    async def _request(self, request: pb.Request) -> pb.Response:
        if self._lost.is_set() or self._control.readyState != "open":
            raise SessionLostError("KeepPeek control channel is unavailable")
        # Client requests use odd IDs. Server-originated control requests use even IDs.
        request_id = self._next_request_id
        self._next_request_id += 2
        request.request_id = request_id
        future: asyncio.Future[pb.Response] = asyncio.get_running_loop().create_future()
        self._pending[request_id] = future
        envelope = pb.ControlEnvelope(request=request)
        try:
            self._control.send(envelope.SerializeToString())
            response = await asyncio.wait_for(future, timeout=CONTROL_TIMEOUT_SECONDS)
        finally:
            self._pending.pop(request_id, None)
        if response.WhichOneof("result") == "error":
            raise RequestRejectedError(request_id, response.error)
        if response.WhichOneof("result") != "ok":
            raise ProtocolError(f"KeepPeek returned an invalid response for request {request_id}")
        return response

    def _on_control_message(self, value: object) -> None:
        if not isinstance(value, bytes):
            self._signal_lost("KeepPeek sent a non-binary control message")
            return
        envelope = pb.ControlEnvelope()
        try:
            envelope.ParseFromString(value)
        except ProtobufDecodeError:
            self._signal_lost("KeepPeek sent malformed control protobuf")
            return
        kind = envelope.WhichOneof("message")
        if kind == "response":
            future = self._pending.get(envelope.response.request_id)
            if future is not None and not future.done():
                response = pb.Response()
                response.CopyFrom(envelope.response)
                future.set_result(response)
        elif kind == "notification":
            notification_kind = envelope.notification.WhichOneof("event")
            if notification_kind == "initial_capabilities":
                capabilities = pb.ServerCapabilities()
                capabilities.CopyFrom(envelope.notification.initial_capabilities)
                self._capabilities = capabilities
                self._capabilities_ready.set()
                subscription = self._subscription
                if subscription is not None and not any(
                    source.source_session_id == subscription.source_session_id
                    for source in capabilities.source_sessions
                ):
                    self._signal_lost("subscribed KeepPeek source session ended")
            elif notification_kind == "subscription_stream_state":
                state = envelope.notification.subscription_stream_state
                if state.subscription_id == "object-detector-input" and state.active_variant_id:
                    previous = self._active_variant_id
                    self._active_variant_id = state.active_variant_id
                    if previous is not None and previous != state.active_variant_id:
                        self._awaiting_variant_keyframe = True
                        self._rtp_assembler.reset()
            elif notification_kind == "camera_updated":
                self._apply_camera_update(envelope.notification.camera_updated)
            elif notification_kind == "live_event" and self._live_events is not None:
                self._live_events.receive_event(envelope.notification.live_event)

    def _apply_camera_update(self, update: pb.CameraUpdated) -> None:
        capabilities = self._capabilities
        if capabilities is None or not update.HasField("camera"):
            return
        target_id = update.camera.source_id or update.source_id
        if not target_id:
            return
        for existing in capabilities.cameras:
            if existing.source_id == target_id:
                existing.CopyFrom(update.camera)
                return
        added = capabilities.cameras.add()
        added.CopyFrom(update.camera)

    def _on_data_message(self, value: object) -> None:
        if not isinstance(value, bytes):
            return
        message = pb.Message()
        try:
            message.ParseFromString(value)
        except ProtobufDecodeError:
            LOGGER.warning("discarding malformed reliable-data protobuf")
            return
        kind = message.WhichOneof("message")
        if (
            kind == "event"
            and message.event.WhichOneof("message") == "attachment"
            and self._live_events is not None
        ):
            self._live_events.receive_chunk(message.event.attachment)
        elif kind == "camera_snapshot" and message.camera_snapshot.WhichOneof("message") == "chunk":
            chunk = message.camera_snapshot.chunk
            assembler = self._snapshot_transfers.get(chunk.transfer_id)
            if assembler is None and 1 <= chunk.chunk_count <= MAX_CAMERA_SNAPSHOT_CHUNKS:
                assembler = _SnapshotTransferAssembler(chunk.transfer_id, int(chunk.chunk_count), 0)
                self._snapshot_transfers[chunk.transfer_id] = assembler
            if assembler is not None:
                assembler.receive_chunk(chunk)
        elif kind == "audio" and message.audio.WhichOneof("message") == "frame":
            frame = message.audio.frame
            receiver = self._audio_receivers.get(frame.stream_binding_id)
            if receiver is not None:
                receiver.receive_frame(frame)

    def _on_connection_state_change(self) -> None:
        if self._peer.connectionState in {"closed", "failed", "disconnected"}:
            self._signal_lost(f"KeepPeek peer connection is {self._peer.connectionState}")

    def _signal_lost(self, reason: str) -> None:
        if self._lost.is_set():
            return
        self._lost.set()
        error = SessionLostError(reason)
        for future in self._pending.values():
            if not future.done():
                future.set_exception(error)
        for transfer in self._snapshot_transfers.values():
            if not transfer.future.done():
                transfer.future.set_exception(error)


async def discover_capabilities(base_url: str, access_key: str) -> pb.ServerCapabilities:
    """Connect briefly to KeepPeek and return its live ServerCapabilities snapshot."""
    client = KeepPeekClient(base_url, access_key, "__discover__", "auto", 1, lambda *_: None)
    try:
        return await client.connect_control_only()
    finally:
        await client.close()
