# SPDX-License-Identifier: AGPL-3.0-only

import asyncio
import json
import socket
import subprocess
from collections.abc import Awaitable, Callable
from datetime import UTC, datetime, timedelta
from pathlib import Path

import aiohttp
import aiohttp.web as web
import pytest

from cpai_blue_onyx_adapter import (
    MAX_DETECTOR_RESPONSE_BYTES,
    MAX_PREDICTIONS_PER_RESPONSE,
    AdapterPipeline,
    FfmpegJpegTranscoder,
    JpegStreamParser,
    SampledJpeg,
    VisionApiClient,
    VisionResult,
    normalize_vision_label,
    parse_args,
    parse_jpeg_dimensions,
    parse_vision_response,
    resolve_detector_endpoint,
)
from detection_pipeline import CodecName, DecodeError, EncodedFrame, ServiceError, verify_ffmpeg
from generated import webrtc_pb2 as pb

REPOSITORY_ROOT = Path(__file__).resolve().parents[3]
FIXTURE_DIRECTORY = REPOSITORY_ROOT / "crates" / "test-camera" / "testdata"


def extract_annex_b(ffmpeg: Path, codec: CodecName, fixture_name: str) -> bytes:
    bsf = "h264_mp4toannexb" if codec == "h264" else "hevc_mp4toannexb"
    output_format = "h264" if codec == "h264" else "hevc"
    completed = subprocess.run(
        [
            str(ffmpeg),
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            str(FIXTURE_DIRECTORY / fixture_name),
            "-c:v",
            "copy",
            "-bsf:v",
            bsf,
            "-f",
            output_format,
            "pipe:1",
        ],
        check=True,
        capture_output=True,
        timeout=30,
    )
    return completed.stdout


def sample_jpeg(width: int = 640, height: int = 360) -> bytes:
    sof0 = bytes([0xFF, 0xC0, 0x00, 0x0B, 0x08])
    sof0 += height.to_bytes(2, "big") + width.to_bytes(2, "big") + bytes([0x01, 0x01, 0x11, 0x00])
    sos = bytes([0xFF, 0xDA, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3F, 0x00])
    entropy_with_stuffing = b"\x12\xff\x00\x34\xff\xd0\x56"
    return b"\xff\xd8" + sof0 + sos + entropy_with_stuffing + b"\xff\xd9"


def test_resolve_detector_endpoint_handles_cpai_blue_onyx_and_custom_models() -> None:
    assert (
        resolve_detector_endpoint("http://127.0.0.1:32168")
        == "http://127.0.0.1:32168/v1/vision/detection"
    )
    assert (
        resolve_detector_endpoint("http://192.168.1.50:32168/")
        == "http://192.168.1.50:32168/v1/vision/detection"
    )
    assert (
        resolve_detector_endpoint("http://192.168.1.50:32168/detect")
        == "http://192.168.1.50:32168/detect"
    )
    assert (
        resolve_detector_endpoint("http://127.0.0.1:32168", "ipcam-general")
        == "http://127.0.0.1:32168/v1/vision/custom/ipcam-general"
    )


@pytest.mark.parametrize(
    ("detector_url", "custom_model"),
    [
        ("ftp://127.0.0.1:32168", None),
        ("http://user:pass@127.0.0.1:32168", None),
        ("http://127.0.0.1:32168?token=abc", None),
        ("http://127.0.0.1:32168#frag", None),
        ("http://127.0.0.1:32168/v1/vision/detection", "ipcam-general"),
        ("http://127.0.0.1:32168", "."),
        ("http://127.0.0.1:32168", "../escape"),
        ("http://127.0.0.1:32168", "bad/model"),
        ("http://127.0.0.1:32168", "a" * 129),
    ],
)
def test_resolve_detector_endpoint_rejects_unsafe_inputs(
    detector_url: str, custom_model: str | None
) -> None:
    with pytest.raises(ValueError, match=r"detector URL|custom model"):
        resolve_detector_endpoint(detector_url, custom_model)


