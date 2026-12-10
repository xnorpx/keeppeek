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
struct BoostClock {
    active_stream: Option<BoostStream>,
    stream_origin: Duration,
    stream_offset: Duration,
    last_video_raw: Option<Duration>,
    last_video_mapped: Option<Duration>,
    last_video_received_at: Option<Instant>,
}

impl BoostClock {
    const fn new() -> Self {
        Self {
            active_stream: None,
            stream_origin: Duration::ZERO,
            stream_offset: Duration::ZERO,
            last_video_raw: None,
            last_video_mapped: None,
            last_video_received_at: None,
        }
    }

    fn bridge_step(&self, received_at: Instant) -> Duration {
        self.last_video_received_at
            .map_or(Duration::from_millis(1), |prev| {
                received_at.saturating_duration_since(prev)
            })
            .max(Duration::from_millis(1))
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
        let Some(ts) = timestamp else {
            if is_video {
                self.active_stream = Some(stream);
                self.last_video_received_at = Some(received_at);
            }
            return None;
        };

        let mapped = match self.active_stream {
            None => {
                self.active_stream = Some(stream);
                self.stream_origin = Duration::ZERO;
                self.stream_offset = Duration::ZERO;
                ts
            }
            Some(prev_stream) if prev_stream != stream => {
                let bridge = self.bridge_step(received_at);
                self.active_stream = Some(stream);
                self.stream_origin = ts;
                self.stream_offset = self
                    .last_video_mapped
                    .map_or(ts, |prev| prev.saturating_add(bridge));
                self.stream_offset
            }
            Some(_) => {
                if is_video
                    && (self.stream_origin > Duration::ZERO || self.stream_offset > Duration::ZERO)
                    && self
                        .last_video_raw
                        .is_some_and(|prev| prev.saturating_sub(ts) >= Duration::from_secs(1))
                {
                    let bridge = self.bridge_step(received_at);
                    self.stream_origin = ts;
                    self.stream_offset = self
                        .last_video_mapped
                        .map_or(ts, |prev| prev.saturating_add(bridge));
                }
                if ts >= self.stream_origin {
                    self.stream_offset.saturating_add(ts - self.stream_origin)
                } else {
                    self.stream_offset.saturating_sub(self.stream_origin - ts)
                }
            }
        };

        if is_video {
            self.last_video_raw = Some(ts);
            self.last_video_mapped = Some(self.last_video_mapped.map_or(mapped, |p| p.max(mapped)));
            self.last_video_received_at = Some(received_at);
        }
        Some(mapped)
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
