use crate::storage::segment::RecordingFrame;
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

pub struct ShortTermBuffer {
    chunks: VecDeque<RecordingFrame>,
    max_duration: Duration,
    total_bytes: usize,
    video_keyframes: usize,
}

impl ShortTermBuffer {
    pub const fn new(max_duration: Duration) -> Self {
        Self {
            chunks: VecDeque::new(),
            max_duration,
            total_bytes: 0,
            video_keyframes: 0,
        }
    }

    pub fn push(&mut self, frame: RecordingFrame) {
        if self.push_for_recording(frame) {
            self.evict_expired();
        }
    }

    /// Retain the entire decoding chain until the recorder can deliver the expired prefix.
    pub(super) fn push_for_recording(&mut self, frame: RecordingFrame) -> bool {
        if self.chunks.capacity() == 0 && !self.max_duration.is_zero() {
            let initial_capacity = (self.max_duration.as_secs().min(10) as usize)
                .saturating_mul(32)
                .max(16);
            self.chunks.reserve(initial_capacity);
        }
        let expires = self.chunks.front().is_some_and(|oldest| {
            frame
                .received_at
                .saturating_duration_since(oldest.received_at)
                > self.max_duration
        });
        self.total_bytes += frame.byte_len();
        if frame.is_video_keyframe() {
            self.video_keyframes += 1;
        }
        self.chunks.push_back(frame);
        expires
    }

    fn pop_front_tracked(&mut self) -> Option<RecordingFrame> {
        let frame = self.chunks.pop_front()?;
        self.total_bytes -= frame.byte_len();
        if frame.is_video_keyframe() {
            self.video_keyframes -= 1;
        }
        Some(frame)
    }

    fn evict_expired(&mut self) {
        let Some(newest) = self.chunks.back() else {
            return;
        };
        let Some(cutoff) = newest.received_at.checked_sub(self.max_duration) else {
            return;
        };
        while let Some(oldest) = self.chunks.front() {
            if oldest.received_at < cutoff {
                self.pop_front_tracked();
            } else {
                break;
            }
        }
    }

    fn drain_count_into(&mut self, count: usize, out: &mut Vec<RecordingFrame>) {
        assert!(
            count <= self.chunks.len(),
            "drain count {count} exceeds buffered frames {}",
            self.chunks.len()
        );
        if count == 0 {
            return;
        }
        out.reserve(count);
        for _ in 0..count {
            let frame = self.pop_front_tracked().expect("checked drain count");
            out.push(frame);
        }
        debug_assert!(
            !self.chunks.is_empty() || (self.total_bytes == 0 && self.video_keyframes == 0),
            "empty short-term buffer retained {} bytes / {} keyframes",
            self.total_bytes,
            self.video_keyframes
        );
    }

    fn drain_count(&mut self, count: usize) -> Vec<RecordingFrame> {
        let mut drained = Vec::new();
        self.drain_count_into(count, &mut drained);
        drained
    }

    pub fn drain_before(&mut self, cutoff: Instant) -> Vec<RecordingFrame> {
        let mut drained = Vec::new();
        self.drain_before_into(cutoff, &mut drained);
        drained
    }

    /// Appends frames received strictly before `cutoff` to `out` without clearing existing entries.
    pub fn drain_before_into(&mut self, cutoff: Instant, out: &mut Vec<RecordingFrame>) {
        let expired_count = self
            .chunks
            .iter()
            .take_while(|front| front.received_at < cutoff)
            .count();
        self.drain_count_into(expired_count, out);
    }

    pub(super) fn oldest_received_at(&self) -> Option<Instant> {
        self.chunks.front().map(|front| front.received_at)
    }

    pub(super) fn front_is_video_keyframe(&self) -> bool {
        self.chunks
            .front()
            .is_some_and(RecordingFrame::is_video_keyframe)
    }

    pub(super) fn has_frame_before(&self, cutoff: Instant) -> bool {
        self.chunks
            .front()
            .is_some_and(|oldest| oldest.received_at < cutoff)
    }

    pub(super) fn has_complete_gop_before(&self, cutoff: Instant) -> bool {
        self.has_frame_before(cutoff)
            && self.video_keyframes > usize::from(self.front_is_video_keyframe())
    }

    /// Drains complete GOPs covering the expired prefix by stopping at a closing keyframe.
    #[cfg(test)]
    pub(super) fn drain_completed_gops_before(&mut self, cutoff: Instant) -> Vec<RecordingFrame> {
        let mut drained = Vec::new();
        self.drain_completed_gops_before_into(cutoff, &mut drained);
        drained
    }