def test_parse_args_accepts_adapter_flags_and_rejects_invalid_bounds() -> None:
    parsed = parse_args(
        [
            "--url",
            "http://127.0.0.1:8081",
            "--source-id",
            "driveway",
            "--stream",
            "sub",
            "--detector-url",
            "http://192.168.1.40:32168",
            "--custom-model",
            "ipcam-combined",
            "--frame-step",
            "10",
            "--jpeg-quality",
            "5",
            "--confidence",
            "0.6",
            "--cooldown-seconds",
            "3",
            "--detector-timeout-seconds",
            "8",
        ]
    )
    assert parsed.source_id == "driveway"
    assert parsed.detector_url == "http://192.168.1.40:32168/v1/vision/custom/ipcam-combined"
    assert parsed.frame_step == 10
    assert parsed.jpeg_quality == 5
    assert parsed.confidence == 0.6

    for bad_args in [
        ["--source-id", "cam", "--frame-step", "0"],
        ["--source-id", "cam", "--frame-step", "3601"],
        ["--source-id", "cam", "--jpeg-quality", "1"],
        ["--source-id", "cam", "--jpeg-quality", "32"],
        ["--source-id", "cam", "--confidence", "1.5"],
        ["--source-id", "cam", "--cooldown-seconds", "-1"],
        ["--source-id", "cam", "--detector-timeout-seconds", "0"],
        ["--source-id", "cam", "--reconnect-delay-seconds", "0"],
    ]:
        with pytest.raises(SystemExit):
            parse_args(bad_args)


def test_jpeg_stream_parser_splits_concatenated_frames_and_enforces_bounds() -> None:
    app1_with_embedded_eoi = b"\xff\xe1\x00\x06Ex\xff\xd9"
    first = b"\xff\xd8" + app1_with_embedded_eoi + sample_jpeg(640, 360)[2:-2] + b"\xff\xff\xd9"
    second = sample_jpeg(1920, 1080)
    stream = first + second
    parser = JpegStreamParser(max_frame_bytes=4096)
    extracted: list[tuple[bytes, int, int]] = []
    for offset in range(len(stream)):
        extracted.extend(parser.feed(stream[offset : offset + 1]))

    assert extracted == [(first, 640, 360), (second, 1920, 1080)]
    assert not parser.has_buffered_bytes
    assert parse_jpeg_dimensions(first) == (640, 360)

    truncated = JpegStreamParser()
    assert truncated.feed(first[:-2]) == []
    assert truncated.has_buffered_bytes

    with pytest.raises(DecodeError, match="SOI"):
        JpegStreamParser().feed(b"\x00\x00not-a-jpeg")
    with pytest.raises(DecodeError, match="exceeded"):
        JpegStreamParser(max_frame_bytes=16).feed(first)
    with pytest.raises(DecodeError, match="SOF"):
        parse_jpeg_dimensions(b"\xff\xd8\xff\xda\x00\x02\xff\xd9")


def test_parse_vision_response_normalizes_cpai_and_blue_onyx_predictions() -> None:
    assert normalize_vision_label("person") == "person"
    assert normalize_vision_label("People") == "person"
    assert normalize_vision_label("truck") == "vehicle"
    assert normalize_vision_label("SUV") == "vehicle"
    assert normalize_vision_label("chair") is None

    body = json.dumps(
        {
            "success": True,
            "moduleName": "Blue Onyx",
            "predictions": [
                {
                    "label": "car",
                    "confidence": 0.93,
                    "x_min": 64,
                    "y_min": 36,
                    "x_max": 320,
                    "y_max": 216,
                },
                {
                    "label": "dog",
                    "confidence": 0.99,
                    "x_min": 0,
                    "y_min": 0,
                    "x_max": 100,
                    "y_max": 100,
                },
                {
                    "label": "person",
                    "confidence": 0.84,
                    "x_min": 160,
                    "y_min": 90,
                    "x_max": 480,
                    "y_max": 360,
                },
            ],
        }
    ).encode("utf-8")

    result = parse_vision_response(body, 640, 360, "fallback-model")
    assert result.model_name == "Blue Onyx"
    assert len(result.detections) == 2
    assert result.detections[0].object_class == "vehicle"
    assert result.detections[0].confidence == pytest.approx(0.93)
    assert result.detections[0].bounding_box == pytest.approx((0.1, 0.1, 0.4, 0.5))
    assert result.detections[1].object_class == "person"
    assert result.detections[1].bounding_box == pytest.approx((0.25, 0.25, 0.5, 0.75))


