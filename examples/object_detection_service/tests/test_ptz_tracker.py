# SPDX-License-Identifier: AGPL-3.0-only

import asyncio
import logging
import math
from typing import Literal, cast

import pytest

from detection_pipeline import Detection
from keeppeek_client import PtzCapabilities
from ptz_tracker import (
    PTZ_COOLDOWN_SECONDS_MAX,
    PTZ_COOLDOWN_SECONDS_MIN,
    PTZ_DEADZONE_MAX,
    PTZ_DEADZONE_MIN,
    PTZ_SPEED_MAX,
    PTZ_SPEED_MIN,
    PTZ_STEP_MS_MAX,
    PTZ_STEP_MS_MIN,
    PtzMode,
    PtzTargetClass,
    PtzTracker,
    PtzTrackerConfig,
    compute_ptz_vector,
)

DEFAULT_PTZ_CAPABILITY = PtzCapabilities(supported=True, continuous=True)


class FakePtzClient:
    def __init__(
        self,
        capability: PtzCapabilities = DEFAULT_PTZ_CAPABILITY,
        *,
        continuous_error: Exception | None = None,
        stop_error: Exception | None = None,
    ) -> None:
        self.capability = capability
        self.continuous_error = continuous_error
        self.stop_error = stop_error
        self.calls: list[tuple[object, ...]] = []

    def ptz_capability(self, source_id: str | None = None) -> PtzCapabilities:
        self.calls.append(("capability", source_id))
        return self.capability

    async def ptz_continuous(
        self, source_id: str, pan: float, tilt: float, zoom: float = 0.0
    ) -> None:
        self.calls.append(("continuous", source_id, pan, tilt, zoom))
        if self.continuous_error is not None:
            raise self.continuous_error

    async def ptz_stop(self, source_id: str) -> None:
        self.calls.append(("stop", source_id))
        if self.stop_error is not None:
            raise self.stop_error


def box_at_center(
    center_x: float,
    center_y: float,
    width: float = 0.2,
    height: float = 0.2,
) -> tuple[float, float, float, float]:
    left = max(0.0, min(1.0 - width, center_x - width / 2.0))
    top = max(0.0, min(1.0 - height, center_y - height / 2.0))
    return (left, top, width, height)


def detection_at(
    center_x: float,
    center_y: float,
    *,
    object_class: Literal["person", "vehicle"] = "person",
    confidence: float = 0.9,
) -> Detection:
    return Detection(
        object_class=object_class,
        confidence=confidence,
        bounding_box=box_at_center(center_x, center_y),
    )


def test_deadzone_suppresses_centered_and_boundary_targets() -> None:
    config = PtzTrackerConfig(mode="mimic", deadzone=0.15, speed=0.4)

    for center_x, center_y in [
        (0.5, 0.5),
        (0.65, 0.5),
        (0.35, 0.5),
        (0.5, 0.35),
        (0.5, 0.65),
        (0.65, 0.35),
        (0.35, 0.65),
    ]:
        box = (center_x, center_y, 0.0, 0.0)
        assert compute_ptz_vector([Detection("person", 0.9, box)], config, 0.5) is None


def test_sign_convention_matches_keeppeek_pan_right_and_tilt_up() -> None:
    config = PtzTrackerConfig(mode="mimic", deadzone=0.15, speed=0.4)

    right = compute_ptz_vector([Detection("person", 0.9, (0.9, 0.5, 0.0, 0.0))], config, 0.5)
    left = compute_ptz_vector([Detection("person", 0.9, (0.1, 0.5, 0.0, 0.0))], config, 0.5)
    up = compute_ptz_vector([Detection("person", 0.9, (0.5, 0.1, 0.0, 0.0))], config, 0.5)
    down = compute_ptz_vector([Detection("person", 0.9, (0.5, 0.9, 0.0, 0.0))], config, 0.5)
    top_right = compute_ptz_vector([Detection("person", 0.9, (0.9, 0.1, 0.0, 0.0))], config, 0.5)
    bottom_left = compute_ptz_vector([Detection("person", 0.9, (0.1, 0.9, 0.0, 0.0))], config, 0.5)

    assert right is not None
    assert right.pan > 0.0
    assert right.tilt == 0.0
    assert left is not None
    assert left.pan < 0.0
    assert left.tilt == 0.0
    assert up is not None
    assert up.pan == 0.0
    assert up.tilt > 0.0
    assert down is not None
    assert down.pan == 0.0
    assert down.tilt < 0.0
    assert top_right is not None
    assert top_right.pan > 0.0
    assert top_right.tilt > 0.0
    assert bottom_left is not None
    assert bottom_left.pan < 0.0
    assert bottom_left.tilt < 0.0