    pub(super) fn drain_completed_gops_before_into(
        &mut self,
        cutoff: Instant,
        out: &mut Vec<RecordingFrame>,
    ) {
        let expired_count = self
            .chunks
            .iter()
            .take_while(|front| front.received_at < cutoff)
            .count();
        if expired_count == 0 {
            return;
        }
        let closing_kf = self
            .chunks
            .iter()
            .enumerate()
            .skip(expired_count)
            .find(|(_, frame)| frame.is_video_keyframe())
            .or_else(|| {
                self.chunks
                    .iter()
                    .enumerate()
                    .take(expired_count)
                    .skip(1)
                    .rev()
                    .find(|(_, frame)| frame.is_video_keyframe())
            })
            .map(|(index, _)| index);
        if let Some(end_index) = closing_kf {
            self.drain_count_into(end_index + 1, out);
        }
    }

    /// Drains every completed GOP up to the latest closing keyframe, keeping only the trailing partial GOP.
    #[cfg(test)]
    pub(super) fn drain_completed_gops_all(&mut self) -> Vec<RecordingFrame> {
        let mut drained = Vec::new();
        self.drain_completed_gops_all_into(&mut drained);
        drained
    }

    pub(super) fn drain_completed_gops_all_into(&mut self, out: &mut Vec<RecordingFrame>) {
        let closing_kf = self
            .chunks
            .iter()
            .enumerate()
            .skip(1)
            .rev()
            .find(|(_, frame)| frame.is_video_keyframe())
            .map(|(index, _)| index);
        if let Some(end_index) = closing_kf {
            self.drain_count_into(end_index + 1, out);
        }
    }

    pub(super) fn discard_expired_leading_non_keyframes(&mut self, cutoff: Instant) {
        while let Some(front) = self.chunks.front() {
            if front.received_at < cutoff && !front.is_video_keyframe() {
                self.pop_front_tracked();
            } else {
                break;
            }
        }
    }

    pub fn drain_up_to_last_keyframe_before(&mut self, cutoff: Instant) -> Vec<RecordingFrame> {
        let first_kf = self
            .chunks
            .iter()
            .position(|f| f.is_video_keyframe() && f.received_at < cutoff);

        let Some(start) = first_kf else {
            return Vec::new();
        };

        let last_kf = self
            .chunks
            .iter()
            .enumerate()
            .rev()
            .find(|(_, f)| f.is_video_keyframe() && f.received_at < cutoff)
            .map(|(i, _)| i)
            .unwrap();

        let end = self
            .chunks
            .iter()
            .enumerate()
            .skip(last_kf + 1)
            .find(|(_, f)| f.is_video_keyframe())
            .map(|(i, _)| i)
            .unwrap_or(last_kf + 1);

        for _ in 0..start {
            self.pop_front_tracked();
        }

        self.drain_count(end - start)
    }

    pub fn drain_all(&mut self) -> Vec<RecordingFrame> {
        let mut drained = Vec::new();
        self.drain_all_into(&mut drained);
        drained
    }

