# SPDX-License-Identifier: AGPL-3.0-only

import asyncio
import gzip
import math
import struct
from collections.abc import Callable
from datetime import UTC, datetime
from typing import Any, cast

import pytest
from aiortc import codecs as aiortc_codecs
from aiortc.rtcrtpparameters import (
    RTCRtpCodecParameters,
    RTCRtpHeaderExtensionParameters,
    RTCRtpParameters,
)
from aiortc.rtp import HeaderExtensions, HeaderExtensionsMap, RtpPacket, unwrap_rtx
from google.protobuf import any_pb2, timestamp_pb2

from detection_pipeline import EncodedFrame
from generated import webrtc_pb2 as pb
from keeppeek_client import (
    AtomicEventPublisher,
    EventAttachment,
    KeepPeekClient,
    LiveEventAssembler,
    LiveEventDelivery,
    ProtocolError,
    PtzCapabilities,
    PtzPresetInfo,
    RequestRejectedError,
    _NoopDecodeJitterBuffer,
    decode_session_body,
    read_stream_limited,
)
from rtp_video import (
    COCO80_LABELS,
    DD_EXTENSION_ID,
    DD_EXTENSION_URI,
    MOTION_EXTENSION_ID,
    MOTION_EXTENSION_URI,
    MOTION_OTHER,
    DependencyDescriptor,
    MotionExtension,
    RtpVideoAssembler,
    extract_sps_from_annexb,
    extract_sps_from_decoder_config,
    motion_code_from_label,
    motion_label,
    parse_motion_extension,
    register_aiortc_video_extensions,
    serialize_motion_extension,
)


def test_session_response_reader_enforces_byte_limit() -> None:
    async def scenario() -> None:
        reader = asyncio.StreamReader()
        reader.feed_data(b"123456")
        reader.feed_eof()

        with pytest.raises(ProtocolError, match="exceeds"):
            await read_stream_limited(reader, 5)

    asyncio.run(scenario())


def test_session_response_gzip_expansion_is_bounded() -> None:
    compressed = gzip.compress(b"x" * 6)

    with pytest.raises(ProtocolError, match="decompressed response exceeds"):
        decode_session_body(compressed, 5)


def test_session_response_decoder_accepts_plain_and_bounded_gzip() -> None:
    assert decode_session_body(b"plain", 5) == b"plain"
    assert decode_session_body(gzip.compress(b"plain"), 5) == b"plain"


def test_loopback_client_needs_no_secret_but_remote_clients_require_one() -> None:
    async def scenario() -> None:
        client = KeepPeekClient("http://127.0.0.1:3000", "", "camera-1", "sub", 1, lambda *_: None)
        await client.close()

    asyncio.run(scenario())

    with pytest.raises(ValueError, match="access key"):
        KeepPeekClient("https://keeppeek.example", "", "camera-1", "sub", 1, lambda *_: None)


def test_client_offer_advertises_h265_and_dependency_descriptor_extmap() -> None:
    async def scenario() -> None:
        client = KeepPeekClient("http://127.0.0.1:8081", "", "camera-1", "sub", 1, lambda *_: None)
        try:
            offer = await client._peer.createOffer()
            assert "H265/90000" in offer.sdp
            assert DD_EXTENSION_URI in offer.sdp
        finally:
            await client.close()

    asyncio.run(scenario())


