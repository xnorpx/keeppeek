# SPDX-License-Identifier: AGPL-3.0-only
"""Generate precomputed YOLO person/vehicle event timelines for fake camera clips."""

from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
from dataclasses import dataclass
from pathlib import Path
from typing import Literal, TypedDict

import numpy as np
from ultralytics import YOLO

ObjectKind = Literal["person", "vehicle"]


class IntervalDict(TypedDict):
    kind: ObjectKind
    start_ms: int
    end_ms: int
    confidence: float
    bbox: list[float]


class SampleDetectionDict(TypedDict):
    kind: ObjectKind
    confidence: float
    bbox: list[float]


class SampleDict(TypedDict):
    time_ms: int
    detections: list[SampleDetectionDict]


class TimelineDict(TypedDict):
    schema_version: int
    clip: str
    sha256: str
    model: str
    sample_interval_ms: int
    duration_ms: int
    intervals: list[IntervalDict]
    samples: list[SampleDict]


VEHICLE_CLASSES = frozenset({"bicycle", "bus", "car", "motorcycle", "truck"})
SAMPLE_INTERVAL_MS = 500
MERGE_GAP_MS = 2000
MIN_CONFIDENCE = 0.35

DEFAULT_CLIPS = (
    "person-bicycle-car-detection.mp4",
    "car-detection.mp4",
    "people-detection.mp4",
    "face-demographics-walking.mp4",
    "face-demographics-walking-and-pause.mp4",
)


@dataclass(frozen=True)
class RawDetection:
    kind: ObjectKind
    confidence: float
    bbox: tuple[float, float, float, float]


def normalize_kind(name: str) -> ObjectKind | None:
    lowered = name.casefold()
    if lowered == "person":
        return "person"
    if lowered in VEHICLE_CLASSES:
        return "vehicle"
    return None


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(65_536), b""):
            digest.update(chunk)
    return digest.hexdigest()


