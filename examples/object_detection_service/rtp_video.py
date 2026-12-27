# SPDX-License-Identifier: AGPL-3.0-only
"""AOM Dependency Descriptor RTP header extension support and H.264/H.265 depacketization."""

from dataclasses import dataclass, field
from datetime import datetime
from typing import cast

import aiortc.codecs as aiortc_codecs
from aiortc.rtcrtpparameters import (
    RTCRtcpFeedback,
    RTCRtpCodecParameters,
    RTCRtpHeaderExtensionParameters,
    RTCRtpParameters,
)
from aiortc.rtp import (
    HeaderExtensions,
    HeaderExtensionsMap,
    pack_header_extensions,
    unpack_header_extensions,
)

from detection_pipeline import CodecName, EncodedFrame

DD_EXTENSION_URI = (
    "https://aomediacodec.github.io/av1-rtp-spec/#dependency-descriptor-rtp-header-extension"
)
DD_EXTENSION_ID = 12
MOTION_EXTENSION_URI = "https://keeppeek.app/rtp-ext/motion-v1"
MOTION_EXTENSION_ID = 9
MOTION_EXTENSION_BYTES = 1
MOTION_NONE = 0
MOTION_GENERIC = 1
MOTION_COCO_OFFSET = 2
MOTION_VEHICLE = 82
MOTION_ANIMAL = 83
MOTION_PACKAGE = 84
MOTION_FACE = 85
MOTION_DOORBELL_PRESS = 86
MOTION_LINE_CROSSING = 87
MOTION_INTRUSION = 88
MOTION_TAMPER = 89
MOTION_OTHER = 255
COCO80_LABELS: tuple[str, ...] = (
    "person",
    "bicycle",
    "car",
    "motorcycle",
    "airplane",
    "bus",
    "train",
    "truck",
    "boat",
    "traffic light",
    "fire hydrant",
    "stop sign",
    "parking meter",
    "bench",
    "bird",
    "cat",
    "dog",
    "horse",
    "sheep",
    "cow",
    "elephant",
    "bear",
    "zebra",
    "giraffe",
    "backpack",
    "umbrella",
    "handbag",
    "tie",
    "suitcase",
    "frisbee",
    "skis",
    "snowboard",
    "sports ball",
    "kite",
    "baseball bat",
    "baseball glove",
    "skateboard",
    "surfboard",
    "tennis racket",
    "bottle",
    "wine glass",
    "cup",
    "fork",
    "knife",
    "spoon",
    "bowl",
    "banana",
    "apple",
    "sandwich",
    "orange",
    "broccoli",
    "carrot",
    "hot dog",
    "pizza",
    "donut",
    "cake",
    "chair",
    "couch",
    "potted plant",
    "bed",
    "dining table",
    "toilet",
    "tv",
    "laptop",
    "mouse",
    "remote",
    "keyboard",
    "cell phone",
    "microwave",
    "oven",
    "toaster",
    "sink",
    "refrigerator",
    "book",
    "clock",
    "vase",
    "scissors",
    "teddy bear",
    "hair drier",
    "toothbrush",
)
_MOTION_SPECIAL_LABELS: dict[int, str] = {
    MOTION_GENERIC: "motion",
    MOTION_VEHICLE: "vehicle",
    MOTION_ANIMAL: "animal",
    MOTION_PACKAGE: "package",
    MOTION_FACE: "face",
    MOTION_DOORBELL_PRESS: "doorbell_press",
    MOTION_LINE_CROSSING: "line_crossing",
    MOTION_INTRUSION: "intrusion",
    MOTION_TAMPER: "tamper",
    MOTION_OTHER: "other",
}
_MOTION_ATTR = "motion"
_MOTION_ID_ATTR = "_motion_id"
STREAM_METADATA_EXTENSION_URI = "https://keeppeek.app/rtp-ext/stream-metadata-v1"
STREAM_METADATA_EXTENSION_ID = 14
STREAM_METADATA_VERSION = 1
STREAM_METADATA_BYTES = 4
_META_FLAG_AUDIO_PRESENT = 1 << 0
_META_FLAG_SOUND_ACTIVITY = 1 << 1
_META_FLAG_HINTS_PRESENT = 1 << 2
AUDIO_LEVEL_SILENCE_DBOV = 127
HINT_MOTION = 1 << 0
HINT_PERSON = 1 << 1
HINT_VEHICLE = 1 << 2
HINT_ANIMAL = 1 << 3
HINT_PACKAGE = 1 << 4
HINT_LINE_CROSSING = 1 << 5
HINT_INTRUSION = 1 << 6
HINT_TAMPER = 1 << 7
HINT_DOORBELL_PRESS = 1 << 8
H265_PAYLOAD_TYPE = 103
H265_RTX_PAYLOAD_TYPE = 104
MAX_RTP_FRAME_BYTES = 8 * 1024 * 1024
MAX_RTP_FRAME_PACKETS = 1024
# Extended DD template dependency structure on keyframes (matches dependency_descriptor.rs).
_DD_KEYFRAME_TEMPLATE_STRUCTURE = bytes([0x80, 0x00, 0x3F, 0x40, 0x00])
_DD_ATTR = "dependency_descriptor"
_DD_ID_ATTR = "_dependency_descriptor_id"
_META_ATTR = "stream_metadata"
_META_ID_ATTR = "_stream_metadata_id"
_PATCHED_ATTR = "_keeppeek_dd_patched"


