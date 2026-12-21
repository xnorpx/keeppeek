"""Build the twelve-frame H.264 timing fixtures. Requires FFmpeg with libx264."""

import struct
import subprocess
from pathlib import Path

ROOT = Path(__file__).resolve().parent
FRAME_COUNT = 12


def frames() -> bytearray:
    result = bytearray()
    for number in range(FRAME_COUNT):
        # Four high-contrast luma stripes encode the frame number, low bit first.
        row = bytes(224 if number & (1 << (x // 16)) else 32 for x in range(64))
        result.extend(row * 32)
        result.extend(bytes([128]) * (64 * 32 // 2))
    return result


def encode(name: str, timing: str) -> Path:
    path = ROOT / (name + ".mp4")
    subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-y",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            "-s",
            "64x32",
            "-framerate",
            "25",
            "-i",
            "pipe:0",
            "-vf",
            timing,
            "-fps_mode",
            "vfr",
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-qp",
            "15",
            "-x264-params",
            "bframes=2:b-adapt=0:b-pyramid=none:scenecut=0:keyint=6:min-keyint=6",
            "-video_track_timescale",
            "1000",
            "-movflags",
            "+frag_keyframe+empty_moov+negative_cts_offsets",
            "-map_metadata",
            "-1",
            str(path),
        ],
        input=frames(),
        check=True,
    )
    return path


def duplicate_presentation_time(path: Path) -> None:
    data = bytearray(path.read_bytes())
    # In the first six-sample run, give the second B picture the first B picture's PTS.
    run = data.index(b"trun") + 4
    if struct.unpack_from(">II", data, run) != (0x01000B05, 6):
        raise ValueError("Unexpected fragment layout from the encoder")
    offset = run + 16 + 3 * 12 + 8
    if struct.unpack_from(">i", data, offset)[0] != -40:
        raise ValueError("Unexpected composition offset")
    struct.pack_into(">i", data, offset, -80)
    # In the second GOP, reference picture 11 is decoded before B picture 10.
    # Give them the same PTS while retaining the encoder's display order.
    second_run = data.index(b"trun", run) + 4
    reference_offset = second_run + 16 + 4 * 12 + 8
    if (
        struct.unpack_from(">II", data, second_run) != (0x01000B05, 6)
        or struct.unpack_from(">i", data, reference_offset)[0] != 40
    ):
        raise ValueError("Unexpected second fragment layout")
    struct.pack_into(">i", data, reference_offset, 0)
    (ROOT / "duplicate-pts.mp4").write_bytes(data)


def fractional_mux() -> None:
    """Six 90 kHz video pictures; the 48 kHz AAC track starts before the video."""
    path = ROOT / "fractional-origin.mp4"
    subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-y",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            "-s",
            "64x32",
            "-framerate",
            "6",
            "-i",
            "pipe:0",
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=48000:cl=mono",
            "-t",
            "1",
            "-c:v",
            "libx264",
            "-threads",
            "1",
            "-bf",
            "0",
            "-g",
            "12",
            "-sc_threshold",
            "0",
            "-c:a",
            "aac",
            "-video_track_timescale",
            "90000",
            "-map_metadata",
            "-1",
            "-movflags",
            "empty_moov+frag_keyframe+default_base_moof+skip_trailer",
            str(path),
        ],
        input=frames(),
        check=True,
    )
    data = bytearray(path.read_bytes())
    # One fragment, video track then audio track. Shift both measured clocks together
    # with their samples; video starts at 150000/90000 s, audio at 78720/48000 s.
    headers = [index for index in range(len(data)) if data[index : index + 4] == b"tfdt"]
    if len(headers) != 2:
        raise ValueError("Expected two track decode times")
    for index, ticks in zip(headers, [150_000, 78_720], strict=True):
        if data[index + 4] != 1 or struct.unpack_from(">Q", data, index + 8)[0] != 0:
            raise ValueError("Unexpected fragmented input track clock")
        struct.pack_into(">Q", data, index + 8, ticks)
    path.write_bytes(data)


if __name__ == "__main__":
    fractional_mux()
    encode("cfr", "setpts=N")
    duplicate_presentation_time(encode("vfr", "setpts=N+2*floor(N/3)"))