def test_proportional_speed_scales_monotonically_and_clamps_to_speed_cap() -> None:
    config = PtzTrackerConfig(mode="mimic", deadzone=0.15, speed=0.4)

    near = compute_ptz_vector([Detection("person", 0.9, (0.70, 0.5, 0.0, 0.0))], config, 0.5)
    mid = compute_ptz_vector([Detection("person", 0.9, (0.85, 0.5, 0.0, 0.0))], config, 0.5)
    edge = compute_ptz_vector([Detection("person", 0.9, (1.0, 0.0, 0.0, 0.0))], config, 0.5)

    assert near is not None
    assert mid is not None
    assert edge is not None
    assert 0.0 < near.pan < mid.pan < edge.pan
    assert edge.pan == pytest.approx(0.4)
    assert edge.tilt == pytest.approx(0.4)
    assert -1.0 <= edge.pan <= 1.0
    assert -1.0 <= edge.tilt <= 1.0


def test_target_selection_respects_class_confidence_and_finite_boxes() -> None:
    detections = [
        Detection("vehicle", 0.95, (0.9, 0.5, 0.0, 0.0)),
        Detection("person", 0.40, (0.9, 0.5, 0.0, 0.0)),
        Detection("person", math.nan, (0.9, 0.5, 0.0, 0.0)),
        Detection("person", 0.99, (math.nan, 0.5, 0.1, 0.1)),
        Detection("person", 0.80, (0.1, 0.5, 0.0, 0.0)),
    ]

    person_vec = compute_ptz_vector(
        detections,
        PtzTrackerConfig(mode="mimic", target_class="person"),
        confidence_threshold=0.5,
    )
    any_vec = compute_ptz_vector(
        detections,
        PtzTrackerConfig(mode="mimic", target_class="any"),
        confidence_threshold=0.5,
    )
    vehicle_vec = compute_ptz_vector(
        detections,
        PtzTrackerConfig(mode="mimic", target_class="vehicle"),
        confidence_threshold=0.5,
    )

    assert person_vec is not None
    assert person_vec.object_class == "person"
    assert person_vec.pan < 0.0
    assert any_vec is not None
    assert any_vec.object_class == "vehicle"
    assert any_vec.pan > 0.0
    assert vehicle_vec is not None
    assert vehicle_vec.object_class == "vehicle"


def test_mimic_mode_emits_zero_wire_calls_and_enforces_cooldown(
    caplog: pytest.LogCaptureFixture,
) -> None:
    async def scenario() -> None:
        now = 10.0
        client = FakePtzClient()
        tracker = PtzTracker(
            PtzTrackerConfig(
                mode="mimic", deadzone=0.15, speed=0.4, step_ms=250, cooldown_seconds=1.5
            ),
            clock=lambda: now,
        )
        detections = [detection_at(0.9, 0.5)]

        with caplog.at_level(logging.INFO):
            first = await tracker.handle_detections("front-door", detections, 0.5, client)
            now = 11.4
            gated = await tracker.handle_detections("front-door", detections, 0.5, client)
            now = 11.5
            second = await tracker.handle_detections("front-door", detections, 0.5, client)

        assert first is not None
        assert gated is None
        assert second is not None
        assert client.calls == []
        mimic_logs = [
            record.getMessage() for record in caplog.records if "ptz_mimic" in record.getMessage()
        ]
        assert len(mimic_logs) == 2
        assert "source_id=front-door" in mimic_logs[0]
        assert "class=person" in mimic_logs[0]
        assert "step_ms=250" in mimic_logs[0]
        assert "--ptz-mode live" in mimic_logs[0]

    asyncio.run(scenario())