@dataclass(frozen=True)
class DependencyDescriptor:
    start_of_frame: bool
    end_of_frame: bool
    is_keyframe: bool
    frame_number: int


@dataclass(frozen=True)
class MotionExtension:
    code: int


def motion_label(code: int) -> str | None:
    """Return the canonical label for a 0..=255 `motion` RTP extension code."""
    if code == MOTION_NONE:
        return None
    if MOTION_COCO_OFFSET <= code < MOTION_COCO_OFFSET + len(COCO80_LABELS):
        return COCO80_LABELS[code - MOTION_COCO_OFFSET]
    return _MOTION_SPECIAL_LABELS.get(code)


def motion_code_from_label(label: str) -> int | None:
    """Resolve an object or event label onto its 0..=255 `motion` wire code."""
    normalized = label.strip().lower().replace("_", " ")
    if normalized in {"", "none"}:
        return MOTION_NONE
    if normalized in {"motion", "generic"}:
        return MOTION_GENERIC
    if normalized == "hair dryer":
        return MOTION_COCO_OFFSET + 78
    for code, name in _MOTION_SPECIAL_LABELS.items():
        if name.replace("_", " ") == normalized:
            return code
    try:
        return MOTION_COCO_OFFSET + COCO80_LABELS.index(normalized)
    except ValueError:
        return None


def parse_motion_extension(payload: bytes) -> MotionExtension | None:
    """Parse KeepPeek's 1-byte `u8` `motion` RTP header extension."""
    if len(payload) != MOTION_EXTENSION_BYTES:
        return None
    return MotionExtension(code=payload[0])


def serialize_motion_extension(motion: MotionExtension) -> bytes:
    """Serialize KeepPeek's 1-byte `u8` `motion` RTP header extension."""
    return bytes([motion.code & 0xFF])


@dataclass(frozen=True)
class StreamMetadata:
    audio_present: bool
    sound_activity: bool
    hints_present: bool
    hint_flags: int
    audio_level_dbov: int


def parse_stream_metadata_extension(payload: bytes) -> StreamMetadata | None:
    """Parse KeepPeek's 4-byte v1 live stream metadata RTP header extension."""
    if len(payload) != STREAM_METADATA_BYTES:
        return None
    if (payload[0] >> 4) != STREAM_METADATA_VERSION:
        return None
    audio_present = (payload[0] & _META_FLAG_AUDIO_PRESENT) != 0
    sound_activity = audio_present and (payload[0] & _META_FLAG_SOUND_ACTIVITY) != 0
    hints_present = (payload[0] & _META_FLAG_HINTS_PRESENT) != 0
    hint_flags = int.from_bytes(payload[1:3], "big") if hints_present else 0
    dbov = payload[3] if audio_present else AUDIO_LEVEL_SILENCE_DBOV
    if dbov > AUDIO_LEVEL_SILENCE_DBOV:
        dbov = AUDIO_LEVEL_SILENCE_DBOV
    return StreamMetadata(
        audio_present=audio_present,
        sound_activity=sound_activity,
        hints_present=hints_present,
        hint_flags=hint_flags,
        audio_level_dbov=dbov,
    )