    /// Appends all buffered frames to `out` without clearing existing entries.
    pub fn drain_all_into(&mut self, out: &mut Vec<RecordingFrame>) {
        self.total_bytes = 0;
        self.video_keyframes = 0;
        out.reserve(self.chunks.len());
        out.extend(self.chunks.drain(..));
    }

    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    pub const fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    pub fn duration(&self) -> Duration {
        match (self.chunks.front(), self.chunks.back()) {
            (Some(first), Some(last)) => last.received_at.duration_since(first.received_at),
            _ => Duration::ZERO,
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &RecordingFrame> {
        self.chunks.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::frame::{MediaFrame, VideoCodec, VideoFrame};

    fn video_frame(keyframe: bool, at: Instant) -> RecordingFrame {
        RecordingFrame {
            source_rtp: None,
            received_at: at,
            timestamp: None,
            frame: MediaFrame::Video(VideoFrame {
                codec: VideoCodec::H264,
                is_keyframe: keyframe,
                width: 1920,
                height: 1080,
                data: vec![0u8; 500].into(),
            }),
        }
    }

    #[test]
    fn evicts_beyond_max_duration() {
        let mut buf = ShortTermBuffer::new(Duration::from_secs(60));
        let now = Instant::now();

        buf.push(video_frame(true, now - Duration::from_secs(120)));
        buf.push(video_frame(false, now - Duration::from_secs(30)));
        buf.push(video_frame(false, now));

        assert_eq!(buf.len(), 2);
    }

    #[test]
    fn extreme_duration_keeps_frames_without_underflowing_instant() {
        let mut buf = ShortTermBuffer::new(Duration::MAX);

        buf.push(video_frame(true, Instant::now()));

        assert_eq!(buf.len(), 1);
    }

    #[test]
    fn drain_up_to_keyframe() {
        let mut buf = ShortTermBuffer::new(Duration::from_secs(300));
        let now = Instant::now();

        buf.push(video_frame(true, now - Duration::from_secs(100)));
        buf.push(video_frame(false, now - Duration::from_secs(80)));
        buf.push(video_frame(true, now - Duration::from_secs(60)));
        buf.push(video_frame(false, now - Duration::from_secs(40)));
        buf.push(video_frame(false, now));

        let cutoff = now - Duration::from_secs(50);
        let drained = buf.drain_up_to_last_keyframe_before(cutoff);
        assert_eq!(drained.len(), 3);
        assert_eq!(buf.len(), 2);
    }

    #[test]
    fn drain_completed_gops_before_stops_at_closing_keyframe() {
        let mut buf = ShortTermBuffer::new(Duration::from_secs(60));
        let now = Instant::now();
        buf.push_for_recording(video_frame(true, now - Duration::from_secs(90)));
        buf.push_for_recording(video_frame(false, now - Duration::from_secs(89)));
        buf.push_for_recording(video_frame(true, now - Duration::from_secs(80)));
        buf.push_for_recording(video_frame(false, now - Duration::from_secs(79)));
        buf.push_for_recording(video_frame(true, now - Duration::from_secs(55)));
        buf.push_for_recording(video_frame(false, now - Duration::from_secs(54)));

        let cutoff = now - Duration::from_secs(60);
        assert!(buf.has_complete_gop_before(cutoff));
        let drained = buf.drain_completed_gops_before(cutoff);
        assert_eq!(drained.len(), 5);
        assert!(drained.last().unwrap().is_video_keyframe());
        assert_eq!(buf.len(), 1);
        assert_eq!(buf.total_bytes(), 500);
    }

    #[test]
    fn drain_completed_gops_before_skips_partial_single_gop() {
        let mut buf = ShortTermBuffer::new(Duration::from_secs(60));
        let now = Instant::now();
        buf.push_for_recording(video_frame(true, now - Duration::from_secs(90)));
        buf.push_for_recording(video_frame(false, now - Duration::from_secs(89)));

        let cutoff = now - Duration::from_secs(60);
        assert!(!buf.has_complete_gop_before(cutoff));
        assert!(buf.drain_completed_gops_before(cutoff).is_empty());
        assert_eq!(buf.len(), 2);
    }

    #[test]
    fn drain_completed_gops_before_uses_last_expired_keyframe_when_all_expired() {
        let mut buf = ShortTermBuffer::new(Duration::ZERO);
        let now = Instant::now();
        buf.push_for_recording(video_frame(true, now - Duration::from_secs(10)));
        buf.push_for_recording(video_frame(false, now - Duration::from_secs(9)));
        buf.push_for_recording(video_frame(true, now - Duration::from_secs(5)));
        buf.push_for_recording(video_frame(false, now - Duration::from_secs(4)));

        let drained = buf.drain_completed_gops_before(now);
        assert_eq!(drained.len(), 3);
        assert!(drained.last().unwrap().is_video_keyframe());
        assert_eq!(buf.len(), 1);
        assert_eq!(buf.total_bytes(), 500);
    }

    #[test]
    fn drain_completed_gops_all_retains_trailing_partial_gop() {
        let mut buf = ShortTermBuffer::new(Duration::from_secs(120));
        let now = Instant::now();
        buf.push_for_recording(video_frame(true, now - Duration::from_secs(10)));
        buf.push_for_recording(video_frame(false, now - Duration::from_secs(9)));
        buf.push_for_recording(video_frame(true, now - Duration::from_secs(6)));
        buf.push_for_recording(video_frame(false, now - Duration::from_secs(5)));
        buf.push_for_recording(video_frame(false, now - Duration::from_secs(4)));

        let drained = buf.drain_completed_gops_all();
        assert_eq!(drained.len(), 3);
        assert_eq!(buf.len(), 2);
        assert_eq!(buf.total_bytes(), 1_000);
    }
}
