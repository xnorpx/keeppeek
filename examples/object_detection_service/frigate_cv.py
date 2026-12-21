# SPDX-License-Identifier: AGPL-3.0-only
"""Frigate-parity motion detection, masks, zones, object filters, and tracking."""

from __future__ import annotations

import math
import uuid
from collections import deque
from collections.abc import Mapping, Sequence
from dataclasses import dataclass, field
from datetime import datetime
from typing import Literal

import numpy as np
import numpy.typing as npt

from yolo_models import EventTypeName, RawDetection

ImageArray = npt.NDArray[np.uint8]
Point = tuple[float, float]
Polygon = tuple[Point, ...]
BoundingBox = tuple[float, float, float, float]

MAX_TRACKED_OBJECTS = 64
MAX_MOTION_BOXES = 32
MAX_ZONE_COUNT = 32
MAX_MASK_COUNT = 32
MAX_POSITION_HISTORY = 32
STATIONARY_MOVEMENT_NORM_MAX = 0.015


@dataclass(frozen=True)
class MotionConfig:
    enabled: bool = False
    threshold: int = 30
    contour_area: int = 100
    delta_alpha: float = 0.2
    frame_alpha: float = 0.01
    improve_contrast: bool = True
    lightning_threshold: float = 0.8
    emit_motion_events: bool = False
    masks: tuple[Polygon, ...] = ()

    def __post_init__(self) -> None:
        if not 1 <= self.threshold <= 255:
            raise ValueError("motion threshold must be between 1 and 255")
        if self.contour_area < 1:
            raise ValueError("motion contour_area must be positive")
        if not math.isfinite(self.delta_alpha) or not 0.0 < self.delta_alpha <= 1.0:
            raise ValueError("motion delta_alpha must be in (0, 1]")
        if not math.isfinite(self.frame_alpha) or not 0.0 < self.frame_alpha <= 1.0:
            raise ValueError("motion frame_alpha must be in (0, 1]")
        if (
            not math.isfinite(self.lightning_threshold)
            or not 0.1 <= self.lightning_threshold <= 1.0
        ):
            raise ValueError("motion lightning_threshold must be between 0.1 and 1.0")
        if len(self.masks) > MAX_MASK_COUNT:
            raise ValueError(f"motion mask count exceeds {MAX_MASK_COUNT}")


@dataclass(frozen=True)
class ObjectFilterConfig:
    min_area: float = 0.0
    max_area: float = 1.0
    min_ratio: float = 0.0
    max_ratio: float = 100.0
    min_score: float = 0.4
    threshold: float = 0.5
    masks: tuple[Polygon, ...] = ()

    def __post_init__(self) -> None:
        if not math.isfinite(self.min_area) or not math.isfinite(self.max_area):
            raise ValueError("object area bounds must be finite")
        if not 0.0 <= self.min_area <= self.max_area <= 1.0:
            raise ValueError("object area bounds must satisfy 0 <= min_area <= max_area <= 1")
        if not math.isfinite(self.min_ratio) or not math.isfinite(self.max_ratio):
            raise ValueError("object ratio bounds must be finite")
        if not 0.0 <= self.min_ratio <= self.max_ratio:
            raise ValueError("object ratio bounds must satisfy 0 <= min_ratio <= max_ratio")
        if not math.isfinite(self.min_score) or not 0.0 <= self.min_score <= 1.0:
            raise ValueError("object min_score must be between 0 and 1")
        if not math.isfinite(self.threshold) or not 0.0 <= self.threshold <= 1.0:
            raise ValueError("object threshold must be between 0 and 1")
        if len(self.masks) > MAX_MASK_COUNT:
            raise ValueError(f"object mask count exceeds {MAX_MASK_COUNT}")