def serialize_stream_metadata_extension(metadata: StreamMetadata) -> bytes:
    """Serialize KeepPeek's 4-byte v1 live stream metadata RTP header extension."""
    flags = STREAM_METADATA_VERSION << 4
    if metadata.audio_present:
        flags |= _META_FLAG_AUDIO_PRESENT
    if metadata.audio_present and metadata.sound_activity:
        flags |= _META_FLAG_SOUND_ACTIVITY
    if metadata.hints_present:
        flags |= _META_FLAG_HINTS_PRESENT
    hint_flags = (metadata.hint_flags & 0xFFFF) if metadata.hints_present else 0
    dbov = (
        min(max(metadata.audio_level_dbov, 0), AUDIO_LEVEL_SILENCE_DBOV)
        if metadata.audio_present
        else AUDIO_LEVEL_SILENCE_DBOV
    )
    return bytes([flags]) + hint_flags.to_bytes(2, "big") + bytes([dbov])


def serialize_dd_extension(dd: DependencyDescriptor) -> bytes:
    """Serialize an AOM Dependency Descriptor extension matching KeepPeek's Rust writer."""
    template_id = 0 if dd.is_keyframe else 1
    first_byte = (0x80 if dd.start_of_frame else 0) | (0x40 if dd.end_of_frame else 0) | template_id
    header = bytes([first_byte]) + (dd.frame_number & 0xFFFF).to_bytes(2, "big")
    if dd.start_of_frame and dd.is_keyframe:
        return header + _DD_KEYFRAME_TEMPLATE_STRUCTURE
    return header