@pytest.mark.parametrize(
    "payload",
    [
        b"not json",
        b"[]",
        json.dumps({"success": False, "error": "model offline"}).encode(),
        json.dumps({"success": True, "predictions": "invalid"}).encode(),
        json.dumps(
            {
                "success": True,
                "predictions": [
                    {
                        "label": "person",
                        "confidence": 1.5,
                        "x_min": 0,
                        "y_min": 0,
                        "x_max": 10,
                        "y_max": 10,
                    }
                ],
            }
        ).encode(),
        json.dumps(
            {
                "success": True,
                "predictions": [
                    {
                        "label": "person",
                        "confidence": True,
                        "x_min": 0,
                        "y_min": 0,
                        "x_max": 10,
                        "y_max": 10,
                    }
                ],
            }
        ).encode(),
        json.dumps(
            {
                "success": True,
                "predictions": [{"label": "dog"}] * (MAX_PREDICTIONS_PER_RESPONSE + 1),
            }
        ).encode(),
    ],
)
def test_parse_vision_response_rejects_malformed_and_oversized_payloads(payload: bytes) -> None:
    with pytest.raises(ServiceError):
        parse_vision_response(payload, 640, 360, "vision-api")


async def _run_mock_server(
    handler: Callable[[web.Request], Awaitable[web.StreamResponse]],
    path: str = "/v1/vision/detection",
) -> tuple[web.AppRunner, str]:
    app = web.Application()
    app.router.add_post(path, handler)
    runner = web.AppRunner(app)
    await runner.setup()
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.bind(("127.0.0.1", 0))
    port = int(sock.getsockname()[1])
    site = web.SockSite(runner, sock)
    await site.start()
    return runner, f"http://127.0.0.1:{port}{path}"


def test_vision_api_client_posts_multipart_jpeg_and_checks_response_limits() -> None:
    async def scenario() -> None:
        observed: dict[str, object] = {}

        async def ok_handler(request: web.Request) -> web.Response:
            reader = await request.multipart()
            while (part := await reader.next()) is not None:
                assert isinstance(part, aiohttp.BodyPartReader)
                if part.name == "image":
                    observed["content_type"] = part.headers.get("Content-Type")
                    observed["image_bytes"] = await part.read()
                elif part.name == "min_confidence":
                    observed["min_confidence"] = await part.text()
            return web.json_response(
                {
                    "success": True,
                    "moduleName": "CodeProject.AI",
                    "predictions": [
                        {
                            "label": "person",
                            "confidence": 0.88,
                            "x_min": 64,
                            "y_min": 72,
                            "x_max": 192,
                            "y_max": 288,
                        }
                    ],
                }
            )

        runner, url = await _run_mock_server(ok_handler, "/v1/vision/custom/ipcam-general")
        client = VisionApiClient(url, 0.55, 5.0, "ipcam-general")
        jpeg_bytes = sample_jpeg(640, 360)
        try:
            result = await client.detect(SampledJpeg(datetime.now(UTC), 640, 360, jpeg_bytes, 1))
            assert observed["content_type"] == "image/jpeg"
            assert observed["image_bytes"] == jpeg_bytes
            assert observed["min_confidence"] == "0.5500"
            assert result.model_name == "CodeProject.AI"
            assert len(result.detections) == 1
            assert result.detections[0].object_class == "person"
        finally:
            await client.close()
            await runner.cleanup()

        async def oversized_handler(_request: web.Request) -> web.Response:
            return web.Response(body=b"x" * (MAX_DETECTOR_RESPONSE_BYTES + 16))

        runner2, url2 = await _run_mock_server(oversized_handler)
        client2 = VisionApiClient(url2, 0.5, 5.0, "vision-api")
        try:
            with pytest.raises(ServiceError, match="vision API response exceeds"):
                await client2.detect(SampledJpeg(datetime.now(UTC), 640, 360, jpeg_bytes, 1))
        finally:
            await client2.close()
            await runner2.cleanup()

    asyncio.run(scenario())