def test_dd_extension_extraction_and_rtp_video_assembler_h264_and_h265() -> None:
    register_aiortc_video_extensions()
    register_aiortc_video_extensions()
    ext_map = HeaderExtensionsMap()
    ext_map.configure(
        RTCRtpParameters(
            headerExtensions=[
                RTCRtpHeaderExtensionParameters(id=1, uri="urn:ietf:params:rtp-hdrext:sdes:mid"),
                RTCRtpHeaderExtensionParameters(id=DD_EXTENSION_ID, uri=DD_EXTENSION_URI),
            ]
        )
    )

    def make_rtp_with_dd(ext_id: int, dd_bytes: bytes, seq: int = 10, ts: int = 9000) -> bytes:
        ext_len_padded = (len(dd_bytes) + 1 + 3) // 4 * 4
        ext_hdr = bytes([(ext_id << 4) | (len(dd_bytes) - 1)]) + dd_bytes
        ext_hdr = ext_hdr.ljust(ext_len_padded, b"\x00")
        rtp_hdr = struct.pack("!BBHLL", 0x90, 96, seq, ts, 0x12345678)
        ext_prefix = struct.pack("!HH", 0xBEDE, ext_len_padded // 4)
        return rtp_hdr + ext_prefix + ext_hdr + b"\x65\x88"

    key_dd_bytes = make_rtp_with_dd(
        DD_EXTENSION_ID,
        bytes([0x80, 0xFF, 0xFF, 0x80, 0x00, 0x3F, 0x40, 0x00]),
    )
    key_packet = RtpPacket.parse(key_dd_bytes, ext_map)
    assert getattr(key_packet.extensions, "dependency_descriptor", None) == DependencyDescriptor(
        start_of_frame=True,
        end_of_frame=False,
        is_keyframe=True,
        frame_number=65_535,
    )

    end_dd_bytes = make_rtp_with_dd(DD_EXTENSION_ID, bytes([0x41, 0x00, 0x00]))
    end_packet = RtpPacket.parse(end_dd_bytes, ext_map)
    assert getattr(end_packet.extensions, "dependency_descriptor", None) == DependencyDescriptor(
        start_of_frame=False,
        end_of_frame=True,
        is_keyframe=False,
        frame_number=0,
    )

    plain_packet = RtpPacket.parse(struct.pack("!BBHLL", 0x80, 96, 11, 9000, 0x12345678) + b"\x65")
    assert plain_packet.extensions.dependency_descriptor is None

    # Round-trip serialization and RTX unwrap keep dependency_descriptor with standard extensions.
    outbound = RtpPacket(
        payload_type=96, sequence_number=12, timestamp=9000, ssrc=1, payload=b"\x65"
    )
    outbound.extensions.mid = "0"
    outbound.extensions.dependency_descriptor = DependencyDescriptor(
        start_of_frame=True, end_of_frame=True, is_keyframe=True, frame_number=42
    )
    reparsed = RtpPacket.parse(outbound.serialize(ext_map), ext_map)
    assert reparsed.extensions.mid == "0"
    assert reparsed.extensions.dependency_descriptor == DependencyDescriptor(
        start_of_frame=True,
        end_of_frame=True,
        is_keyframe=True,
        frame_number=42,
    )
    rtx_wrapper = RtpPacket(
        payload_type=97,
        sequence_number=99,
        timestamp=9000,
        ssrc=2,
        payload=struct.pack("!H", 12) + b"\x65",
    )
    rtx_wrapper.extensions = reparsed.extensions
    unwrapped = unwrap_rtx(rtx_wrapper, payload_type=96, ssrc=1)
    assert unwrapped.extensions.dependency_descriptor == DependencyDescriptor(
        start_of_frame=True,
        end_of_frame=True,
        is_keyframe=True,
        frame_number=42,
    )
    assert isinstance(HeaderExtensions(), HeaderExtensions)

    meta_map = HeaderExtensionsMap()
    meta_map.configure(
        RTCRtpParameters(
            headerExtensions=[
                RTCRtpHeaderExtensionParameters(id=1, uri="urn:ietf:params:rtp-hdrext:sdes:mid"),
                RTCRtpHeaderExtensionParameters(id=DD_EXTENSION_ID, uri=DD_EXTENSION_URI),
                RTCRtpHeaderExtensionParameters(id=MOTION_EXTENSION_ID, uri=MOTION_EXTENSION_URI),
            ]
        )
    )
    meta_pkt = RtpPacket(
        payload_type=96, sequence_number=13, timestamp=9000, ssrc=1, payload=b"\x65"
    )
    meta_pkt.extensions.mid = "0"
    meta_pkt.extensions.dependency_descriptor = DependencyDescriptor(True, True, True, 43)
    meta_pkt.extensions.motion = MotionExtension(code=18)
    meta_reparsed = RtpPacket.parse(meta_pkt.serialize(meta_map), meta_map)
    assert meta_reparsed.extensions.dependency_descriptor == DependencyDescriptor(
        True, True, True, 43
    )
    assert meta_reparsed.extensions.motion == MotionExtension(code=18)
    assert len(COCO80_LABELS) == 80
    assert motion_label(0) is None
    assert motion_label(1) == "motion"
    assert motion_label(2) == "person"
    assert motion_label(18) == "dog"
    assert motion_label(81) == "toothbrush"
    assert motion_label(90) is None
    assert motion_label(100_000) is None
    assert motion_label(MOTION_OTHER) == "other"
    assert MOTION_OTHER == 0xFFFF_FFFF
    assert motion_code_from_label("HAIR_DRYER") == 80
    assert motion_code_from_label("doorbell_press") == 86
    assert parse_motion_extension(b"") is None
    assert parse_motion_extension(b"\x01") is None
    assert parse_motion_extension(b"\x01\x02\x03") is None
    assert parse_motion_extension(b"\x01\x02\x03\x04\x05") is None
    assert serialize_motion_extension(MotionExtension(code=18)) == b"\x00\x00\x00\x12"
    assert serialize_motion_extension(MotionExtension(code=MOTION_OTHER)) == b"\xff\xff\xff\xff"
    assert parse_motion_extension(b"\x00\x01\x86\xa0") == MotionExtension(code=100_000)
    assert parse_motion_extension(b"\xff\xff\xff\xff") == MotionExtension(code=0xFFFF_FFFF)

    h264 = RtpVideoAssembler()
    t0 = datetime(2026, 9, 2, 12, 0, tzinfo=UTC)
    assert (
        h264.push(
            payload=b"\x67\x42\x00\x1f",
            sequence_number=1,
            timestamp_90khz=0,
            marker=False,
            dd=DependencyDescriptor(True, False, True, 0),
            codec="h264",
            received_at=t0,
            generation=2,
        )
        is None
    )
    f0 = h264.push(
        payload=b"\x65\x88\x80",
        sequence_number=2,
        timestamp_90khz=0,
        marker=True,
        dd=DependencyDescriptor(False, True, True, 0),
        codec="h264",
        received_at=t0,
        generation=2,
    )
    assert f0 is not None
    assert f0.key_frame is True
    assert f0.frame_number == 0
    assert f0.generation == 2
    assert f0.payload == b"\x00\x00\x00\x01\x67\x42\x00\x1f\x00\x00\x00\x01\x65\x88\x80"

    h265 = RtpVideoAssembler()
    assert (
        h265.push(
            payload=bytes([(49 << 1), 0x01, 0x80 | 19, 0xAA]),
            sequence_number=10,
            timestamp_90khz=3000,
            marker=False,
            dd=DependencyDescriptor(True, False, True, 7),
            codec="h265",
            received_at=t0,
            generation=1,
        )
        is None
    )
    f1 = h265.push(
        payload=bytes([(49 << 1), 0x01, 0x40 | 19, 0xBB]),
        sequence_number=11,
        timestamp_90khz=3000,
        marker=True,
        dd=DependencyDescriptor(False, True, True, 7),
        codec="h265",
        received_at=t0,
        generation=1,
    )
    assert f1 is not None
    assert f1.key_frame is True
    assert f1.frame_number == 7
    assert f1.payload == bytes([0, 0, 0, 1, 19 << 1, 0x01, 0xAA, 0xBB])


def test_atomic_event_publisher_chunks_once_and_retries_the_durable_commit() -> None:
    async def scenario() -> None:
        requests: list[pb.Request] = []
        messages: list[pb.Message] = []
        committed = False
        commit_attempts = 0

        async def request(value: pb.Request) -> pb.Response:
            nonlocal commit_attempts, committed
            copy = pb.Request()
            copy.CopyFrom(value)
            requests.append(copy)
            action = value.event_publication_command.WhichOneof("action")
            if action == "start":
                status = (
                    pb.EVENT_PUBLICATION_STATUS_COMMITTED
                    if committed
                    else pb.EVENT_PUBLICATION_STATUS_ACCEPTING_ATTACHMENTS
                )
            else:
                assert action == "commit"
                commit_attempts += 1
                if commit_attempts == 1:
                    raise TimeoutError("commit response was lost")
                if commit_attempts == 2:
                    detail = pb.EventPublicationError(
                        publication_id="publication-1",
                        event_id="event-1",
                        code=pb.EVENT_PUBLICATION_ERROR_CODE_STORAGE_UNAVAILABLE,
                    )
                    raise RequestRejectedError(
                        3,
                        pb.Error(
                            message="event publication could not be stored",
                            details=[
                                any_pb2.Any(
                                    type_url=(
                                        "type.googleapis.com/keeppeek.webrtc.v1."
                                        "EventPublicationError"
                                    ),
                                    value=detail.SerializeToString(),
                                )
                            ],
                        ),
                    )
                committed = True
                status = pb.EVENT_PUBLICATION_STATUS_COMMITTED
            command = value.event_publication_command
            publication_id = (
                command.start.publication_id if action == "start" else command.commit.publication_id
            )
            return pb.Response(
                ok=pb.Ok(
                    event_publication_state=pb.EventPublicationState(
                        publication_id=publication_id,
                        status=status,
                        event_id="event-1",
                        revision=1,
                        attachment_channel=pb.DATA_CHANNEL_KIND_RELIABLE_DATA,
                        max_attachment_bytes=256 * 1024,
                        max_event_attachment_bytes=256 * 1024,
                    )
                )
            )

        def send(value: pb.Message) -> None:
            copy = pb.Message()
            copy.CopyFrom(value)
            messages.append(copy)

        timestamp = datetime(2026, 9, 2, 12, 0, tzinfo=UTC)
        protobuf_timestamp = timestamp_pb2.Timestamp()
        protobuf_timestamp.FromDatetime(timestamp)
        event = pb.Event(
            event_id="event-1",
            revision=1,
            source_id="camera-1",
            media_kind=pb.MEDIA_KIND_VIDEO,
            origin=pb.EVENT_ORIGIN_KEEPPEEK,
            event_type="person",
            start_time=protobuf_timestamp,
            source_session_id="camera-1:0",
        )
        attachment = EventAttachment(
            attachment_id="evidence-1",
            attachment_type="snapshot",
            content_type="image/jpeg",
            timestamp=timestamp,
            payload=b"j" * (64 * 1024 + 1),
        )
        publisher = AtomicEventPublisher(request, send)

        await publisher.publish(event, attachment)
        await publisher.publish(event, attachment)

        assert [request.event_publication_command.WhichOneof("action") for request in requests] == [
            "start",
            "commit",
            "commit",
            "commit",
            "start",
        ]
        assert requests[1].event_publication_command.commit.wait_timeout.seconds == 5
        assert len(messages) == 2
        assert all(message.ByteSize() <= 64 * 1024 for message in messages)
        chunks = [message.event.attachment for message in messages]
        assert [chunk.chunk_index for chunk in chunks] == [0, 1]
        assert all(chunk.chunk_count == 2 for chunk in chunks)
        assert b"".join(chunk.payload for chunk in chunks) == attachment.payload
        start = requests[0].event_publication_command.start
        assert len(start.publication_id) == 64
        assert start.event.attachments[0].attachment_id == attachment.attachment_id
        assert start.event.attachments[0].byte_len == len(attachment.payload)
        assert start.event.attachments[0].timestamp.ToDatetime(tzinfo=UTC) == timestamp
        assert start.event.image_availability == pb.EVENT_IMAGE_AVAILABILITY_AVAILABLE
        assert chunks[0].publication_id == start.publication_id
        assert chunks[0].timestamp.ToDatetime(tzinfo=UTC) == timestamp

    asyncio.run(scenario())


def test_live_event_assembler_accepts_attachment_before_notification() -> None:
    async def scenario() -> None:
        assembler = LiveEventAssembler("events-1")
        assembler.receive_chunk(
            pb.EventAttachmentChunk(
                subscription_id="events-1",
                event_id="event-1",
                revision=2,
                attachment_id="evidence-1",
                attachment_type="snapshot",
                content_type="image/jpeg",
                sequence=1,
                chunk_index=1,
                chunk_count=2,
                payload=b"peg",
            )
        )
        assembler.receive_chunk(
            pb.EventAttachmentChunk(
                subscription_id="events-1",
                event_id="event-1",
                revision=2,
                attachment_id="evidence-1",
                attachment_type="snapshot",
                content_type="image/jpeg",
                sequence=1,
                chunk_index=0,
                chunk_count=2,
                payload=b"j",
            )
        )
        assembler.receive_event(
            pb.Event(
                subscription_id="events-1",
                event_id="event-1",
                revision=2,
                attachments=[
                    pb.EventAttachmentDescriptor(
                        attachment_id="evidence-1",
                        attachment_type="snapshot",
                        content_type="image/jpeg",
                        byte_len=4,
                    )
                ],
                canonical_attachment_id="evidence-1",
                image_availability=pb.EVENT_IMAGE_AVAILABILITY_AVAILABLE,
            )
        )

        delivered = await assembler.wait(0.1)

        assert delivered.event.event_id == "event-1"
        assert delivered.event.revision == 2
        assert delivered.attachment == b"jpeg"

    asyncio.run(scenario())


def test_live_event_assembler_rejects_descriptor_length_mismatch() -> None:
    async def scenario() -> None:
        assembler = LiveEventAssembler("events-1")
        assembler.receive_event(
            pb.Event(
                subscription_id="events-1",
                event_id="event-1",
                revision=1,
                attachments=[
                    pb.EventAttachmentDescriptor(
                        attachment_id="evidence-1",
                        attachment_type="snapshot",
                        content_type="image/jpeg",
                        byte_len=5,
                    )
                ],
                canonical_attachment_id="evidence-1",
            )
        )
        assembler.receive_chunk(
            pb.EventAttachmentChunk(
                subscription_id="events-1",
                event_id="event-1",
                revision=1,
                attachment_id="evidence-1",
                attachment_type="snapshot",
                content_type="image/jpeg",
                sequence=1,
                chunk_index=0,
                chunk_count=1,
                payload=b"jpeg",
            )
        )

        with pytest.raises(ProtocolError, match="descriptor length"):
            await assembler.wait(0.1)

    asyncio.run(scenario())


def test_client_resets_live_event_assembler_after_delivery() -> None:
    async def scenario() -> None:
        client = KeepPeekClient("http://127.0.0.1:3000", "", "camera-1", "sub", 1, lambda *_: None)
        first = LiveEventAssembler("events-1")
        delivered = pb.Event(event_id="event-1", revision=1)
        first._future.set_result(LiveEventDelivery(delivered, b"jpeg"))
        client._live_events = first

        result = await client.wait_for_live_event(0.1)

        assert result.event == delivered
        replacement = client._live_events
        assert replacement is not first
        assert replacement is not None
        assert replacement.subscription_id == "events-1"
        await client.close()

    asyncio.run(scenario())


def test_noop_decode_jitter_buffer_supports_aiortc_1_15_and_1_16_signatures() -> None:
    class _Stub115:
        def add(self, packet: object) -> tuple[bool, object]:
            return True, packet

    class _Stub116:
        def __init__(self) -> None:
            self.seen_retransmitted: bool | None = None

        def add(self, packet: object, retransmitted: bool = False) -> tuple[bool, list[object]]:
            self.seen_retransmitted = retransmitted
            return False, [packet]

        def remove(self) -> str:
            return "delegated"

    jb115 = _NoopDecodeJitterBuffer(_Stub115())
    assert jb115.add(object()) == (True, None)

    stub116 = _Stub116()
    jb116 = _NoopDecodeJitterBuffer(stub116)
    assert jb116.add(object(), retransmitted=True) == (False, [])
    assert stub116.seen_retransmitted is True
    assert jb116.remove() == "delegated"


def test_rtp_video_assembler_ignores_late_packets_and_discards_truncated_fua() -> None:
    t0 = datetime(2026, 9, 2, 12, 0, tzinfo=UTC)
    assembler = RtpVideoAssembler()

    assert (
        assembler.push(
            payload=b"\x67\x42\x00\x1f",
            sequence_number=10,
            timestamp_90khz=9000,
            marker=False,
            dd=DependencyDescriptor(True, False, True, 1),
            codec="h264",
            received_at=t0,
            generation=1,
        )
        is None
    )
    # Late/duplicate packet behind _last_seq=10 must not discard or rewind _last_seq.
    assert (
        assembler.push(
            payload=b"\x65\x88",
            sequence_number=9,
            timestamp_90khz=6000,
            marker=True,
            dd=DependencyDescriptor(False, True, False, 0),
            codec="h264",
            received_at=t0,
            generation=1,
        )
        is None
    )
    completed = assembler.push(
        payload=b"\x65\x88\x80",
        sequence_number=11,
        timestamp_90khz=9000,
        marker=True,
        dd=DependencyDescriptor(False, True, True, 1),
        codec="h264",
        received_at=t0,
        generation=1,
    )
    assert completed is not None
    assert completed.frame_number == 1

    # Start keyframe with SPS, then start an FU-A IDR fragment that never ends before end_of_frame.
    assert (
        assembler.push(
            payload=b"\x67\x42\x00\x1f",
            sequence_number=12,
            timestamp_90khz=12000,
            marker=False,
            dd=DependencyDescriptor(True, False, True, 2),
            codec="h264",
            received_at=t0,
            generation=1,
        )
        is None
    )
    assert (
        assembler.push(
            payload=bytes([0x60 | 28, 0x80 | 5, 0xAA]),
            sequence_number=13,
            timestamp_90khz=12000,
            marker=True,
            dd=DependencyDescriptor(False, True, True, 2),
            codec="h264",
            received_at=t0,
            generation=1,
        )
        is None
    )
    assert assembler.discarded > 0


def test_install_rtp_receiver_observes_rebound_codec_and_rtx_maps() -> None:
    async def scenario() -> None:
        delivered: list[EncodedFrame] = []
        client = KeepPeekClient(
            base_url="http://127.0.0.1:8080",
            source_id="127.0.0.1",
            stream="sub",
            access_key="test-access-key",
            frame_handler=delivered.append,
            generation=1,
        )
        try:
            receiver = cast(Any, client._video_transceiver.receiver)
            # Simulate aiortc < receive(): empty dicts before negotiation finishes.
            receiver._RTCRtpReceiver__codecs = {}
            receiver._RTCRtpReceiver__rtx_ssrc = {}

            async def noop_handle(_packet: RtpPacket, _arrival_time_ms: int) -> None:
                return

            receiver._handle_rtp_packet = noop_handle
            client._active_variant_id = "sub"
            client._install_rtp_receiver(client._video_transceiver.mid, "h264")

            # Simulate aiortc 1.17+ RTCRtpReceiver.receive() replacing __codecs and __rtx_ssrc.
            h264_codec = RTCRtpCodecParameters(
                mimeType="video/H264", clockRate=90000, payloadType=101
            )
            rtx_codec = RTCRtpCodecParameters(
                mimeType="video/rtx",
                clockRate=90000,
                payloadType=102,
                parameters={"apt": 101},
            )
            receiver._RTCRtpReceiver__codecs = {101: h264_codec, 102: rtx_codec}
            receiver._RTCRtpReceiver__rtx_ssrc = {2222: 1111}

            direct = RtpPacket(
                payload_type=101,
                sequence_number=1,
                timestamp=90000,
                ssrc=1111,
                marker=1,
                payload=b"\x65" + b"\x01" * 16,
            )
            direct.extensions = HeaderExtensions()
            cast(Any, direct.extensions).dependency_descriptor = DependencyDescriptor(
                start_of_frame=True,
                end_of_frame=True,
                is_keyframe=True,
                frame_number=0,
            )
            await receiver._handle_rtp_packet(direct, 100)

            retransmitted = RtpPacket(
                payload_type=102,
                sequence_number=50,
                timestamp=180000,
                ssrc=2222,
                marker=1,
                payload=struct.pack("!H", 2) + b"\x41" + b"\x02" * 16,
            )
            retransmitted.extensions = HeaderExtensions()
            cast(Any, retransmitted.extensions).dependency_descriptor = DependencyDescriptor(
                start_of_frame=True,
                end_of_frame=True,
                is_keyframe=False,
                frame_number=1,
            )
            await receiver._handle_rtp_packet(retransmitted, 200)

            assert len(delivered) == 2
            assert delivered[0].key_frame is True
            assert delivered[0].frame_number == 0
            assert delivered[1].key_frame is False
            assert delivered[1].frame_number == 1
        finally:
            await client.close()

    asyncio.run(scenario())


def test_exact_stream_waits_for_matching_active_variant_and_keyframe() -> None:
    async def scenario() -> None:
        delivered: list[EncodedFrame] = []
        client = KeepPeekClient(
            base_url="http://127.0.0.1:8080",
            source_id="127.0.0.1",
            stream="main",
            access_key="test-access-key",
            frame_handler=delivered.append,
            generation=1,
        )
        try:
            receiver = cast(Any, client._video_transceiver.receiver)

            async def noop_handle(_packet: RtpPacket, _arrival_time_ms: int) -> None:
                return

            receiver._handle_rtp_packet = noop_handle
            h264_codec = RTCRtpCodecParameters(
                mimeType="video/H264", clockRate=90000, payloadType=101
            )
            receiver._RTCRtpReceiver__codecs = {101: h264_codec}
            receiver._RTCRtpReceiver__rtx_ssrc = {}
            client._active_variant_id = "sub"
            client._awaiting_variant_keyframe = True
            client._install_rtp_receiver(client._video_transceiver.mid, "h264")

            def make_pkt(seq: int, ts: int, nalu: bytes, is_key: bool, fn: int) -> RtpPacket:
                pkt = RtpPacket(
                    payload_type=101,
                    sequence_number=seq,
                    timestamp=ts,
                    ssrc=1111,
                    marker=1,
                    payload=nalu + b"\x01" * 16,
                )
                pkt.extensions = HeaderExtensions()
                cast(Any, pkt.extensions).dependency_descriptor = DependencyDescriptor(
                    start_of_frame=True,
                    end_of_frame=True,
                    is_keyframe=is_key,
                    frame_number=fn,
                )
                return pkt

            # Drop startup frames while active_variant_id is "sub".
            await receiver._handle_rtp_packet(make_pkt(1, 90000, b"\x65", True, 0), 100)
            assert delivered == []

            # Server promotes subscription to "main".
            envelope = pb.ControlEnvelope(
                notification=pb.Notification(
                    subscription_stream_state=pb.SubscriptionStreamState(
                        subscription_id="object-detector-input",
                        active_variant_id="main",
                    )
                )
            )
            client._on_control_message(envelope.SerializeToString())
            assert client._active_variant_id == "main"

            # Drop trailing P-frames until the promoted variant sends a keyframe.
            await receiver._handle_rtp_packet(make_pkt(2, 93000, b"\x41", False, 1), 133)
            assert delivered == []

            # Deliver the first keyframe on "main".
            await receiver._handle_rtp_packet(make_pkt(3, 96000, b"\x65", True, 2), 166)
            assert len(delivered) == 1
            assert delivered[0].key_frame is True
            assert delivered[0].frame_number == 2
        finally:
            await client.close()

    asyncio.run(scenario())


def test_register_aiortc_video_extensions_includes_h264_profiles_and_h265() -> None:
    register_aiortc_video_extensions()
    register_aiortc_video_extensions()
    video_codecs = aiortc_codecs.CODECS["video"]
    payload_types = [codec.payloadType for codec in video_codecs]
    assert len(payload_types) == len(set(payload_types))
    assert any(codec.mimeType.casefold() == "video/h265" for codec in video_codecs)
    h264_profiles = {
        str(codec.parameters.get("profile-level-id", ""))[:4].casefold()
        for codec in video_codecs
        if codec.mimeType.casefold() == "video/h264"
    }
    assert {"4200", "42e0", "6400", "640c", "4d00"}.issubset(h264_profiles)
    assert any(ext.uri == DD_EXTENSION_URI for ext in aiortc_codecs.HEADER_EXTENSIONS["video"])


def _install_control_wire_stub(
    client: KeepPeekClient,
    respond: Callable[[pb.Request], pb.Response],
) -> list[pb.Request]:
    sent: list[pb.Request] = []

    class _StubControlChannel:
        readyState = "open"

        def send(self, payload: bytes) -> None:
            envelope = pb.ControlEnvelope()
            envelope.ParseFromString(payload)
            assert envelope.WhichOneof("message") == "request"
            request_copy = pb.Request()
            request_copy.CopyFrom(envelope.request)
            sent.append(request_copy)
            response = respond(request_copy)
            response.request_id = request_copy.request_id
            reply = pb.ControlEnvelope(response=response)
            client._on_control_message(reply.SerializeToString())

    cast(Any, client)._control = _StubControlChannel()
    return sent


def test_ptz_wire_methods_frame_commands_and_parse_presets() -> None:
    async def scenario() -> None:
        client = KeepPeekClient(
            "http://127.0.0.1:8081", "", "front-door", "sub", 1, lambda *_: None
        )
        try:

            def respond(request: pb.Request) -> pb.Response:
                ptz = request.camera_control_command.ptz
                presets = (
                    [
                        pb.PtzPreset(preset_id=1, name="Driveway"),
                        pb.PtzPreset(preset_id=2, name="Porch"),
                    ]
                    if ptz.WhichOneof("action") == "list_presets"
                    else []
                )
                return pb.Response(
                    ok=pb.Ok(ptz_result=pb.PtzResult(source_id=ptz.source_id, presets=presets))
                )

            sent = _install_control_wire_stub(client, respond)

            await client.ptz_continuous("front-door", 2.5, -1.8, 0.0)
            await client.ptz_stop("front-door")
            presets = await client.ptz_list_presets("front-door")
            await client.ptz_goto_preset("front-door", 2)

            assert len(sent) == 4
            assert all(req.WhichOneof("command") == "camera_control_command" for req in sent)
            assert all(req.camera_control_command.WhichOneof("action") == "ptz" for req in sent)

            continuous_cmd = sent[0].camera_control_command.ptz
            assert continuous_cmd.source_id == "front-door"
            assert continuous_cmd.WhichOneof("action") == "continuous"
            assert continuous_cmd.continuous.pan == pytest.approx(1.0)
            assert continuous_cmd.continuous.tilt == pytest.approx(-1.0)
            assert continuous_cmd.continuous.zoom == pytest.approx(0.0)

            stop_cmd = sent[1].camera_control_command.ptz
            assert stop_cmd.source_id == "front-door"
            assert stop_cmd.WhichOneof("action") == "stop"

            list_cmd = sent[2].camera_control_command.ptz
            assert list_cmd.source_id == "front-door"
            assert list_cmd.WhichOneof("action") == "list_presets"
            assert presets == [
                PtzPresetInfo(preset_id=1, name="Driveway"),
                PtzPresetInfo(preset_id=2, name="Porch"),
            ]

            goto_cmd = sent[3].camera_control_command.ptz
            assert goto_cmd.source_id == "front-door"
            assert goto_cmd.WhichOneof("action") == "goto_preset"
            assert goto_cmd.goto_preset.preset_id == 2
        finally:
            await client.close()

    asyncio.run(scenario())


def test_ptz_wire_methods_validate_arguments_and_response_identity() -> None:
    async def scenario() -> None:
        client = KeepPeekClient(
            "http://127.0.0.1:8081", "", "front-door", "sub", 1, lambda *_: None
        )
        try:
            with pytest.raises(ValueError, match="finite"):
                await client.ptz_continuous("front-door", math.nan, 0.0)
            with pytest.raises(ValueError, match="finite"):
                await client.ptz_continuous("front-door", 0.0, math.inf)
            with pytest.raises(ValueError, match="nonzero axis"):
                await client.ptz_continuous("front-door", 0.0, 0.0, 0.0)
            with pytest.raises(ValueError, match="source ID"):
                await client.ptz_stop("")
            with pytest.raises(ValueError, match="preset ID"):
                await client.ptz_goto_preset("front-door", 0)
            with pytest.raises(ValueError, match="preset ID"):
                await client.ptz_goto_preset("front-door", cast(int, True))

            _install_control_wire_stub(
                client,
                lambda _req: pb.Response(ok=pb.Ok(ptz_result=pb.PtzResult(source_id="other-cam"))),
            )
            with pytest.raises(ProtocolError, match="source ID mismatch"):
                await client.ptz_stop("front-door")

            _install_control_wire_stub(client, lambda _req: pb.Response(ok=pb.Ok()))
            with pytest.raises(ProtocolError, match="omitted its result"):
                await client.ptz_stop("front-door")
        finally:
            await client.close()

    asyncio.run(scenario())


def test_ptz_capability_reads_initial_capabilities_and_camera_updates() -> None:
    async def scenario() -> None:
        client = KeepPeekClient(
            "http://127.0.0.1:8081", "", "front-door", "sub", 1, lambda *_: None
        )
        try:
            assert client.ptz_capability() == PtzCapabilities()

            initial = pb.ControlEnvelope(
                notification=pb.Notification(
                    initial_capabilities=pb.ServerCapabilities(
                        cameras=[
                            pb.CameraInfo(
                                source_id="front-door",
                                ptz=pb.PtzCapability(
                                    supported=True,
                                    continuous=True,
                                    presets=True,
                                    zoom=False,
                                ),
                            ),
                            pb.CameraInfo(source_id="porch"),
                        ]
                    )
                )
            )
            client._on_control_message(initial.SerializeToString())

            assert client.ptz_capability() == PtzCapabilities(
                supported=True,
                continuous=True,
                relative=False,
                presets=True,
                zoom=False,
            )
            assert client.ptz_capability("porch") == PtzCapabilities()

            update = pb.ControlEnvelope(
                notification=pb.Notification(
                    camera_updated=pb.CameraUpdated(
                        source_id="front-door",
                        camera=pb.CameraInfo(
                            source_id="front-door",
                            ptz=pb.PtzCapability(supported=True, continuous=False, presets=True),
                        ),
                    )
                )
            )
            client._on_control_message(update.SerializeToString())

            assert client.ptz_capability("front-door") == PtzCapabilities(
                supported=True,
                continuous=False,
                relative=False,
                presets=True,
                zoom=False,
            )
        finally:
            await client.close()

    asyncio.run(scenario())


def _avcc(sps: bytes) -> bytes:
    return bytes([1, 0x64, 0x00, 0x33, 0xFF, 0xE1]) + struct.pack("!H", len(sps)) + sps


def _hvcc(sps: bytes, vps: bytes | None = None) -> bytes:
    arrays = []
    if vps is not None:
        arrays.append(bytes([0xA0]) + struct.pack("!HH", 1, len(vps)) + vps)
    arrays.append(bytes([0xA1]) + struct.pack("!HH", 1, len(sps)) + sps)
    return bytes(22) + bytes([len(arrays)]) + b"".join(arrays)


def test_extract_sps_helpers_parse_avcc_hvcc_and_annexb() -> None:
    h264_sps = bytes([0x67, 0x64, 0x00, 0x33, 0xAC])
    assert extract_sps_from_decoder_config("h264", _avcc(h264_sps + b"\x00\x00")) == h264_sps
    assert extract_sps_from_decoder_config("h264", b"\x01\x00") is None
    assert extract_sps_from_decoder_config("h264", bytes([0, 0, 0, 0, 0, 0xE1, 0, 1, 0x67])) is None
    assert extract_sps_from_decoder_config("h264", _avcc(b"\x68\xee")) is None
    assert (
        extract_sps_from_annexb(
            "h264", b"\x00\x00\x00\x01" + h264_sps + b"\x00\x00\x00\x01\x65\xaa"
        )
        == h264_sps
    )
    assert extract_sps_from_annexb("h264", b"\x00\x00\x00\x01\x65\xaa") is None

    h265_vps = bytes([0x40, 0x01, 0x0C, 0x01])
    h265_sps = bytes([0x42, 0x01, 0x01, 0x60])
    assert extract_sps_from_decoder_config("h265", _hvcc(h265_sps + b"\x00")) == h265_sps
    assert extract_sps_from_decoder_config("h265", _hvcc(h265_sps, vps=h265_vps)) == h265_sps
    assert extract_sps_from_decoder_config("h265", b"\x00" * 10) is None
    assert extract_sps_from_decoder_config("h265", _hvcc(b"\x44\x01\xc0")) is None
    assert (
        extract_sps_from_annexb(
            "h265", b"\x00\x00\x00\x01" + h265_sps + b"\x00\x00\x00\x01\x26\x01"
        )
        == h265_sps
    )


def test_exact_stream_drops_stale_sub_keyframe_arriving_after_control_promotion() -> None:
    async def scenario() -> None:
        delivered: list[EncodedFrame] = []
        client = KeepPeekClient(
            base_url="http://127.0.0.1:8080",
            source_id="127.0.0.1",
            stream="main",
            access_key="test-access-key",
            frame_handler=delivered.append,
            generation=1,
        )
        try:
            sub_sps = bytes([0x67, 0x42, 0xE0, 0x1E, 0x11])
            main_sps = bytes([0x67, 0x64, 0x00, 0x33, 0x99])
            source = pb.SourceSession(
                source_id="127.0.0.1",
                source_session_id="sess-1",
                video=pb.MediaStreamCapability(
                    variants=[
                        pb.MediaVariantCapability(
                            variant_id="main",
                            codec=pb.CodecDescriptor(name="h264"),
                            format=pb.MediaDataFormat(
                                video=pb.VideoDataFormat(
                                    width=3840, height=2160, decoder_config=_avcc(main_sps)
                                )
                            ),
                        ),
                        pb.MediaVariantCapability(
                            variant_id="sub",
                            codec=pb.CodecDescriptor(name="h264"),
                            format=pb.MediaDataFormat(
                                video=pb.VideoDataFormat(
                                    width=640, height=360, decoder_config=_avcc(sub_sps)
                                )
                            ),
                        ),
                    ]
                ),
            )
            client._configure_exact_variant_filter(source, "main")

            receiver = cast(Any, client._video_transceiver.receiver)

            async def noop_handle(_packet: RtpPacket, _arrival_time_ms: int) -> None:
                return

            receiver._handle_rtp_packet = noop_handle
            h264_codec = RTCRtpCodecParameters(
                mimeType="video/H264", clockRate=90000, payloadType=101
            )
            receiver._RTCRtpReceiver__codecs = {101: h264_codec}
            receiver._RTCRtpReceiver__rtx_ssrc = {}
            client._install_rtp_receiver(client._video_transceiver.mid, "h264")

            def make_pkt(seq: int, ts: int, nalu: bytes, is_key: bool, fn: int) -> RtpPacket:
                pkt = RtpPacket(
                    payload_type=101,
                    sequence_number=seq,
                    timestamp=ts,
                    ssrc=1111,
                    marker=1,
                    payload=nalu,
                )
                pkt.extensions = HeaderExtensions()
                cast(Any, pkt.extensions).dependency_descriptor = DependencyDescriptor(
                    start_of_frame=True,
                    end_of_frame=True,
                    is_keyframe=is_key,
                    frame_number=fn,
                )
                return pkt

            def stap_a(*nals: bytes) -> bytes:
                out = bytearray([24])
                for nal in nals:
                    out.extend(struct.pack("!H", len(nal)))
                    out.extend(nal)
                return bytes(out)

            # Control channel promotes to "main" before an in-flight sub keyframe arrives on RTP.
            envelope = pb.ControlEnvelope(
                notification=pb.Notification(
                    subscription_stream_state=pb.SubscriptionStreamState(
                        subscription_id="object-detector-input",
                        active_variant_id="main",
                    )
                )
            )
            client._on_control_message(envelope.SerializeToString())
            assert client._active_variant_id == "main"
            assert client._awaiting_variant_keyframe is True

            # Stale sub keyframe (matching sub SPS) is dropped and resets assembler state.
            await receiver._handle_rtp_packet(
                make_pkt(1, 90000, stap_a(sub_sps, b"\x65" + b"\x01" * 16), True, 0), 100
            )
            assert delivered == []
            assert client._awaiting_variant_keyframe is True

            # Main keyframe (matching main SPS) is delivered, followed by its P-frame.
            await receiver._handle_rtp_packet(
                make_pkt(2, 93000, stap_a(main_sps, b"\x65" + b"\x02" * 16), True, 1), 133
            )
            await receiver._handle_rtp_packet(
                make_pkt(3, 96000, b"\x41" + b"\x03" * 16, False, 2), 166
            )
            assert len(delivered) == 2
            assert delivered[0].key_frame is True
            assert delivered[0].frame_number == 1
            assert delivered[1].key_frame is False
            assert delivered[1].frame_number == 2
        finally:
            await client.close()

    asyncio.run(scenario())


def test_subscribe_preserves_early_exact_variant_keyframe_delivery() -> None:
    async def scenario() -> None:
        delivered: list[EncodedFrame] = []
        client = KeepPeekClient(
            base_url="http://127.0.0.1:8080",
            source_id="127.0.0.1",
            stream="main",
            access_key="test-access-key",
            frame_handler=delivered.append,
            generation=1,
        )
        try:
            main_sps = bytes([0x67, 0x64, 0x00, 0x33, 0x99])
            source = pb.SourceSession(
                source_id="127.0.0.1",
                source_session_id="sess-1",
                video=pb.MediaStreamCapability(
                    variants=[
                        pb.MediaVariantCapability(
                            variant_id="main",
                            codec=pb.CodecDescriptor(name="h264"),
                            format=pb.MediaDataFormat(
                                video=pb.VideoDataFormat(
                                    width=3840, height=2160, decoder_config=_avcc(main_sps)
                                )
                            ),
                        ),
                    ]
                ),
            )
            keyframe = EncodedFrame(
                codec="h264",
                timestamp=datetime.now(UTC),
                payload=b"\x00\x00\x00\x01" + main_sps + b"\x00\x00\x00\x01\x65\xaa",
                key_frame=True,
                generation=1,
                frame_number=1,
            )
            pframe = EncodedFrame(
                codec="h264",
                timestamp=datetime.now(UTC),
                payload=b"\x00\x00\x00\x01\x41\xbb",
                key_frame=False,
                generation=1,
                frame_number=2,
            )

            async def fake_request(_request: pb.Request) -> pb.Response:
                # Server promotes to "main" and sends the keyframe before _subscribe resumes.
                envelope = pb.ControlEnvelope(
                    notification=pb.Notification(
                        subscription_stream_state=pb.SubscriptionStreamState(
                            subscription_id="object-detector-input",
                            active_variant_id="main",
                        )
                    )
                )
                client._on_control_message(envelope.SerializeToString())
                client._handle_assembled_frame(keyframe)
                return pb.Response(
                    ok=pb.Ok(
                        subscription_result=pb.SubscriptionResult(
                            subscription_id="object-detector-input",
                            selected_variant_id="main",
                            rtp=pb.RtpDelivery(mid="0"),
                        )
                    )
                )

            cast(Any, client)._request = fake_request
            await client._subscribe(source)
            assert client._active_variant_id == "main"
            assert client._awaiting_variant_keyframe is False

            client._handle_assembled_frame(pframe)
            assert [frame.frame_number for frame in delivered] == [1, 2]
        finally:
            await client.close()

    asyncio.run(scenario())