def test_off_mode_is_a_noop() -> None:
    async def scenario() -> None:
        client = FakePtzClient()
        tracker = PtzTracker(PtzTrackerConfig(mode="off"))
        assert (
            await tracker.handle_detections("front-door", [detection_at(0.9, 0.1)], 0.5, client)
            is None
        )
        assert tracker.submit("front-door", [detection_at(0.9, 0.1)], 0.5, client) is False
        assert client.calls == []

    asyncio.run(scenario())


def test_live_mode_runs_bounded_pulse_and_always_stops() -> None:
    async def scenario() -> None:
        now = 20.0
        slept: list[float] = []

        async def fake_sleep(seconds: float) -> None:
            slept.append(seconds)

        client = FakePtzClient()
        tracker = PtzTracker(
            PtzTrackerConfig(
                mode="live", deadzone=0.15, speed=0.4, step_ms=250, cooldown_seconds=1.5
            ),
            clock=lambda: now,
            sleep=fake_sleep,
        )

        result = await tracker.handle_detections(
            "front-door", [detection_at(0.9, 0.5)], 0.5, client
        )

        assert result is not None
        assert slept == [pytest.approx(0.25)]
        assert [call[0] for call in client.calls] == ["capability", "continuous", "stop"]
        assert client.calls[1][1] == "front-door"
        assert float(cast(float, client.calls[1][2])) > 0.0
        assert client.calls[1][3] == 0.0
        assert client.calls[1][4] == 0.0
        assert client.calls[2] == ("stop", "front-door")

        now = 21.0
        assert (
            await tracker.handle_detections("front-door", [detection_at(0.9, 0.5)], 0.5, client)
            is None
        )
        assert len(client.calls) == 3

    asyncio.run(scenario())


def test_live_mode_always_emits_stop_when_cancelled_mid_step() -> None:
    async def scenario() -> None:
        sleep_started = asyncio.Event()
        sleep_unblock = asyncio.Event()

        async def blocking_sleep(_seconds: float) -> None:
            sleep_started.set()
            await sleep_unblock.wait()

        client = FakePtzClient()
        tracker = PtzTracker(
            PtzTrackerConfig(mode="live", step_ms=500),
            clock=lambda: 100.0,
            sleep=blocking_sleep,
        )

        assert tracker.submit("front-door", [detection_at(0.9, 0.5)], 0.5, client) is True
        await asyncio.wait_for(sleep_started.wait(), timeout=1.0)
        # Overlapping detections must be shed while a pulse is already in flight.
        assert tracker.submit("front-door", [detection_at(0.1, 0.5)], 0.5, client) is False

        await tracker.cancel_and_wait()

        assert [call[0] for call in client.calls] == ["capability", "continuous", "stop"]
        assert client.calls[2] == ("stop", "front-door")

    asyncio.run(scenario())


def test_live_mode_serializes_concurrent_handle_detections_without_overlap() -> None:
    async def scenario() -> None:
        sleep_started = asyncio.Event()
        sleep_release = asyncio.Event()

        async def gated_sleep(_seconds: float) -> None:
            sleep_started.set()
            await sleep_release.wait()

        client = FakePtzClient()
        tracker = PtzTracker(
            PtzTrackerConfig(mode="live", step_ms=250, cooldown_seconds=0.5),
            clock=lambda: 50.0,
            sleep=gated_sleep,
        )

        first_task = asyncio.create_task(
            tracker.handle_detections("front-door", [detection_at(0.9, 0.5)], 0.5, client)
        )
        await asyncio.wait_for(sleep_started.wait(), timeout=1.0)
        second_result = await tracker.handle_detections(
            "front-door", [detection_at(0.1, 0.5)], 0.5, client
        )
        sleep_release.set()
        first_result = await first_task

        assert first_result is not None
        assert second_result is None
        assert [call[0] for call in client.calls] == ["capability", "continuous", "stop"]

    asyncio.run(scenario())