def test_vision_api_client_rejects_http_errors_redirects_and_timeouts() -> None:
    async def scenario() -> None:
        jpeg_bytes = sample_jpeg(640, 360)

        async def error_handler(_request: web.Request) -> web.Response:
            return web.Response(status=500, text="internal error")

        async def redirect_handler(_request: web.Request) -> web.Response:
            return web.Response(status=307, headers={"Location": "http://127.0.0.1:9/other"})

        async def slow_handler(_request: web.Request) -> web.Response:
            await asyncio.sleep(0.5)
            return web.json_response({"success": True, "predictions": []})

        for handler, timeout_s, pattern in (
            (error_handler, 5.0, "HTTP 500"),
            (redirect_handler, 5.0, "HTTP 307"),
            (slow_handler, 0.1, "timed out"),
        ):
            runner, url = await _run_mock_server(handler)
            client = VisionApiClient(url, 0.5, timeout_s, "vision-api")
            try:
                with pytest.raises(ServiceError, match=pattern):
                    await client.detect(SampledJpeg(datetime.now(UTC), 640, 360, jpeg_bytes, 1))
            finally:
                await client.close()
                await runner.cleanup()

    asyncio.run(scenario())


@pytest.mark.parametrize(
    ("codec", "fixture_name"),
    [
        ("h264", "cc-4k-640x360-h264.mp4"),
        ("h265", "cc-4k-640x360-h265.mp4"),
    ],
)
def test_ffmpeg_jpeg_transcoder_samples_every_nth_decoded_frame(
    codec: CodecName, fixture_name: str
) -> None:
    ffmpeg = verify_ffmpeg()
    annex_b = extract_annex_b(ffmpeg, codec, fixture_name)

    async def scenario() -> None:
        for step, expected_count in ((1, 15), (5, 3), (15, 1)):
            received: list[SampledJpeg] = []
            transcoder = FfmpegJpegTranscoder(ffmpeg, codec, step, 4, 1, received.append)
            await transcoder.start()
            try:
                await transcoder.write_frame(
                    EncodedFrame(
                        codec=codec,
                        timestamp=datetime(2026, 12, 19, tzinfo=UTC),
                        payload=annex_b,
                        key_frame=True,
                        generation=1,
                    )
                )
                await transcoder.finish_input()
            finally:
                await transcoder.close()

            assert len(received) == expected_count
            for frame in received:
                assert frame.width == 640
                assert frame.height == 360
                assert frame.payload.startswith(b"\xff\xd8")
                assert frame.payload.endswith(b"\xff\xd9")

    asyncio.run(scenario())


def _make_blue_onyx_handler(
    counter: list[int],
    reached_two: asyncio.Event | None = None,
) -> Callable[[web.Request], Awaitable[web.Response]]:
    async def handler(request: web.Request) -> web.Response:
        reader = await request.multipart()
        while (part := await reader.next()) is not None:
            assert isinstance(part, aiohttp.BodyPartReader)
            if part.name == "image":
                data = await part.read()
                assert parse_jpeg_dimensions(data) == (640, 360)
        counter[0] += 1
        if reached_two is not None and counter[0] >= 2:
            reached_two.set()
        return web.json_response(
            {
                "success": True,
                "moduleName": "Blue Onyx",
                "predictions": [
                    {
                        "label": "person",
                        "confidence": 0.91,
                        "x_min": 64,
                        "y_min": 36,
                        "x_max": 384,
                        "y_max": 288,
                    }
                ],
            }
        )

    return handler