def probe_video(path: Path) -> tuple[int, int, int]:
    completed = subprocess.run(
        [
            "ffprobe",
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width,height,duration",
            "-of",
            "json",
            str(path),
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    stream = json.loads(completed.stdout)["streams"][0]
    width = int(stream["width"])
    height = int(stream["height"])
    duration_ms = max(1, round(float(stream["duration"]) * 1000.0))
    return width, height, duration_ms


def decode_sampled_frames(path: Path, width: int, height: int) -> list[tuple[int, np.ndarray]]:
    fps = 1000.0 / SAMPLE_INTERVAL_MS
    frame_bytes = width * height * 3
    completed = subprocess.run(
        [
            "ffmpeg",
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            str(path),
            "-vf",
            f"fps={fps:.4f}",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ],
        check=True,
        capture_output=True,
    )
    raw = completed.stdout
    count = len(raw) // frame_bytes
    frames: list[tuple[int, np.ndarray]] = []
    for index in range(count):
        chunk = raw[index * frame_bytes : (index + 1) * frame_bytes]
        image = np.frombuffer(chunk, dtype=np.uint8).reshape((height, width, 3)).copy()
        frames.append((index * SAMPLE_INTERVAL_MS, image))
    return frames


def coalesce_intervals(
    samples: list[tuple[int, list[RawDetection]]],
    duration_ms: int,
) -> list[IntervalDict]:
    intervals: list[IntervalDict] = []
    for kind in ("person", "vehicle"):
        typed_kind: ObjectKind = kind
        active_start: int | None = None
        active_end = 0
        peak_confidence = 0.0
        peak_bbox: tuple[float, float, float, float] = (0.0, 0.0, 0.0, 0.0)
        for time_ms, detections in samples:
            best = max(
                (det for det in detections if det.kind == typed_kind),
                key=lambda det: det.confidence,
                default=None,
            )
            if best is None:
                if active_start is not None and time_ms - active_end > MERGE_GAP_MS:
                    intervals.append(
                        {
                            "kind": typed_kind,
                            "start_ms": active_start,
                            "end_ms": min(duration_ms, active_end + SAMPLE_INTERVAL_MS),
                            "confidence": round(peak_confidence, 3),
                            "bbox": [round(coord, 4) for coord in peak_bbox],
                        }
                    )
                    active_start = None
                continue
            if active_start is None:
                active_start = time_ms
                active_end = time_ms
                peak_confidence = best.confidence
                peak_bbox = best.bbox
            else:
                active_end = time_ms
                if best.confidence > peak_confidence:
                    peak_confidence = best.confidence
                    peak_bbox = best.bbox
        if active_start is not None:
            intervals.append(
                {
                    "kind": typed_kind,
                    "start_ms": active_start,
                    "end_ms": min(duration_ms, active_end + SAMPLE_INTERVAL_MS),
                    "confidence": round(peak_confidence, 3),
                    "bbox": [round(coord, 4) for coord in peak_bbox],
                }
            )
    intervals.sort(key=lambda item: (item["start_ms"], item["kind"]))
    return intervals


def generate_for_clip(
    model: YOLO, clip_path: Path, model_label: str, confidence: float
) -> TimelineDict:
    width, height, duration_ms = probe_video(clip_path)
    frames = decode_sampled_frames(clip_path, width, height)
    raw_samples: list[tuple[int, list[RawDetection]]] = []
    json_samples: list[SampleDict] = []

    for time_ms, image in frames:
        results = model.predict(source=image, conf=confidence, verbose=False)
        best_by_kind: dict[ObjectKind, RawDetection] = {}
        for result in results:
            boxes = getattr(result, "boxes", None)
            names = getattr(result, "names", {})
            if boxes is None:
                continue
            for class_idx, conf, xyxy in zip(
                boxes.cls.tolist(),
                boxes.conf.tolist(),
                boxes.xyxy.tolist(),
                strict=True,
            ):
                kind = normalize_kind(str(names.get(int(class_idx), "")))
                if kind is None:
                    continue
                x1, y1, x2, y2 = (float(v) for v in xyxy)
                left = min(max(x1 / width, 0.0), 1.0)
                top = min(max(y1 / height, 0.0), 1.0)
                right = min(max(x2 / width, left), 1.0)
                bottom = min(max(y2 / height, top), 1.0)
                det = RawDetection(
                    kind=kind,
                    confidence=float(conf),
                    bbox=(left, top, right - left, bottom - top),
                )
                prev = best_by_kind.get(kind)
                if prev is None or det.confidence > prev.confidence:
                    best_by_kind[kind] = det
        detections = [best_by_kind[k] for k in sorted(best_by_kind)]
        raw_samples.append((time_ms, detections))
        if detections:
            json_samples.append(
                {
                    "time_ms": time_ms,
                    "detections": [
                        {
                            "kind": det.kind,
                            "confidence": round(det.confidence, 3),
                            "bbox": [round(coord, 4) for coord in det.bbox],
                        }
                        for det in detections
                    ],
                }
            )

    return {
        "schema_version": 1,
        "clip": clip_path.name,
        "sha256": sha256_file(clip_path),
        "model": model_label,
        "sample_interval_ms": SAMPLE_INTERVAL_MS,
        "duration_ms": duration_ms,
        "intervals": coalesce_intervals(raw_samples, duration_ms),
        "samples": json_samples,
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="Precompute fake-camera YOLO event timelines")
    parser.add_argument(
        "--media-dir",
        type=Path,
        default=Path("data/sample-videos"),
        help="Directory containing pinned Intel sample-videos MP4 files",
    )
    parser.add_argument(
        "--output-dir",
        type=Path,
        default=Path("examples/fake-cameras/events"),
        help="Directory where *.events.json timelines are written",
    )
    parser.add_argument(
        "--model",
        default="target/yolo11m.pt",
        help="Ultralytics weights path (downloaded if absent)",
    )
    parser.add_argument(
        "--confidence",
        type=float,
        default=MIN_CONFIDENCE,
        help="Minimum YOLO detection confidence (0..1)",
    )
    parser.add_argument("clips", nargs="*", default=list(DEFAULT_CLIPS))
    args = parser.parse_args()

    args.output_dir.mkdir(parents=True, exist_ok=True)
    model = YOLO(args.model)
    model_label = Path(args.model).name
    for clip_name in args.clips:
        clip_path = args.media_dir / clip_name
        timeline = generate_for_clip(model, clip_path, model_label, args.confidence)
        out_path = args.output_dir / f"{clip_path.stem}.events.json"
        out_path.write_text(json.dumps(timeline, indent=2) + "\n", encoding="utf-8")
        intervals = timeline["intervals"]
        samples = timeline["samples"]
        print(
            f"{clip_name}: duration={timeline['duration_ms']}ms "
            f"intervals={len(intervals)} samples={len(samples)} -> {out_path}"
        )


if __name__ == "__main__":
    main()