def test_live_mode_always_emits_stop_when_continuous_or_sleep_fails() -> None:
    async def scenario() -> None:
        failing_move_client = FakePtzClient(continuous_error=TimeoutError("move timed out"))
        tracker_a = PtzTracker(PtzTrackerConfig(mode="live"), clock=lambda: 1.0)
        assert (
            await tracker_a.handle_detections(
                "front-door", [detection_at(0.9, 0.5)], 0.5, failing_move_client
            )
            is None
        )
        assert [call[0] for call in failing_move_client.calls] == [
            "capability",
            "continuous",
            "stop",
        ]

        async def failing_sleep(_seconds: float) -> None:
            raise RuntimeError("sleep interrupted")

        failing_stop_client = FakePtzClient(stop_error=RuntimeError("stop transport lost"))
        tracker_b = PtzTracker(
            PtzTrackerConfig(mode="live"),
            clock=lambda: 1.0,
            sleep=failing_sleep,
        )
        assert (
            await tracker_b.handle_detections(
                "front-door", [detection_at(0.9, 0.5)], 0.5, failing_stop_client
            )
            is None
        )
        assert [call[0] for call in failing_stop_client.calls] == [
            "capability",
            "continuous",
            "stop",
        ]

    asyncio.run(scenario())


@pytest.mark.parametrize(
    "capability",
    [
        PtzCapabilities(supported=False, continuous=False),
        PtzCapabilities(supported=True, continuous=False),
        PtzCapabilities(supported=False, continuous=True),
    ],
)
def test_live_mode_fails_safely_when_camera_lacks_continuous_ptz(
    capability: PtzCapabilities, caplog: pytest.LogCaptureFixture
) -> None:
    async def scenario() -> None:
        now = 10.0
        client = FakePtzClient(capability=capability)
        tracker = PtzTracker(PtzTrackerConfig(mode="live"), clock=lambda: now)

        with caplog.at_level(logging.WARNING):
            first = await tracker.handle_detections(
                "fixed-cam", [detection_at(0.9, 0.5)], 0.5, client
            )
            now = 20.0
            second = await tracker.handle_detections(
                "fixed-cam", [detection_at(0.9, 0.5)], 0.5, client
            )

        assert first is None
        assert second is None
        assert [call[0] for call in client.calls] == ["capability", "capability"]
        warnings = [
            record.getMessage()
            for record in caplog.records
            if "ptz_live disabled" in record.getMessage()
        ]
        assert len(warnings) == 1

    asyncio.run(scenario())


def test_ptz_tracker_config_accepts_boundaries_and_rejects_invalid_values() -> None:
    low = PtzTrackerConfig(
        mode="mimic",
        deadzone=PTZ_DEADZONE_MIN,
        speed=PTZ_SPEED_MIN,
        step_ms=PTZ_STEP_MS_MIN,
        cooldown_seconds=PTZ_COOLDOWN_SECONDS_MIN,
        target_class="any",
    )
    high = PtzTrackerConfig(
        mode="live",
        deadzone=PTZ_DEADZONE_MAX,
        speed=PTZ_SPEED_MAX,
        step_ms=PTZ_STEP_MS_MAX,
        cooldown_seconds=PTZ_COOLDOWN_SECONDS_MAX,
        target_class="vehicle",
    )
    assert low.deadzone == PTZ_DEADZONE_MIN
    assert high.step_ms == PTZ_STEP_MS_MAX

    with pytest.raises(ValueError, match="PTZ mode"):
        PtzTrackerConfig(mode=cast(PtzMode, "turbo"))
    with pytest.raises(ValueError, match="target class"):
        PtzTrackerConfig(target_class=cast(PtzTargetClass, "cat"))
    with pytest.raises(ValueError, match="deadzone"):
        PtzTrackerConfig(deadzone=0.04)
    with pytest.raises(ValueError, match="deadzone"):
        PtzTrackerConfig(deadzone=0.46)
    with pytest.raises(ValueError, match="speed"):
        PtzTrackerConfig(speed=0.05)
    with pytest.raises(ValueError, match="speed"):
        PtzTrackerConfig(speed=1.1)
    with pytest.raises(ValueError, match="step duration"):
        PtzTrackerConfig(step_ms=49)
    with pytest.raises(ValueError, match="step duration"):
        PtzTrackerConfig(step_ms=1001)
    with pytest.raises(ValueError, match="step duration"):
        PtzTrackerConfig(step_ms=cast(int, True))
    with pytest.raises(ValueError, match="cooldown"):
        PtzTrackerConfig(cooldown_seconds=0.4)
    with pytest.raises(ValueError, match="cooldown"):
        PtzTrackerConfig(cooldown_seconds=30.5)
    with pytest.raises(ValueError, match="deadzone"):
        PtzTrackerConfig(deadzone=math.nan)