def test_adapter_pipeline_end_to_end_with_mock_blue_onyx_server() -> None:
    ffmpeg = verify_ffmpeg()
    annex_b = extract_annex_b(ffmpeg, "h264", "cc-4k-640x360-h264.mp4")

    async def scenario() -> None:
        counter = [0]
        reached_two = asyncio.Event()
        runner, url = await _run_mock_server(_make_blue_onyx_handler(counter, reached_two))
        client = VisionApiClient(url, 0.5, 5.0, "blue-onyx")
        published: list[tuple[pb.Event, int]] = []
        done = asyncio.Event()

        async def publish(event: pb.Event, generation: int) -> None:
            published.append((event, generation))
            done.set()

        pipeline = AdapterPipeline(
            ffmpeg=ffmpeg,
            detect=client.detect,
            publish=publish,
            frame_step=5,
            jpeg_quality=4,
            cooldown=timedelta(seconds=30),
            confidence_threshold=0.5,
        )
        pipeline.start()
        try:
            await pipeline.activate(1, "front-door", "sess-1", "sub")
            t0 = datetime(2026, 12, 19, 12, 0, 0, tzinfo=UTC)
            pipeline.submit_frame(EncodedFrame("h264", t0, b"\x00\x00\x00\x01\x41", False, 1))
            assert pipeline.encoded_queue.count == 0
            for index in range(3):
                pipeline.submit_frame(
                    EncodedFrame("h264", t0 + timedelta(seconds=index), annex_b, True, 1)
                )
            await asyncio.wait_for(done.wait(), timeout=15)
            await asyncio.wait_for(reached_two.wait(), timeout=15)
            await pipeline.deactivate()
            assert pipeline.encoded_queue.count == 0
            assert pipeline.jpeg_queue.count == 0
            assert pipeline.publication_queue.count == 0
        finally:
            await pipeline.stop()
            await client.close()
            await runner.cleanup()

        assert counter[0] >= 2
        assert len(published) == 1
        event, generation = published[0]
        assert (generation, event.source_id, event.source_session_id, event.event_type) == (
            1,
            "front-door",
            "sess-1",
            "person",
        )
        assert event.confidence == pytest.approx(0.91)
        assert (
            event.bounding_box.x,
            event.bounding_box.y,
            event.bounding_box.width,
            event.bounding_box.height,
        ) == pytest.approx((0.1, 0.1, 0.5, 0.7))
        assert event.payload.fields["model"].string_value == "Blue Onyx"
        assert event.payload.fields["stream_id"].string_value == "sub"

    asyncio.run(scenario())


def test_adapter_pipeline_guards_transcoder_races_and_dead_processes(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    ffmpeg = verify_ffmpeg()
    annex_b = extract_annex_b(ffmpeg, "h264", "cc-4k-640x360-h264.mp4")

    async def noop_detect(_frame: SampledJpeg) -> VisionResult:
        raise AssertionError("detect should not run")

    async def noop_publish(_event: pb.Event, _generation: int) -> None:
        raise AssertionError("publish should not run")

    async def scenario() -> None:
        pipeline = AdapterPipeline(
            ffmpeg=ffmpeg,
            detect=noop_detect,
            publish=noop_publish,
            frame_step=5,
            jpeg_quality=4,
            cooldown=timedelta(seconds=5),
            confidence_threshold=0.5,
        )
        await pipeline.activate(1, "cam", "sess-1", "sub")
        started = asyncio.Event()
        release = asyncio.Event()
        original_start = FfmpegJpegTranscoder.start

        async def slow_start(self: FfmpegJpegTranscoder) -> None:
            await original_start(self)
            started.set()
            await release.wait()

        monkeypatch.setattr(FfmpegJpegTranscoder, "start", slow_start)
        t0 = datetime(2026, 12, 19, tzinfo=UTC)
        task = asyncio.create_task(
            pipeline._ensure_transcoder(EncodedFrame("h264", t0, annex_b, True, 1))
        )
        await asyncio.wait_for(started.wait(), timeout=10)
        await pipeline.deactivate()
        release.set()
        assert await task is None
        assert pipeline._transcoder is None

        monkeypatch.setattr(FfmpegJpegTranscoder, "start", original_start)
        await pipeline.activate(2, "cam", "sess-2", "sub")
        live = await pipeline._ensure_transcoder(EncodedFrame("h264", t0, annex_b, True, 2))
        assert live is not None
        assert live.running
        await live.close()
        assert not live.running
        assert (
            await pipeline._ensure_transcoder(EncodedFrame("h264", t0, annex_b, False, 2)) is None
        )
        assert pipeline._transcoder is None
        await pipeline.stop()

    asyncio.run(scenario())
