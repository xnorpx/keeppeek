# SPDX-License-Identifier: AGPL-3.0-only
"""Opt-in, bounded PTZ tracking helper for KeepPeek's demonstration detector."""

import asyncio
import logging
import math
import time
from collections.abc import Awaitable, Callable, Sequence
from dataclasses import dataclass
from typing import Literal, Protocol

from detection_pipeline import Detection
from keeppeek_client import PTZ_PRESET_ID_MAX, PtzCapabilities

LOGGER = logging.getLogger(__name__)

PtzMode = Literal["off", "mimic", "live"]
PtzTargetClass = Literal["person", "vehicle", "any"]

PTZ_MODES: tuple[PtzMode, ...] = ("off", "mimic", "live")
PTZ_TARGET_CLASSES: tuple[PtzTargetClass, ...] = ("person", "vehicle", "any")

PTZ_DEADZONE_MIN = 0.05
PTZ_DEADZONE_MAX = 0.45
PTZ_DEADZONE_DEFAULT = 0.15

PTZ_SPEED_MIN = 0.1
PTZ_SPEED_MAX = 1.0
PTZ_SPEED_DEFAULT = 0.4

PTZ_STEP_MS_MIN = 50
PTZ_STEP_MS_MAX = 1000
PTZ_STEP_MS_DEFAULT = 250

PTZ_COOLDOWN_SECONDS_MIN = 0.5
PTZ_COOLDOWN_SECONDS_MAX = 30.0
PTZ_COOLDOWN_SECONDS_DEFAULT = 1.5

PTZ_RETURN_TIMEOUT_SECONDS_MIN = 1.0
PTZ_RETURN_TIMEOUT_SECONDS_MAX = 300.0
PTZ_RETURN_TIMEOUT_SECONDS_DEFAULT = 15.0

PTZ_STOP_TIMEOUT_SECONDS = 5.0
PTZ_AXIS_EPSILON = 1e-9

assert 0.0 < PTZ_DEADZONE_MIN <= PTZ_DEADZONE_DEFAULT <= PTZ_DEADZONE_MAX < 0.5
assert 0.0 < PTZ_SPEED_MIN <= PTZ_SPEED_DEFAULT <= PTZ_SPEED_MAX <= 1.0
assert 0 < PTZ_STEP_MS_MIN <= PTZ_STEP_MS_DEFAULT <= PTZ_STEP_MS_MAX
assert 0.0 < PTZ_COOLDOWN_SECONDS_MIN <= PTZ_COOLDOWN_SECONDS_DEFAULT <= PTZ_COOLDOWN_SECONDS_MAX
assert (
    0.0
    < PTZ_RETURN_TIMEOUT_SECONDS_MIN
    <= PTZ_RETURN_TIMEOUT_SECONDS_DEFAULT
    <= PTZ_RETURN_TIMEOUT_SECONDS_MAX
)
assert PTZ_STOP_TIMEOUT_SECONDS > 0.0


class PtzControlClient(Protocol):
    def ptz_capability(self, source_id: str | None = None) -> PtzCapabilities: ...

    async def ptz_continuous(
        self, source_id: str, pan: float, tilt: float, zoom: float = 0.0
    ) -> None: ...

    async def ptz_stop(self, source_id: str) -> None: ...