@dataclass(frozen=True)
class ZoneConfig:
    name: str
    polygon: Polygon
    objects: tuple[str, ...] = ()
    inertia: int = 1
    loitering_time_seconds: float = 0.0

    def __post_init__(self) -> None:
        if not self.name or not self.name.strip():
            raise ValueError("zone name is required")
        if len(self.polygon) < 3:
            raise ValueError(f"zone {self.name} requires at least 3 polygon points")
        if self.inertia < 1:
            raise ValueError(f"zone {self.name} inertia must be at least 1")
        if not math.isfinite(self.loitering_time_seconds) or self.loitering_time_seconds < 0.0:
            raise ValueError(f"zone {self.name} loitering_time_seconds must not be negative")


@dataclass(frozen=True)
class StationaryConfig:
    enabled: bool = True
    interval: int = 10
    threshold: int = 5
    max_frames: int = 0

    def __post_init__(self) -> None:
        if self.interval < 1:
            raise ValueError("stationary interval must be positive")
        if self.threshold < 1:
            raise ValueError("stationary threshold must be positive")
        if self.max_frames < 0:
            raise ValueError("stationary max_frames must not be negative")


@dataclass(frozen=True)
class TrackerConfig:
    iou_threshold: float = 0.2
    max_center_distance: float = 0.25
    max_disappeared_frames: int = 5
    stationary: StationaryConfig = field(default_factory=StationaryConfig)
    required_zones: tuple[str, ...] = ()
    default_filter: ObjectFilterConfig = field(default_factory=ObjectFilterConfig)
    object_filters: Mapping[str, ObjectFilterConfig] = field(default_factory=dict)
    zones: tuple[ZoneConfig, ...] = ()

    def __post_init__(self) -> None:
        if not math.isfinite(self.iou_threshold) or not 0.0 <= self.iou_threshold <= 1.0:
            raise ValueError("tracker iou_threshold must be between 0 and 1")
        if not math.isfinite(self.max_center_distance) or not 0.0 < self.max_center_distance <= 2.0:
            raise ValueError("tracker max_center_distance must be in (0, 2]")
        if self.max_disappeared_frames < 1:
            raise ValueError("tracker max_disappeared_frames must be positive")
        if len(self.zones) > MAX_ZONE_COUNT:
            raise ValueError(f"zone count exceeds {MAX_ZONE_COUNT}")


@dataclass(frozen=True)
class MotionResult:
    has_motion: bool
    motion_ratio: float
    motion_boxes: tuple[BoundingBox, ...]
    lightning_reset: bool = False


@dataclass
class TrackedObject:
    track_id: int
    event_id: str
    event_type: EventTypeName
    raw_label: str
    start_time: datetime
    last_seen: datetime
    bounding_box: BoundingBox
    confidence: float
    top_score: float
    best_box: BoundingBox
    best_timestamp: datetime
    revision: int = 0
    published: bool = False
    stationary: bool = False
    frames_seen: int = 1
    stationary_frames: int = 0
    disappeared_frames: int = 0
    current_zones: tuple[str, ...] = ()
    entered_zones: tuple[str, ...] = ()
    sub_label: str | None = None
    sub_label_score: float | None = None
    description: str | None = None
    attributes: dict[str, object] = field(default_factory=dict)
    zone_counts: dict[str, int] = field(default_factory=dict)
    score_history: deque[float] = field(default_factory=lambda: deque(maxlen=10))
    position_history: deque[Point] = field(
        default_factory=lambda: deque(maxlen=MAX_POSITION_HISTORY)
    )


@dataclass(frozen=True)
class TrackLifecycleEvent:
    action: Literal["create", "update", "end"]
    track: TrackedObject
    best_image: ImageArray | None = None


