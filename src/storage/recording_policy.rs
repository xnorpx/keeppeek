use crate::cameras::CameraRecordingMode;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub(super) struct CameraRecordingPolicy {
    mode: CameraRecordingMode,
    event_duration: Duration,
    main_until: Option<Instant>,
    event_main_state: EventMainState,
    boost_clock: BoostClock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoostStream {
    Sub,
    Main,
}

#[derive(Debug, Clone, Copy, Default)]
struct BoostTrackClock {
    active_stream: Option<BoostStream>,
    stream_origin: Duration,
    stream_offset: Duration,
    last_raw: Option<Duration>,
    last_mapped: Option<Duration>,
    last_received_at: Option<Instant>,
}

impl BoostTrackClock {
    // Advance at least 1 ms across stream switches or clock resets so consecutive DTS ticks never collide.
    const MIN_BRIDGE_STEP: Duration = Duration::from_millis(1);
    // Treat backward timestamp drops >= 1 s as clock resets; smaller drops match intra-GOP reorder jitter.
    const BACKWARD_RESET_THRESHOLD: Duration = Duration::from_secs(1);

    const fn new() -> Self {
        Self {
            active_stream: None,
            stream_origin: Duration::ZERO,
            stream_offset: Duration::ZERO,
            last_raw: None,
            last_mapped: None,
            last_received_at: None,
        }
    }

    fn anchor_at(&self, received_at: Instant) -> Option<Duration> {
        let mapped = self.last_mapped?;
        let bridge = self.bridge_step(received_at);
        Some(mapped.saturating_add(bridge))
    }

    fn bridge_step(&self, received_at: Instant) -> Duration {
        self.last_received_at
            .map_or(Self::MIN_BRIDGE_STEP, |prev| {
                received_at.saturating_duration_since(prev)
            })
            .max(Self::MIN_BRIDGE_STEP)
    }

    fn map_timestamp(
        &mut self,
        stream: BoostStream,
        received_at: Instant,
        timestamp: Option<Duration>,
        initial_anchor: Option<Duration>,
    ) -> Option<Duration> {
        let ts = timestamp?;
        let mapped = match self.active_stream {
            None => {
                self.active_stream = Some(stream);
                if let Some(anchor) = initial_anchor {
                    self.stream_origin = ts;
                    self.stream_offset = anchor;
                    anchor
                } else {
                    self.stream_origin = Duration::ZERO;
                    self.stream_offset = Duration::ZERO;
                    ts
                }
            }
            Some(prev_stream) if prev_stream != stream => {
                self.active_stream = Some(stream);
                self.reanchor(ts, received_at)
            }
            Some(_) => {
                if self
                    .last_raw
                    .is_some_and(|prev| prev.saturating_sub(ts) >= Self::BACKWARD_RESET_THRESHOLD)
                {
                    self.reanchor(ts, received_at)
                } else if ts >= self.stream_origin {
                    self.stream_offset.saturating_add(ts - self.stream_origin)
                } else {
                    self.stream_offset.saturating_sub(self.stream_origin - ts)
                }
            }
        };

        self.last_raw = Some(ts);
        self.last_mapped = Some(self.last_mapped.map_or(mapped, |prev| prev.max(mapped)));
        self.last_received_at = Some(received_at);
        Some(mapped)
    }

    fn reanchor(&mut self, raw_ts: Duration, received_at: Instant) -> Duration {
        let bridge = self.bridge_step(received_at);
        self.stream_origin = raw_ts;
        self.stream_offset = self
            .last_mapped
            .map_or(raw_ts, |prev| prev.saturating_add(bridge));
        self.stream_offset
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct BoostClock {
    video: BoostTrackClock,
    audio: BoostTrackClock,
}

impl BoostClock {
    const fn new() -> Self {
        Self {
            video: BoostTrackClock::new(),
            audio: BoostTrackClock::new(),
        }
    }

    fn map_timestamp(
        &mut self,
        source_stream_id: &str,
        is_video: bool,
        received_at: Instant,
        timestamp: Option<Duration>,
    ) -> Option<Duration> {
        let stream = if source_stream_id == "main" {
            BoostStream::Main
        } else {
            BoostStream::Sub
        };
        if is_video {
            self.video
                .map_timestamp(stream, received_at, timestamp, None)
        } else {
            let video_anchor = self.video.anchor_at(received_at);
            self.audio
                .map_timestamp(stream, received_at, timestamp, video_anchor)
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum EventMainState {
    #[default]
    Idle,
    WaitingForKeyframe,
    Recording,
}

pub(super) enum AdmissionDecision {
    Record,
    RecordAs(&'static str),
    Ignore,
}

impl CameraRecordingPolicy {
    pub(super) const fn mode(&self) -> CameraRecordingMode {
        self.mode
    }

    /// Returns a lock-free decision for static non-event modes without mutating policy state.
    pub(super) fn decide_read_only(&self, stream_id: &str) -> Option<AdmissionDecision> {
        match self.mode {
            CameraRecordingMode::Off => Some(AdmissionDecision::Ignore),
            CameraRecordingMode::Sub => Some(if stream_id == "sub" {
                AdmissionDecision::Record
            } else {
                AdmissionDecision::Ignore
            }),
            CameraRecordingMode::Main => Some(if stream_id == "main" {
                AdmissionDecision::Record
            } else {
                AdmissionDecision::Ignore
            }),
            CameraRecordingMode::Both => Some(if matches!(stream_id, "main" | "sub") {
                AdmissionDecision::Record
            } else {
                AdmissionDecision::Ignore
            }),
            CameraRecordingMode::EventBoost | CameraRecordingMode::EventOnly => None,
        }
    }

    pub(super) const fn new(mode: CameraRecordingMode, event_duration: Duration) -> Self {
        Self {
            mode,
            event_duration,
            main_until: None,
            event_main_state: EventMainState::Idle,
            boost_clock: BoostClock::new(),
        }
    }

    pub(super) fn map_boost_timestamp(
        &mut self,
        source_stream_id: &str,
        is_video: bool,
        received_at: Instant,
        timestamp: Option<Duration>,
    ) -> Option<Duration> {
        self.boost_clock
            .map_timestamp(source_stream_id, is_video, received_at, timestamp)
    }

    pub(super) fn note_event(&mut self, now: Instant) {
        if self.mode != CameraRecordingMode::EventBoost {
            return;
        }
        self.main_until = now.checked_add(self.event_duration);
        if self.event_main_state == EventMainState::Idle {
            self.event_main_state = EventMainState::WaitingForKeyframe;
        }
    }

    pub(super) fn decide(
        &mut self,
        stream_id: &str,
        is_video: bool,
        is_video_keyframe: bool,
        now: Instant,
    ) -> AdmissionDecision {
        match (self.mode, stream_id) {
            (CameraRecordingMode::Sub, "sub")
            | (CameraRecordingMode::Main, "main")
            | (CameraRecordingMode::Both, "main" | "sub") => AdmissionDecision::Record,
            (CameraRecordingMode::EventBoost, "main" | "sub") if !is_video => {
                let preferred = if self.event_main_state == EventMainState::Recording {
                    "main"
                } else {
                    "sub"
                };
                if stream_id == preferred {
                    AdmissionDecision::RecordAs("sub")
                } else {
                    AdmissionDecision::Ignore
                }
            }
            (CameraRecordingMode::EventBoost, "main" | "sub") => {
                if self.event_main_state == EventMainState::WaitingForKeyframe
                    && self.main_until.is_none_or(|deadline| now >= deadline)
                {
                    self.event_main_state = EventMainState::Idle;
                    self.main_until = None;
                }
                match self.event_main_state {
                    EventMainState::Idle if stream_id == "sub" => {
                        AdmissionDecision::RecordAs("sub")
                    }
                    EventMainState::WaitingForKeyframe if stream_id == "sub" => {
                        AdmissionDecision::RecordAs("sub")
                    }
                    EventMainState::WaitingForKeyframe
                        if stream_id == "main" && is_video_keyframe =>
                    {
                        self.event_main_state = EventMainState::Recording;
                        AdmissionDecision::RecordAs("sub")
                    }
                    EventMainState::Recording
                        if self.main_until.is_some_and(|deadline| now < deadline)
                            && stream_id == "main" =>
                    {
                        AdmissionDecision::RecordAs("sub")
                    }
                    EventMainState::Recording
                        if stream_id == "sub"
                            && is_video_keyframe
                            && self.main_until.is_none_or(|deadline| now >= deadline) =>
                    {
                        self.event_main_state = EventMainState::Idle;
                        self.main_until = None;
                        AdmissionDecision::RecordAs("sub")
                    }
                    EventMainState::Recording if stream_id == "main" => {
                        AdmissionDecision::RecordAs("sub")
                    }
                    _ => AdmissionDecision::Ignore,
                }
            }
            _ => AdmissionDecision::Ignore,
        }
    }

    pub(super) const fn preferred_audio_stream(&self) -> &'static str {
        match self.mode {
            CameraRecordingMode::Main | CameraRecordingMode::Both => "main",
            CameraRecordingMode::EventBoost
                if matches!(self.event_main_state, EventMainState::Recording) =>
            {
                "main"
            }
            _ => "sub",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boost_clock_isolates_independent_audio_and_video_clocks() {
        let mut clock = BoostClock::new();
        let t0 = Instant::now();

        assert_eq!(
            clock.map_timestamp("sub", true, t0, Some(Duration::ZERO)),
            Some(Duration::ZERO)
        );
        assert_eq!(
            clock.map_timestamp(
                "sub",
                true,
                t0 + Duration::from_secs(10),
                Some(Duration::from_secs(10))
            ),
            Some(Duration::from_secs(10))
        );
        // Independent RTSP audio starting at 500 s must align to video timeline (~10.02 s).
        assert_eq!(
            clock.map_timestamp(
                "sub",
                false,
                t0 + Duration::from_secs(10) + Duration::from_millis(20),
                Some(Duration::from_secs(500)),
            ),
            Some(Duration::from_millis(10_020))
        );
        // Switching to main where video starts at 500 s and audio restarts at 20 ms must not drift.
        assert_eq!(
            clock.map_timestamp(
                "main",
                true,
                t0 + Duration::from_secs(10) + Duration::from_millis(40),
                Some(Duration::from_secs(500)),
            ),
            Some(Duration::from_millis(10_040))
        );
        assert_eq!(
            clock.map_timestamp(
                "main",
                false,
                t0 + Duration::from_secs(10) + Duration::from_millis(60),
                Some(Duration::from_millis(20)),
            ),
            Some(Duration::from_millis(10_060))
        );
    }

    #[test]
    fn boost_clock_none_timestamps_do_not_poison_stream_switches_or_initial_resets() {
        let mut clock = BoostClock::new();
        let t0 = Instant::now();

        assert_eq!(
            clock.map_timestamp("sub", true, t0, Some(Duration::ZERO)),
            Some(Duration::ZERO)
        );
        assert_eq!(
            clock.map_timestamp(
                "sub",
                true,
                t0 + Duration::from_secs(10),
                Some(Duration::from_secs(10))
            ),
            Some(Duration::from_secs(10))
        );
        // Initial-stream backward reset >= 1 s must re-anchor rather than jumping back to 0 s.
        assert_eq!(
            clock.map_timestamp(
                "sub",
                true,
                t0 + Duration::from_secs(10) + Duration::from_millis(40),
                Some(Duration::ZERO),
            ),
            Some(Duration::from_millis(10_040))
        );
        // Same-timestamp None on stream switch must not suppress subsequent main re-anchoring.
        assert_eq!(
            clock.map_timestamp(
                "main",
                true,
                t0 + Duration::from_secs(10) + Duration::from_millis(60),
                None,
            ),
            None
        );
        assert_eq!(
            clock.map_timestamp(
                "main",
                true,
                t0 + Duration::from_secs(10) + Duration::from_millis(80),
                Some(Duration::from_millis(200)),
            ),
            Some(Duration::from_millis(10_080))
        );
    }

    #[test]
    fn boost_clock_enforces_minimum_bridge_step_on_zero_arrival_delta() {
        let mut clock = BoostClock::new();
        let t0 = Instant::now();

        assert_eq!(
            clock.map_timestamp("sub", true, t0, Some(Duration::from_secs(5))),
            Some(Duration::from_secs(5))
        );
        assert_eq!(
            clock.map_timestamp("main", true, t0, Some(Duration::ZERO)),
            Some(Duration::from_millis(5_001))
        );
    }
}