def patch_aiortc_dependency_descriptor() -> None:
    """Monkey-patch aiortc's RTP header extension parser and serializer for AOM DD.

    Upstream aiortc hardcodes seven standard RTP header extensions in
    ``aiortc.rtp.HeaderExtensions`` and ``HeaderExtensionsMap`` and drops the AOM
    Dependency Descriptor ``extmap`` URI. Patching ``HeaderExtensions`` and
    ``HeaderExtensionsMap.{configure, get, set}`` exposes
    ``packet.extensions.dependency_descriptor`` directly without editing site-packages.
    Remove this patch once upstream aiortc supports DD natively.
    """
    if getattr(HeaderExtensionsMap, _PATCHED_ATTR, False):
        return

    if not hasattr(HeaderExtensions, _DD_ATTR):
        setattr(HeaderExtensions, _DD_ATTR, None)
    if not hasattr(HeaderExtensions, _META_ATTR):
        setattr(HeaderExtensions, _META_ATTR, None)
    if not hasattr(HeaderExtensions, _MOTION_ATTR):
        setattr(HeaderExtensions, _MOTION_ATTR, None)

    original_configure = HeaderExtensionsMap.configure
    original_get = HeaderExtensionsMap.get
    original_set = HeaderExtensionsMap.set

    def configure_with_dd(self: HeaderExtensionsMap, parameters: RTCRtpParameters) -> None:
        original_configure(self, parameters)
        dd_id = next(
            (ext.id for ext in parameters.headerExtensions if ext.uri == DD_EXTENSION_URI),
            getattr(self, _DD_ID_ATTR, None),
        )
        if dd_id is not None:
            setattr(self, _DD_ID_ATTR, dd_id)
        meta_id = next(
            (
                ext.id
                for ext in parameters.headerExtensions
                if ext.uri == STREAM_METADATA_EXTENSION_URI
            ),
            getattr(self, _META_ID_ATTR, None),
        )
        if meta_id is not None:
            setattr(self, _META_ID_ATTR, meta_id)
        motion_id = next(
            (ext.id for ext in parameters.headerExtensions if ext.uri == MOTION_EXTENSION_URI),
            getattr(self, _MOTION_ID_ATTR, None),
        )
        if motion_id is not None:
            setattr(self, _MOTION_ID_ATTR, motion_id)

    def get_with_dd(
        self: HeaderExtensionsMap, extension_profile: int, extension_value: bytes
    ) -> HeaderExtensions:
        values = original_get(self, extension_profile, extension_value)
        dd_id = cast(int | None, getattr(self, _DD_ID_ATTR, None))
        meta_id = cast(int | None, getattr(self, _META_ID_ATTR, None))
        motion_id = cast(int | None, getattr(self, _MOTION_ID_ATTR, None))
        dd: DependencyDescriptor | None = None
        meta: StreamMetadata | None = None
        motion: MotionExtension | None = None
        if dd_id is not None or meta_id is not None or motion_id is not None:
            for x_id, x_value in unpack_header_extensions(extension_profile, extension_value):
                if dd_id is not None and x_id == dd_id:
                    dd = parse_dd_extension(x_value)
                elif meta_id is not None and x_id == meta_id:
                    meta = parse_stream_metadata_extension(x_value)
                elif motion_id is not None and x_id == motion_id:
                    motion = parse_motion_extension(x_value)
        setattr(values, _DD_ATTR, dd)
        setattr(values, _META_ATTR, meta)
        setattr(values, _MOTION_ATTR, motion)
        return values

    def set_with_dd(self: HeaderExtensionsMap, values: HeaderExtensions) -> tuple[int, bytes]:
        extension_profile, extension_value = original_set(self, values)
        dd_id = cast(int | None, getattr(self, _DD_ID_ATTR, None))
        dd = getattr(values, _DD_ATTR, None)
        meta_id = cast(int | None, getattr(self, _META_ID_ATTR, None))
        meta = getattr(values, _META_ATTR, None)
        motion_id = cast(int | None, getattr(self, _MOTION_ID_ATTR, None))
        motion = getattr(values, _MOTION_ATTR, None)
        if (
            (dd_id is None or dd is None)
            and (meta_id is None or meta is None)
            and (motion_id is None or motion is None)
        ):
            return extension_profile, extension_value
        extensions = (
            unpack_header_extensions(extension_profile, extension_value) if extension_value else []
        )
        if dd_id is not None and dd is not None:
            raw_dd = (
                dd
                if isinstance(dd, bytes)
                else serialize_dd_extension(cast(DependencyDescriptor, dd))
            )
            extensions.append((dd_id, raw_dd))
        if meta_id is not None and meta is not None:
            raw_meta = (
                meta
                if isinstance(meta, bytes)
                else serialize_stream_metadata_extension(cast(StreamMetadata, meta))
            )
            extensions.append((meta_id, raw_meta))
        if motion_id is not None and motion is not None:
            raw_motion = (
                motion
                if isinstance(motion, bytes)
                else serialize_motion_extension(cast(MotionExtension, motion))
            )
            extensions.append((motion_id, raw_motion))
        return pack_header_extensions(extensions)

    HeaderExtensionsMap.configure = configure_with_dd  # type: ignore[method-assign]
    HeaderExtensionsMap.get = get_with_dd  # type: ignore[method-assign]
    HeaderExtensionsMap.set = set_with_dd  # type: ignore[method-assign]
    setattr(HeaderExtensionsMap, _PATCHED_ATTR, True)


_VIDEO_RTCP_FEEDBACK = [
    RTCRtcpFeedback(type="nack"),
    RTCRtcpFeedback(type="nack", parameter="pli"),
    RTCRtcpFeedback(type="goog-remb"),
]
# aiortc registers only Baseline (42001f) and Constrained Baseline (42e01f).
# Cameras and fixtures often stream Main, High, or Constrained High, which str0m needs in SDP.
_H264_EXTRA_PROFILE_LEVEL_IDS = ("640033", "640c33", "4d0033")


def _append_video_codec(
    video_codecs: list[RTCRtpCodecParameters],
    used_pts: set[int],
    *,
    mime_type: str,
    preferred_pt: int,
    parameters: dict[str, int | str | None],
) -> None:
    pt = preferred_pt
    while pt in used_pts or (pt + 1) in used_pts:
        pt += 2
    used_pts.add(pt)
    used_pts.add(pt + 1)
    video_codecs.extend(
        [
            RTCRtpCodecParameters(
                mimeType=mime_type,
                clockRate=90000,
                payloadType=pt,
                rtcpFeedback=list(_VIDEO_RTCP_FEEDBACK),
                parameters=parameters,
            ),
            RTCRtpCodecParameters(
                mimeType="video/rtx",
                clockRate=90000,
                payloadType=pt + 1,
                parameters={"apt": pt},
            ),
        ]
    )