@dataclass(frozen=True)
class PtzTrackerConfig:
    mode: PtzMode = "off"
    deadzone: float = PTZ_DEADZONE_DEFAULT
    speed: float = PTZ_SPEED_DEFAULT
    step_ms: int = PTZ_STEP_MS_DEFAULT
    cooldown_seconds: float = PTZ_COOLDOWN_SECONDS_DEFAULT
    target_class: PtzTargetClass = "person"
    return_preset: int | None = None
    return_timeout_seconds: float = PTZ_RETURN_TIMEOUT_SECONDS_DEFAULT
    required_zones: tuple[str, ...] = ()

    def __post_init__(self) -> None:
        if self.mode not in PTZ_MODES:
            raise ValueError(f"PTZ mode must be one of {', '.join(PTZ_MODES)}")
        if self.target_class not in PTZ_TARGET_CLASSES:
            raise ValueError(f"PTZ target class must be one of {', '.join(PTZ_TARGET_CLASSES)}")
        _check_bounded_float("PTZ deadzone", self.deadzone, PTZ_DEADZONE_MIN, PTZ_DEADZONE_MAX)
        _check_bounded_float("PTZ speed", self.speed, PTZ_SPEED_MIN, PTZ_SPEED_MAX)
        if (
            isinstance(self.step_ms, bool)
            or not isinstance(self.step_ms, int)
            or not PTZ_STEP_MS_MIN <= self.step_ms <= PTZ_STEP_MS_MAX
        ):
            raise ValueError(
                f"PTZ step duration must be between {PTZ_STEP_MS_MIN} and {PTZ_STEP_MS_MAX} ms"
            )
        _check_bounded_float(
            "PTZ cooldown",
            self.cooldown_seconds,
            PTZ_COOLDOWN_SECONDS_MIN,
            PTZ_COOLDOWN_SECONDS_MAX,
        )
        if self.return_preset is not None and (
            isinstance(self.return_preset, bool)
            or not isinstance(self.return_preset, int)
            or not 1 <= self.return_preset <= PTZ_PRESET_ID_MAX
        ):
            raise ValueError(f"PTZ return preset must be between 1 and {PTZ_PRESET_ID_MAX}")
        _check_bounded_float(
            "PTZ return timeout",
            self.return_timeout_seconds,
            PTZ_RETURN_TIMEOUT_SECONDS_MIN,
            PTZ_RETURN_TIMEOUT_SECONDS_MAX,
        )


@dataclass(frozen=True)
class PtzVector:
    pan: float
    tilt: float
    object_class: str
    confidence: float


def _check_bounded_float(name: str, value: float, minimum: float, maximum: float) -> None:
    if isinstance(value, bool) or not math.isfinite(value) or not minimum <= value <= maximum:
        raise ValueError(f"{name} must be between {minimum} and {maximum}")


def _valid_bounding_box(box: tuple[float, float, float, float]) -> bool:
    x, y, width, height = box
    if not all(math.isfinite(coord) for coord in (x, y, width, height)):
        return False
    return 0.0 <= x <= 1.0 and 0.0 <= y <= 1.0 and 0.0 <= width <= 1.0 and 0.0 <= height <= 1.0


def select_ptz_target(
    detections: Sequence[Detection],
    target_class: PtzTargetClass,
    confidence_threshold: float,
    required_zones: Sequence[str] = (),
) -> Detection | None:
    _check_bounded_float("confidence threshold", confidence_threshold, 0.0, 1.0)
    best: Detection | None = None
    best_key: tuple[float, float] = (-1.0, -1.0)
    for detection in detections:
        if target_class != "any" and detection.object_class != target_class:
            continue
        if required_zones and not any(zone in detection.zones for zone in required_zones):
            continue
        if not math.isfinite(detection.confidence) or detection.confidence < confidence_threshold:
            continue
        if not _valid_bounding_box(detection.bounding_box):
            continue
        _, _, width, height = detection.bounding_box
        key = (detection.confidence, width * height)
        if best is None or key > best_key:
            best = detection
            best_key = key
    return best


def _proportional_axis(delta: float, deadzone: float, speed_max: float) -> float:
    assert math.isfinite(delta)
    assert 0.0 < deadzone < 0.5
    assert 0.0 < speed_max <= 1.0
    magnitude = abs(delta)
    if magnitude <= deadzone + PTZ_AXIS_EPSILON:
        return 0.0
    span = 0.5 - deadzone
    ratio = min((magnitude - deadzone) / span, 1.0)
    axis = math.copysign(ratio * speed_max, delta)
    clamped = min(max(axis, -speed_max), speed_max)
    assert math.isfinite(clamped)
    assert -1.0 <= clamped <= 1.0
    return 0.0 if abs(clamped) < PTZ_AXIS_EPSILON else clamped