def parse_frigate_polygon(raw: str | Sequence[object], width: int = 0, height: int = 0) -> Polygon:
    """Parse Frigate CSV or list polygon coordinates into normalized [0, 1] points."""
    numbers: list[float] = []
    if isinstance(raw, str):
        for token in raw.replace(";", ",").split(","):
            stripped = token.strip()
            if stripped:
                numbers.append(float(stripped))
    else:
        for item in raw:
            if isinstance(item, (list, tuple)) and len(item) == 2:
                numbers.extend([float(item[0]), float(item[1])])
            elif isinstance(item, (int, float, str)):
                numbers.append(float(item))
    if len(numbers) < 6 or len(numbers) % 2 != 0:
        raise ValueError("polygon must contain at least 3 (x, y) pairs")
    if not all(math.isfinite(value) for value in numbers):
        raise ValueError("polygon coordinates must be finite")
    pixel_space = any(value > 1.0 for value in numbers)
    if pixel_space and (width < 1 or height < 1):
        raise ValueError("pixel-space polygon requires positive camera width and height")
    points: list[Point] = []
    for index in range(0, len(numbers), 2):
        x = numbers[index] / width if pixel_space else numbers[index]
        y = numbers[index + 1] / height if pixel_space else numbers[index + 1]
        points.append((min(max(x, 0.0), 1.0), min(max(y, 0.0), 1.0)))
    return tuple(points)


def point_in_polygon(point: Point, polygon: Polygon) -> bool:
    """Return whether a normalized (x, y) point lies inside or on a polygon."""
    if len(polygon) < 3:
        return False
    px, py = point
    inside = False
    count = len(polygon)
    j = count - 1
    for i in range(count):
        xi, yi = polygon[i]
        xj, yj = polygon[j]
        if (yi > py) != (yj > py):
            slope_x = (xj - xi) * (py - yi) / (yj - yi) + xi
            if px <= slope_x:
                inside = not inside
        j = i
    return inside


def box_bottom_center(box: BoundingBox) -> Point:
    """Return Frigate's canonical anchor point: bottom center of a bounding box."""
    x, y, width, height = box
    return min(max(x + width * 0.5, 0.0), 1.0), min(max(y + height, 0.0), 1.0)


def box_center(box: BoundingBox) -> Point:
    x, y, width, height = box
    return x + width * 0.5, y + height * 0.5


def box_iou(first: BoundingBox, second: BoundingBox) -> float:
    x1, y1, w1, h1 = first
    x2, y2, w2, h2 = second
    inter_left = max(x1, x2)
    inter_top = max(y1, y2)
    inter_right = min(x1 + w1, x2 + w2)
    inter_bottom = min(y1 + h1, y2 + h2)
    inter_w = max(0.0, inter_right - inter_left)
    inter_h = max(0.0, inter_bottom - inter_top)
    inter_area = inter_w * inter_h
    if inter_area <= 0.0:
        return 0.0
    union = w1 * h1 + w2 * h2 - inter_area
    return inter_area / union if union > 0.0 else 0.0


def boxes_overlap(first: BoundingBox, second: BoundingBox) -> bool:
    x1, y1, w1, h1 = first
    x2, y2, w2, h2 = second
    return not (x1 + w1 < x2 or x2 + w2 < x1 or y1 + h1 < y2 or y2 + h2 < y1)


def _passes_object_filter(detection: RawDetection, filt: ObjectFilterConfig) -> bool:
    if not math.isfinite(detection.confidence) or detection.confidence < filt.min_score:
        return False
    _, _, width, height = detection.bounding_box
    area = width * height
    if not filt.min_area <= area <= filt.max_area:
        return False
    if height > 0.0:
        ratio = width / height
        if not filt.min_ratio <= ratio <= filt.max_ratio:
            return False
    anchor = box_bottom_center(detection.bounding_box)
    return not any(point_in_polygon(anchor, mask) for mask in filt.masks)