def register_aiortc_video_extensions() -> None:
    """Register H.264 Main/High, H.265, and AOM Dependency Descriptor support in aiortc."""
    # ponytail: aiortc lacks H.264 Main/High, H.265, and custom header extension entries;
    # registering them plus monkey-patching aiortc.rtp keeps all patches self-contained.
    patch_aiortc_dependency_descriptor()
    video_codecs = aiortc_codecs.CODECS["video"]
    used_pts = {codec.payloadType for codec in video_codecs}
    if not any(codec.mimeType.casefold() == "video/h265" for codec in video_codecs):
        _append_video_codec(
            video_codecs,
            used_pts,
            mime_type="video/H265",
            preferred_pt=H265_PAYLOAD_TYPE,
            parameters={},
        )

    existing_h264_profiles = {
        str(codec.parameters.get("profile-level-id", ""))[:4].casefold()
        for codec in video_codecs
        if codec.mimeType.casefold() == "video/h264"
    }
    next_pt = H265_RTX_PAYLOAD_TYPE + 1
    for profile_level_id in _H264_EXTRA_PROFILE_LEVEL_IDS:
        prefix = profile_level_id[:4].casefold()
        if prefix in existing_h264_profiles:
            continue
        _append_video_codec(
            video_codecs,
            used_pts,
            mime_type="video/H264",
            preferred_pt=next_pt,
            parameters={
                "level-asymmetry-allowed": "1",
                "packetization-mode": "1",
                "profile-level-id": profile_level_id,
            },
        )
        existing_h264_profiles.add(prefix)
        next_pt += 2

    video_exts = aiortc_codecs.HEADER_EXTENSIONS["video"]
    if not any(ext.uri == DD_EXTENSION_URI for ext in video_exts):
        used_ids = {ext.id for ext in video_exts}
        ext_id = DD_EXTENSION_ID
        if ext_id in used_ids:
            ext_id = next(candidate for candidate in range(1, 15) if candidate not in used_ids)
        video_exts.append(RTCRtpHeaderExtensionParameters(id=ext_id, uri=DD_EXTENSION_URI))
    if not any(ext.uri == STREAM_METADATA_EXTENSION_URI for ext in video_exts):
        used_ids = {ext.id for ext in video_exts}
        ext_id = STREAM_METADATA_EXTENSION_ID
        if ext_id in used_ids:
            ext_id = next(candidate for candidate in range(1, 15) if candidate not in used_ids)
        video_exts.append(
            RTCRtpHeaderExtensionParameters(id=ext_id, uri=STREAM_METADATA_EXTENSION_URI)
        )
    if not any(ext.uri == MOTION_EXTENSION_URI for ext in video_exts):
        used_ids = {ext.id for ext in video_exts}
        ext_id = MOTION_EXTENSION_ID
        if ext_id in used_ids:
            ext_id = next(candidate for candidate in range(1, 15) if candidate not in used_ids)
        video_exts.append(RTCRtpHeaderExtensionParameters(id=ext_id, uri=MOTION_EXTENSION_URI))


def parse_dd_extension(payload: bytes) -> DependencyDescriptor | None:
    if len(payload) < 3:
        return None
    template_id = payload[0] & 0x3F
    return DependencyDescriptor(
        start_of_frame=(payload[0] & 0x80) != 0,
        end_of_frame=(payload[0] & 0x40) != 0,
        is_keyframe=template_id == 0,
        frame_number=int.from_bytes(payload[1:3], "big"),
    )


@dataclass
class _CurrentFrame:
    codec: CodecName
    generation: int
    timestamp_90khz: int
    received_at: datetime
    frame_number: int | None
    is_keyframe: bool
    nals: list[bytes] = field(default_factory=list)
    byte_size: int = 0
    packet_count: int = 0