def compute_ptz_vector(
    detections: Sequence[Detection],
    config: PtzTrackerConfig,
    confidence_threshold: float,
) -> PtzVector | None:
    target = select_ptz_target(
        detections, config.target_class, confidence_threshold, config.required_zones
    )
    if target is None:
        return None
    x, y, width, height = target.bounding_box
    center_x = min(max(x + width / 2.0, 0.0), 1.0)
    center_y = min(max(y + height / 2.0, 0.0), 1.0)
    # KeepPeek maps positive pan to right and positive tilt to up.
    dx = center_x - 0.5
    dy = 0.5 - center_y
    pan = _proportional_axis(dx, config.deadzone, config.speed)
    tilt = _proportional_axis(dy, config.deadzone, config.speed)
    if pan == 0.0 and tilt == 0.0:
        return None
    assert pan != 0.0 or tilt != 0.0
    return PtzVector(
        pan=pan,
        tilt=tilt,
        object_class=target.object_class,
        confidence=target.confidence,
    )


class PtzTracker:
    """Runs bounded, serialized PTZ pulses in mimic or live mode."""

    def __init__(
        self,
        config: PtzTrackerConfig,
        *,
        clock: Callable[[], float] = time.monotonic,
        sleep: Callable[[float], Awaitable[None]] = asyncio.sleep,
    ) -> None:
        self._config = config
        self._clock = clock
        self._sleep = sleep
        # ponytail: One lock serializes pulses per tracker; use per-source locks if needed.
        self._lock = asyncio.Lock()
        self._last_pulse_at: float | None = None
        self._last_target_at: float | None = None
        self._returned_home = True
        self._warned_unsupported: set[str] = set()
        self._active_task: asyncio.Task[PtzVector | None] | None = None

    @property
    def config(self) -> PtzTrackerConfig:
        return self._config

    def submit(
        self,
        source_id: str,
        detections: Sequence[Detection],
        confidence_threshold: float,
        client: PtzControlClient | None = None,
    ) -> bool:
        if self._config.mode == "off":
            return False
        if self._active_task is not None and not self._active_task.done():
            return False
        snapshot = list(detections)
        task = asyncio.create_task(
            self.handle_detections(source_id, snapshot, confidence_threshold, client),
            name="ptz-tracker-pulse",
        )
        self._active_task = task
        task.add_done_callback(self._on_task_done)
        return True

    async def cancel_and_wait(self) -> None:
        task = self._active_task
        self._active_task = None
        self._warned_unsupported.clear()
        if task is None or task.done():
            return
        task.cancel()
        await asyncio.gather(task, return_exceptions=True)

    async def handle_detections(
        self,
        source_id: str,
        detections: Sequence[Detection],
        confidence_threshold: float,
        client: PtzControlClient | None = None,
    ) -> PtzVector | None:
        if self._config.mode == "off":
            return None
        if not source_id or not source_id.strip():
            raise ValueError("PTZ source ID is required")
        vector = compute_ptz_vector(detections, self._config, confidence_threshold)
        if vector is None or self._lock.locked():
            if vector is None:
                await self.maybe_return_home(source_id, client)
            return None
        async with self._lock:
            now = self._clock()
            self._last_target_at = now
            self._returned_home = False
            if (
                self._last_pulse_at is not None
                and now - self._last_pulse_at < self._config.cooldown_seconds
            ):
                return None
            if self._config.mode == "mimic":
                self._last_pulse_at = now
                LOGGER.info(
                    "ptz_mimic source_id=%s class=%s pan=%+.2f tilt=%+.2f step_ms=%d "
                    "(dry-run; pass --ptz-mode live to command camera)",
                    source_id,
                    vector.object_class,
                    vector.pan,
                    vector.tilt,
                    self._config.step_ms,
                )
                return vector
            assert self._config.mode == "live"
            return await self._execute_live_pulse(source_id, vector, client, now)

    async def _execute_live_pulse(
        self,
        source_id: str,
        vector: PtzVector,
        client: PtzControlClient | None,
        started_at: float,
    ) -> PtzVector | None:
        assert self._lock.locked()
        if client is None:
            LOGGER.warning("ptz_live skipped source_id=%s: no active KeepPeek client", source_id)
            return None
        capability = client.ptz_capability(source_id)
        if not (capability.supported and capability.continuous):
            if source_id not in self._warned_unsupported:
                self._warned_unsupported.add(source_id)
                LOGGER.warning(
                    "ptz_live disabled source_id=%s: camera does not advertise continuous PTZ "
                    "(supported=%s continuous=%s); detection continues without PTZ",
                    source_id,
                    capability.supported,
                    capability.continuous,
                )
            return None
        self._last_pulse_at = started_at
        step_seconds = self._config.step_ms / 1000.0
        try:
            await client.ptz_continuous(source_id, vector.pan, vector.tilt, 0.0)
            await self._sleep(step_seconds)
        except Exception as error:
            LOGGER.warning(
                "ptz_live pulse failed source_id=%s pan=%+.2f tilt=%+.2f: %s",
                source_id,
                vector.pan,
                vector.tilt,
                error,
            )
            return None
        finally:
            self._last_pulse_at = self._clock()
            await self._send_safety_stop(client, source_id)
        LOGGER.info(
            "ptz_live source_id=%s class=%s pan=%+.2f tilt=%+.2f step_ms=%d",
            source_id,
            vector.object_class,
            vector.pan,
            vector.tilt,
            self._config.step_ms,
        )
        return vector

    async def maybe_return_home(self, source_id: str, client: PtzControlClient | None) -> bool:
        """Return the PTZ camera to its configured return_preset after target loss timeout."""
        preset = self._config.return_preset
        if self._config.mode == "off" or preset is None or self._returned_home:
            return False
        if self._last_target_at is None or self._lock.locked():
            return False
        now = self._clock()
        if now - self._last_target_at < self._config.return_timeout_seconds:
            return False
        async with self._lock:
            if self._returned_home:
                return False
            self._returned_home = True
            if self._config.mode == "mimic":
                LOGGER.info(
                    "ptz_mimic_return_preset source_id=%s preset_id=%d",
                    source_id,
                    preset,
                )
                return True
            goto_preset = getattr(client, "ptz_goto_preset", None)
            if client is None or goto_preset is None:
                return False
            capability = client.ptz_capability(source_id)
            if not (capability.supported and capability.presets):
                return False
            try:
                await goto_preset(source_id, preset)
            except Exception as error:
                LOGGER.warning(
                    "ptz_live return preset failed source_id=%s preset_id=%d: %s",
                    source_id,
                    preset,
                    error,
                )
                return False
            LOGGER.info("ptz_live_return_preset source_id=%s preset_id=%d", source_id, preset)
            return True

    async def _send_safety_stop(self, client: PtzControlClient, source_id: str) -> None:
        try:
            await asyncio.wait_for(
                client.ptz_stop(source_id),
                timeout=PTZ_STOP_TIMEOUT_SECONDS,
            )
        except Exception as error:
            LOGGER.warning("ptz_live stop failed source_id=%s: %s", source_id, error)

    def _on_task_done(self, task: asyncio.Task[PtzVector | None]) -> None:
        if self._active_task is task:
            self._active_task = None
        if task.cancelled():
            return
        error = task.exception()
        if error is not None:
            LOGGER.warning("ptz tracker pulse failed unexpectedly: %s", error)