class MotionDetector:
    """Frigate-style pixel motion detector with motion masks and lightning reset."""

    def __init__(self, config: MotionConfig) -> None:
        self._config = config
        self._avg_frame: npt.NDArray[np.float32] | None = None
        self._mask_cache_shape: tuple[int, int] | None = None
        self._mask_bitmap: npt.NDArray[np.uint8] | None = None

    def reset(self) -> None:
        self._avg_frame = None

    def detect(self, image: ImageArray) -> MotionResult:
        if not self._config.enabled:
            return MotionResult(
                has_motion=True, motion_ratio=1.0, motion_boxes=((0.0, 0.0, 1.0, 1.0),)
            )
        if image.size == 0 or image.ndim != 3:
            return MotionResult(has_motion=False, motion_ratio=0.0, motion_boxes=())
        import cv2

        height, width = image.shape[0], image.shape[1]
        gray = cv2.cvtColor(image, cv2.COLOR_RGB2GRAY)
        if self._config.improve_contrast:
            p_low, p_high = np.percentile(gray, (4, 96))
            if p_high - p_low >= 10.0:
                stretched = np.clip(
                    (gray.astype(np.float32) - p_low) * (255.0 / (p_high - p_low)), 0, 255
                )
                gray = stretched.astype(np.uint8)
        blurred = cv2.GaussianBlur(gray, (5, 5), 0)
        mask = self._ensure_mask(width, height)
        if mask is not None:
            blurred = cv2.bitwise_and(blurred, blurred, mask=mask)

        if self._avg_frame is None or self._avg_frame.shape != blurred.shape:
            self._avg_frame = blurred.astype(np.float32)
            return MotionResult(
                has_motion=True, motion_ratio=0.0, motion_boxes=((0.0, 0.0, 1.0, 1.0),)
            )

        delta = cv2.absdiff(blurred, cv2.convertScaleAbs(self._avg_frame))
        _, thresh = cv2.threshold(delta, self._config.threshold, 255, cv2.THRESH_BINARY)
        unmasked_pixels = int(np.count_nonzero(mask)) if mask is not None else width * height
        changed_ratio = float(np.count_nonzero(thresh)) / float(max(unmasked_pixels, 1))
        if changed_ratio >= self._config.lightning_threshold:
            self._avg_frame = blurred.astype(np.float32)
            return MotionResult(
                has_motion=False, motion_ratio=changed_ratio, motion_boxes=(), lightning_reset=True
            )

        cv2.accumulateWeighted(
            blurred.astype(np.float32), self._avg_frame, self._config.frame_alpha
        )
        kernel = np.ones((3, 3), dtype=np.uint8)
        dilated = cv2.dilate(thresh, kernel, iterations=2)
        contours, _ = cv2.findContours(dilated, cv2.RETR_EXTERNAL, cv2.CHAIN_APPROX_SIMPLE)
        boxes: list[BoundingBox] = []
        for contour in contours:
            if cv2.contourArea(contour) < self._config.contour_area:
                continue
            bx, by, bw, bh = cv2.boundingRect(contour)
            boxes.append((bx / width, by / height, bw / width, bh / height))
            if len(boxes) >= MAX_MOTION_BOXES:
                break
        return MotionResult(
            has_motion=bool(boxes), motion_ratio=changed_ratio, motion_boxes=tuple(boxes)
        )

    def _ensure_mask(self, width: int, height: int) -> npt.NDArray[np.uint8] | None:
        if not self._config.masks:
            return None
        if self._mask_cache_shape == (height, width) and self._mask_bitmap is not None:
            return self._mask_bitmap
        import cv2

        bitmap = np.full((height, width), 255, dtype=np.uint8)
        for polygon in self._config.masks:
            pts = np.array(
                [[round(px * width), round(py * height)] for px, py in polygon],
                dtype=np.int32,
            )
            cv2.fillPoly(bitmap, [pts], 0)
        self._mask_cache_shape = (height, width)
        self._mask_bitmap = bitmap
        return bitmap