class RtpVideoAssembler:
    """Reassembles RFC 6184 H.264 and RFC 7798 H.265 RTP packets into Annex-B frames."""

    def __init__(
        self,
        max_frame_bytes: int = MAX_RTP_FRAME_BYTES,
        max_packets: int = MAX_RTP_FRAME_PACKETS,
    ) -> None:
        self._max_frame_bytes = max_frame_bytes
        self._max_packets = max_packets
        self._current: _CurrentFrame | None = None
        self._fu_buffer: bytearray | None = None
        self._last_seq: int | None = None
        self._h264_sps: bytes | None = None
        self._h264_pps: bytes | None = None
        self._h265_vps: bytes | None = None
        self._h265_sps: bytes | None = None
        self._h265_pps: bytes | None = None
        self.discarded = 0

    def reset(self) -> None:
        self._current = None
        self._fu_buffer = None
        self._last_seq = None
        self._h264_sps = None
        self._h264_pps = None
        self._h265_vps = None
        self._h265_sps = None
        self._h265_pps = None

    def push(
        self,
        *,
        payload: bytes,
        sequence_number: int,
        timestamp_90khz: int,
        marker: bool,
        dd: DependencyDescriptor | None,
        codec: CodecName,
        received_at: datetime,
        generation: int,
    ) -> EncodedFrame | None:
        if not payload:
            return None

        if self._last_seq is not None:
            delta = (sequence_number - self._last_seq) & 0xFFFF
            # Ignore late RTX or duplicate packets behind the active stream without rewinding seq.
            if delta == 0 or delta >= 0x8000:
                return None
            if delta != 1:
                self._discard_current()
        self._last_seq = sequence_number

        if self._current is not None and (
            self._current.generation != generation
            or self._current.codec != codec
            or (
                dd is not None
                and (dd.start_of_frame or dd.frame_number != self._current.frame_number)
            )
            or (dd is None and self._current.timestamp_90khz != timestamp_90khz)
        ):
            self._discard_current()

        if self._current is None:
            if dd is not None and not dd.start_of_frame:
                self.discarded += 1
                return None
            self._current = _CurrentFrame(
                codec=codec,
                generation=generation,
                timestamp_90khz=timestamp_90khz,
                received_at=received_at,
                frame_number=dd.frame_number if dd is not None else None,
                is_keyframe=dd.is_keyframe if dd is not None else False,
            )
        elif dd is not None:
            self._current.is_keyframe = self._current.is_keyframe or dd.is_keyframe

        current = self._current
        current.packet_count += 1
        if current.packet_count > self._max_packets:
            self._discard_current()
            return None

        nals = self._depacketize(codec, payload)
        if nals is None:
            self._discard_current()
            return None
        for nal in nals:
            self._record_nal(current, nal)
            if current.byte_size > self._max_frame_bytes:
                self._discard_current()
                return None

        is_end = dd.end_of_frame if dd is not None else marker
        if not is_end:
            return None

        if self._fu_buffer is not None or not current.nals:
            self._discard_current()
            return None

        annexb = self._build_annexb(current)
        assembled = EncodedFrame(
            codec=current.codec,
            timestamp=current.received_at,
            payload=annexb,
            key_frame=current.is_keyframe,
            generation=current.generation,
            frame_number=current.frame_number,
        )
        self._current = None
        self._fu_buffer = None
        return assembled

    def _discard_current(self) -> None:
        if self._current is not None or self._fu_buffer is not None:
            self.discarded += 1
        self._current = None
        self._fu_buffer = None

    def _depacketize(self, codec: CodecName, payload: bytes) -> list[bytes] | None:
        if codec == "h264":
            return self._depacketize_h264(payload)
        return self._depacketize_h265(payload)

    def _depacketize_h264(self, payload: bytes) -> list[bytes] | None:
        nal_type = payload[0] & 0x1F
        if 1 <= nal_type <= 23:
            if self._fu_buffer is not None:
                return None
            return [payload]
        if nal_type == 24:
            if self._fu_buffer is not None:
                return None
            return _unpack_aggregated_nals(payload, 1)
        if nal_type == 28:
            if len(payload) < 2:
                return None
            fu_header = payload[1]
            start = (fu_header & 0x80) != 0
            end = (fu_header & 0x40) != 0
            orig_header = (payload[0] & 0xE0) | (fu_header & 0x1F)
            if start:
                if self._fu_buffer is not None:
                    return None
                buf = bytearray([orig_header])
                buf.extend(payload[2:])
                if len(buf) > self._max_frame_bytes:
                    return None
                self._fu_buffer = buf
                return []
            if self._fu_buffer is None:
                return None
            if len(self._fu_buffer) + len(payload) - 2 > self._max_frame_bytes:
                return None
            self._fu_buffer.extend(payload[2:])
            if end:
                completed = bytes(self._fu_buffer)
                self._fu_buffer = None
                return [completed]
            return []
        return None

    def _depacketize_h265(self, payload: bytes) -> list[bytes] | None:
        if len(payload) < 2:
            return None
        nal_type = (payload[0] >> 1) & 0x3F
        if nal_type == 48:
            if self._fu_buffer is not None:
                return None
            return _unpack_aggregated_nals(payload, 2)
        if nal_type == 49:
            if len(payload) < 3:
                return None
            fu_header = payload[2]
            start = (fu_header & 0x80) != 0
            end = (fu_header & 0x40) != 0
            orig_type = fu_header & 0x3F
            hdr0 = (payload[0] & 0x81) | (orig_type << 1)
            hdr1 = payload[1]
            if start:
                if self._fu_buffer is not None:
                    return None
                buf = bytearray([hdr0, hdr1])
                buf.extend(payload[3:])
                if len(buf) > self._max_frame_bytes:
                    return None
                self._fu_buffer = buf
                return []
            if self._fu_buffer is None:
                return None
            if len(self._fu_buffer) + len(payload) - 3 > self._max_frame_bytes:
                return None
            self._fu_buffer.extend(payload[3:])
            if end:
                completed = bytes(self._fu_buffer)
                self._fu_buffer = None
                return [completed]
            return []
        if self._fu_buffer is not None:
            return None
        return [payload]

    def _record_nal(self, current: _CurrentFrame, nal: bytes) -> None:
        if not nal:
            return
        if current.codec == "h264":
            nal_type = nal[0] & 0x1F
            if nal_type == 7:
                self._h264_sps = nal
            elif nal_type == 8:
                self._h264_pps = nal
            elif nal_type == 5:
                current.is_keyframe = True
        elif len(nal) >= 2:
            nal_type = (nal[0] >> 1) & 0x3F
            if nal_type == 32:
                self._h265_vps = nal
            elif nal_type == 33:
                self._h265_sps = nal
            elif nal_type == 34:
                self._h265_pps = nal
            elif nal_type in {19, 20, 21}:
                current.is_keyframe = True
        current.nals.append(nal)
        current.byte_size += 4 + len(nal)

    def _build_annexb(self, current: _CurrentFrame) -> bytes:
        prefix: list[bytes] = []
        if current.is_keyframe:
            if current.codec == "h264":
                has_sps = any((nal[0] & 0x1F) == 7 for nal in current.nals if nal)
                has_pps = any((nal[0] & 0x1F) == 8 for nal in current.nals if nal)
                if not has_sps and self._h264_sps is not None:
                    prefix.append(self._h264_sps)
                if not has_pps and self._h264_pps is not None:
                    prefix.append(self._h264_pps)
            else:
                has_vps = any(((nal[0] >> 1) & 0x3F) == 32 for nal in current.nals if len(nal) >= 2)
                has_sps = any(((nal[0] >> 1) & 0x3F) == 33 for nal in current.nals if len(nal) >= 2)
                has_pps = any(((nal[0] >> 1) & 0x3F) == 34 for nal in current.nals if len(nal) >= 2)
                if not has_vps and self._h265_vps is not None:
                    prefix.append(self._h265_vps)
                if not has_sps and self._h265_sps is not None:
                    prefix.append(self._h265_sps)
                if not has_pps and self._h265_pps is not None:
                    prefix.append(self._h265_pps)
        output = bytearray()
        for nal in [*prefix, *current.nals]:
            output.extend(b"\x00\x00\x00\x01")
            output.extend(nal)
        return bytes(output)


def _unpack_aggregated_nals(payload: bytes, offset: int) -> list[bytes] | None:
    nals: list[bytes] = []
    pos = offset
    while pos < len(payload):
        if len(payload) - pos < 2:
            return None
        nal_len = int.from_bytes(payload[pos : pos + 2], "big")
        pos += 2
        if nal_len < 1 or pos + nal_len > len(payload):
            return None
        nals.append(payload[pos : pos + nal_len])
        pos += nal_len
    return nals
