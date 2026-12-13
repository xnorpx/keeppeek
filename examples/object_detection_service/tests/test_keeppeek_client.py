# SPDX-License-Identifier: AGPL-3.0-only

import asyncio
import gzip
import struct
from datetime import UTC, datetime

import pytest
from aiortc.rtcrtpparameters import RTCRtpHeaderExtensionParameters, RTCRtpParameters
from aiortc.rtp import HeaderExtensions, HeaderExtensionsMap, RtpPacket, unwrap_rtx
from google.protobuf import any_pb2, timestamp_pb2

from generated import webrtc_pb2 as pb
from keeppeek_client import (
    AtomicEventPublisher,
    EventAttachment,
    KeepPeekClient,
    LiveEventAssembler,
    LiveEventDelivery,
    ProtocolError,
    RequestRejectedError,
    _NoopDecodeJitterBuffer,
    decode_session_body,
    read_stream_limited,
)
from rtp_video import (
    DD_EXTENSION_ID,
    DD_EXTENSION_URI,
    DependencyDescriptor,
    RtpVideoAssembler,
    register_aiortc_video_extensions,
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