class ObjectTracker:
    """Multi-object IoU tracker with Frigate zones, filters, and stationary suppression."""

    def __init__(self, config: TrackerConfig) -> None:
        self._config = config
        self._tracks: dict[int, TrackedObject] = {}
        self._next_track_id = 1
        self._frame_index = 0

    @property
    def active_tracks(self) -> tuple[TrackedObject, ...]:
        return tuple(self._tracks.values())

    def reset(self) -> None:
        self._tracks.clear()
        self._frame_index = 0

    def filter_for(self, raw_label: str, event_type: EventTypeName) -> ObjectFilterConfig:
        key = raw_label.casefold()
        if key in self._config.object_filters:
            return self._config.object_filters[key]
        if event_type in self._config.object_filters:
            return self._config.object_filters[event_type]
        return self._config.default_filter

    def update(
        self,
        detections: Sequence[RawDetection],
        timestamp: datetime,
        *,
        motion_boxes: Sequence[BoundingBox] = (),
        frame_image: ImageArray | None = None,
    ) -> list[TrackLifecycleEvent]:
        self._frame_index += 1
        filtered = [
            det
            for det in detections
            if _passes_object_filter(det, self.filter_for(det.raw_label, det.event_type))
        ]
        matched_tracks, unmatched_dets = self._match_detections(filtered)
        events: list[TrackLifecycleEvent] = []

        for track_id, det in matched_tracks:
            track = self._tracks[track_id]
            event = self._update_existing_track(track, det, timestamp, motion_boxes, frame_image)
            if event is not None:
                events.append(event)

        for det in unmatched_dets:
            if len(self._tracks) >= MAX_TRACKED_OBJECTS:
                break
            track = self._create_track(det, timestamp)
            self._tracks[track.track_id] = track
            event = self._maybe_publish_track(track, frame_image)
            if event is not None:
                events.append(event)

        matched_ids = {track_id for track_id, _ in matched_tracks}
        events.extend(self._age_unmatched_tracks(matched_ids, timestamp, motion_boxes))
        return events

    def _match_detections(
        self, detections: Sequence[RawDetection]
    ) -> tuple[list[tuple[int, RawDetection]], list[RawDetection]]:
        candidates: list[tuple[float, int, int]] = []
        for track_id, track in self._tracks.items():
            t_cx, t_cy = box_center(track.bounding_box)
            for det_idx, det in enumerate(detections):
                if det.event_type != track.event_type:
                    continue
                iou = box_iou(track.bounding_box, det.bounding_box)
                d_cx, d_cy = box_center(det.bounding_box)
                dist = math.hypot(t_cx - d_cx, t_cy - d_cy)
                if iou >= self._config.iou_threshold or dist <= self._config.max_center_distance:
                    score = iou + max(0.0, 1.0 - dist / self._config.max_center_distance) * 0.5
                    candidates.append((score, track_id, det_idx))
        candidates.sort(key=lambda item: item[0], reverse=True)
        used_tracks: set[int] = set()
        used_dets: set[int] = set()
        matches: list[tuple[int, RawDetection]] = []
        for _, track_id, det_idx in candidates:
            if track_id in used_tracks or det_idx in used_dets:
                continue
            used_tracks.add(track_id)
            used_dets.add(det_idx)
            matches.append((track_id, detections[det_idx]))
        unmatched = [det for idx, det in enumerate(detections) if idx not in used_dets]
        return matches, unmatched

    def _create_track(self, det: RawDetection, timestamp: datetime) -> TrackedObject:
        track_id = self._next_track_id
        self._next_track_id += 1
        track = TrackedObject(
            track_id=track_id,
            event_id=str(uuid.uuid4()),
            event_type=det.event_type,
            raw_label=det.raw_label,
            start_time=timestamp,
            last_seen=timestamp,
            bounding_box=det.bounding_box,
            confidence=det.confidence,
            top_score=det.confidence,
            best_box=det.bounding_box,
            best_timestamp=timestamp,
            attributes=dict(det.attributes),
        )
        track.score_history.append(det.confidence)
        track.position_history.append(box_center(det.bounding_box))
        self._evaluate_zones(track)
        return track

    def _update_existing_track(
        self,
        track: TrackedObject,
        det: RawDetection,
        timestamp: datetime,
        motion_boxes: Sequence[BoundingBox],
        frame_image: ImageArray | None,
    ) -> TrackLifecycleEvent | None:
        prev_zones = track.entered_zones
        prev_top = track.top_score
        track.last_seen = timestamp
        track.disappeared_frames = 0
        track.frames_seen += 1
        track.bounding_box = det.bounding_box
        track.confidence = det.confidence
        track.attributes.update(det.attributes)
        track.score_history.append(det.confidence)
        median_score = float(np.median(list(track.score_history)))
        improved_score = median_score > track.top_score + 0.05
        if median_score > track.top_score:
            track.top_score = median_score
            track.best_box = det.bounding_box
            track.best_timestamp = timestamp
        self._update_stationary(track, motion_boxes)
        self._evaluate_zones(track)
        if not track.published:
            return self._maybe_publish_track(track, frame_image)
        if track.stationary:
            return None
        zone_added = len(track.entered_zones) > len(prev_zones)
        if zone_added or (improved_score and track.top_score > prev_top + 0.05):
            track.revision += 1
            return TrackLifecycleEvent(
                "update", track, frame_image.copy() if frame_image is not None else None
            )
        return None

    def _update_stationary(self, track: TrackedObject, motion_boxes: Sequence[BoundingBox]) -> None:
        cfg = self._config.stationary
        center = box_center(track.bounding_box)
        if track.position_history:
            prev_x, prev_y = track.position_history[-1]
            moved = math.hypot(center[0] - prev_x, center[1] - prev_y)
        else:
            moved = 1.0
        track.position_history.append(center)
        if not cfg.enabled:
            track.stationary = False
            return
        overlapping_motion = any(boxes_overlap(track.bounding_box, mbox) for mbox in motion_boxes)
        if moved <= STATIONARY_MOVEMENT_NORM_MAX and not overlapping_motion:
            track.stationary_frames += 1
            if track.stationary_frames >= cfg.threshold:
                track.stationary = True
        else:
            track.stationary_frames = 0
            track.stationary = False

    def _evaluate_zones(self, track: TrackedObject) -> None:
        anchor = box_bottom_center(track.bounding_box)
        active: list[str] = []
        entered = list(track.entered_zones)
        for zone in self._config.zones:
            if (
                zone.objects
                and track.raw_label.casefold() not in zone.objects
                and track.event_type not in zone.objects
            ):
                continue
            if point_in_polygon(anchor, zone.polygon):
                count = track.zone_counts.get(zone.name, 0) + 1
                track.zone_counts[zone.name] = count
                if count >= zone.inertia:
                    active.append(zone.name)
                    if zone.name not in entered:
                        entered.append(zone.name)
            else:
                track.zone_counts[zone.name] = 0
        track.current_zones = tuple(active)
        track.entered_zones = tuple(entered)

    def _maybe_publish_track(
        self, track: TrackedObject, frame_image: ImageArray | None
    ) -> TrackLifecycleEvent | None:
        filt = self.filter_for(track.raw_label, track.event_type)
        if track.top_score < filt.threshold:
            return None
        if self._config.required_zones and not any(
            zone in track.entered_zones for zone in self._config.required_zones
        ):
            return None
        track.published = True
        track.revision = 1
        return TrackLifecycleEvent(
            "create", track, frame_image.copy() if frame_image is not None else None
        )

    def _age_unmatched_tracks(
        self,
        matched_ids: set[int],
        timestamp: datetime,
        motion_boxes: Sequence[BoundingBox],
    ) -> list[TrackLifecycleEvent]:
        ended: list[TrackLifecycleEvent] = []
        expired_ids: list[int] = []
        cfg = self._config.stationary
        for track_id, track in self._tracks.items():
            if track_id in matched_ids:
                continue
            if track.stationary and cfg.enabled:
                motion_near = any(boxes_overlap(track.bounding_box, mbox) for mbox in motion_boxes)
                if not motion_near and (
                    cfg.max_frames == 0 or track.stationary_frames < cfg.max_frames
                ):
                    track.stationary_frames += 1
                    continue
            track.disappeared_frames += 1
            if track.disappeared_frames >= self._config.max_disappeared_frames:
                expired_ids.append(track_id)
                if track.published:
                    track.last_seen = timestamp
                    track.revision += 1
                    ended.append(TrackLifecycleEvent("end", track, None))
        for track_id in expired_ids:
            self._tracks.pop(track_id, None)
        return ended
