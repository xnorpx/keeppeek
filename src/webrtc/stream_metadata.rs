//! Live camera hints and audio levels for WebUI notifications and the `motion` RTP extension.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::api::proto;
use crate::webrtc::audio::{AudioCodec, decode_g711};

/// Active camera hint bitmask flags tracked per camera.
pub const HINT_MOTION: u16 = 1 << 0;
pub const HINT_PERSON: u16 = 1 << 1;
pub const HINT_VEHICLE: u16 = 1 << 2;
pub const HINT_ANIMAL: u16 = 1 << 3;
pub const HINT_PACKAGE: u16 = 1 << 4;
pub const HINT_LINE_CROSSING: u16 = 1 << 5;
pub const HINT_INTRUSION: u16 = 1 << 6;
pub const HINT_TAMPER: u16 = 1 << 7;
pub const HINT_DOORBELL_PRESS: u16 = 1 << 8;

/// Attenuation level representing digital silence or absent audio per RFC 6464.
pub const AUDIO_LEVEL_SILENCE_DBOV: u8 = 127;
/// Threshold at or below which RMS attenuation counts as active sound.
pub const SOUND_ACTIVITY_THRESHOLD_DBOV: u8 = 55;

const MAX_TRACKED_CAMERAS: usize = 1024;
const HINT_TTL: Duration = Duration::from_secs(15);
const AUDIO_TTL: Duration = Duration::from_secs(2);
const NOTIFICATION_AUDIO_MIN_INTERVAL: Duration = Duration::from_millis(250);
const AUDIO_LEVEL_DELTA_NOTIFY: u8 = 3;

/// Maps a canonical camera event kind onto its metadata bitmask flag.
#[must_use]
pub fn hint_flag_from_kind(kind: &str) -> u16 {
    match kind {
        "motion" => HINT_MOTION,
        "person" => HINT_PERSON,
        "vehicle" => HINT_VEHICLE,
        "animal" => HINT_ANIMAL,
        "package" => HINT_PACKAGE,
        "line_crossing" => HINT_LINE_CROSSING,
        "intrusion" => HINT_INTRUSION,
        "tamper" => HINT_TAMPER,
        "doorbell_press" => HINT_DOORBELL_PRESS,
        _ => 0,
    }
}

/// Converts a hint bitmask into canonical hint names in stable order.
#[must_use]
pub fn hint_flags_to_names(flags: u16) -> Vec<String> {
    let mut names = Vec::new();
    for (bit, name) in [
        (HINT_MOTION, "motion"),
        (HINT_PERSON, "person"),
        (HINT_VEHICLE, "vehicle"),
        (HINT_ANIMAL, "animal"),
        (HINT_PACKAGE, "package"),
        (HINT_LINE_CROSSING, "line_crossing"),
        (HINT_INTRUSION, "intrusion"),
        (HINT_TAMPER, "tamper"),
        (HINT_DOORBELL_PRESS, "doorbell_press"),
    ] {
        if flags & bit != 0 {
            names.push(name.to_owned());
        }
    }
    names
}

/// Computes RFC 6464 RMS attenuation (`0..=127` dBov) and sound-activity flag from signed 16-bit PCM.
#[must_use]
pub fn compute_audio_level_pcm_i16(samples: &[i16]) -> (u8, bool) {
    if samples.is_empty() {
        return (AUDIO_LEVEL_SILENCE_DBOV, false);
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&sample| {
            let value = f64::from(sample);
            value * value
        })
        .sum();
    let rms = (sum_sq / samples.len() as f64).sqrt();
    if rms < 1.0 {
        return (AUDIO_LEVEL_SILENCE_DBOV, false);
    }
    let dbov = (-20.0 * (rms / 32_768.0).log10())
        .round()
        .clamp(0.0, f64::from(AUDIO_LEVEL_SILENCE_DBOV)) as u8;
    (dbov, dbov <= SOUND_ACTIVITY_THRESHOLD_DBOV)
}

/// Computes RFC 6464 RMS attenuation for an encoded G.711 or little-endian PCM frame.
#[must_use]
pub fn compute_audio_level_for_frame(codec: AudioCodec, data: &[u8]) -> Option<(u8, bool)> {
    match codec {
        AudioCodec::G711Alaw | AudioCodec::G711Ulaw => {
            let pcm = decode_g711(codec, data)?;
            let samples: Vec<i16> = pcm
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| i16::from_le_bytes(pair))
                .collect();
            Some(compute_audio_level_pcm_i16(&samples))
        }
        AudioCodec::PcmS16Le => {
            let samples: Vec<i16> = data
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&pair| i16::from_le_bytes(pair))
                .collect();
            Some(compute_audio_level_pcm_i16(&samples))
        }
        AudioCodec::Aac => None,
    }
}

#[derive(Debug, Default)]
struct CameraMetadataState {
    hint_flags: u16,
    hints_updated_at: Option<Instant>,
    motion_object: Option<(super::motion::MotionExtension, Instant)>,
    audio_level_dbov: u8,
    sound_activity: bool,
    audio_updated_at: Option<Instant>,
    last_notified_at: Option<Instant>,
    last_notified_hints: u16,
    last_notified_level: u8,
    last_notified_activity: bool,
}

impl CameraMetadataState {
    fn effective_hints(&self, now: Instant) -> u16 {
        match self.hints_updated_at {
            Some(updated) if now.saturating_duration_since(updated) <= HINT_TTL => self.hint_flags,
            _ => 0,
        }
    }

    fn effective_motion(&self, now: Instant) -> super::motion::MotionExtension {
        let from_object = self.motion_object.and_then(|(ext, updated)| {
            (now.saturating_duration_since(updated) <= HINT_TTL && ext.is_active()).then_some(ext)
        });
        let from_hints = super::motion::hint_flags_to_motion(self.effective_hints(now));
        match (from_object, from_hints) {
            (Some(obj), _) if obj != super::motion::MotionExtension::GENERIC => obj,
            (Some(obj), super::motion::MotionExtension::NONE) => obj,
            (_, hint) => hint,
        }
    }

    fn effective_audio(&self, now: Instant) -> Option<(u8, bool)> {
        let updated = self.audio_updated_at?;
        if now.saturating_duration_since(updated) <= AUDIO_TTL {
            Some((self.audio_level_dbov, self.sound_activity))
        } else {
            None
        }
    }
}

type MetadataNotifier = Arc<dyn Fn(IpAddr) + Send + Sync>;

/// Thread-safe bounded store sharing live camera hints and audio levels across WebRTC and event workers.
#[derive(Clone, Default)]
pub struct LiveMetadataStore {
    inner: Arc<Mutex<HashMap<IpAddr, CameraMetadataState>>>,
    notifier: Arc<Mutex<Option<MetadataNotifier>>>,
}

impl LiveMetadataStore {
    /// Installs a callback invoked whenever effective hints change or a throttled audio update fires.
    pub fn set_notifier(&self, notifier: impl Fn(IpAddr) + Send + Sync + 'static) {
        *self
            .notifier
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(notifier));
    }

    fn notify(&self, ip: IpAddr) {
        let cb = self
            .notifier
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(cb) = cb {
            cb(ip);
        }
    }

    /// Replaces active hint bitmask for a camera. Returns `true` if effective hints changed.
    pub fn set_camera_hints(&self, ip: IpAddr, hint_flags: u16, now: Instant) -> bool {
        let changed = {
            let mut map = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !map.contains_key(&ip) && map.len() >= MAX_TRACKED_CAMERAS {
                return false;
            }
            let state = map.entry(ip).or_default();
            let prev = state.effective_hints(now);
            state.hint_flags = hint_flags;
            state.hints_updated_at = Some(now);
            if prev != hint_flags {
                state.last_notified_at = Some(now);
                state.last_notified_hints = hint_flags;
                true
            } else {
                false
            }
        };
        if changed {
            self.notify(ip);
        }
        changed
    }

    /// Sets or clears one canonical hint kind for a camera. Returns `true` if effective hints changed.
    pub fn record_hint(&self, ip: IpAddr, kind: &str, active: bool, now: Instant) -> bool {
        let bit = hint_flag_from_kind(kind);
        if bit == 0 {
            return false;
        }
        let changed = {
            let mut map = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !map.contains_key(&ip) && map.len() >= MAX_TRACKED_CAMERAS {
                return false;
            }
            let state = map.entry(ip).or_default();
            let prev = state.effective_hints(now);
            let next = if active { prev | bit } else { prev & !bit };
            state.hint_flags = next;
            state.hints_updated_at = Some(now);
            if prev != next {
                state.last_notified_at = Some(now);
                state.last_notified_hints = next;
                true
            } else {
                false
            }
        };
        if changed {
            self.notify(ip);
        }
        changed
    }

    /// Updates the camera's latest RFC 6464 audio level.
    /// Returns `true` when an ephemeral notification should be sent (throttled to ~4 Hz).
    pub fn record_audio_level(
        &self,
        ip: IpAddr,
        level_dbov: u8,
        sound_activity: bool,
        now: Instant,
    ) -> bool {
        let level_dbov = level_dbov.min(AUDIO_LEVEL_SILENCE_DBOV);
        let should_notify = {
            let mut map = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !map.contains_key(&ip) && map.len() >= MAX_TRACKED_CAMERAS {
                return false;
            }
            let state = map.entry(ip).or_default();
            state.audio_level_dbov = level_dbov;
            state.sound_activity = sound_activity;
            state.audio_updated_at = Some(now);

            let activity_edge = sound_activity != state.last_notified_activity;
            let level_changed =
                level_dbov.abs_diff(state.last_notified_level) >= AUDIO_LEVEL_DELTA_NOTIFY;
            let elapsed_ok = state.last_notified_at.is_none_or(|prev| {
                now.saturating_duration_since(prev) >= NOTIFICATION_AUDIO_MIN_INTERVAL
            });
            let hints = state.effective_hints(now);
            let hint_changed = hints != state.last_notified_hints;
            if hint_changed || activity_edge || (level_changed && elapsed_ok) {
                state.last_notified_at = Some(now);
                state.last_notified_hints = hints;
                state.last_notified_level = level_dbov;
                state.last_notified_activity = sound_activity;
                true
            } else {
                false
            }
        };
        if should_notify {
            self.notify(ip);
        }
        should_notify
    }

    /// Clears all cached hints and audio levels for a camera (for example on privacy activation).
    pub fn clear_camera(&self, ip: IpAddr) {
        let existed = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&ip)
            .is_some();
        if existed {
            self.notify(ip);
        }
    }

    /// Records an active or ended detected object class for the 1-byte `motion` RTP extension.
    pub fn record_motion_object(&self, ip: IpAddr, label: &str, active: bool, now: Instant) {
        let mut map = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !map.contains_key(&ip) && map.len() >= MAX_TRACKED_CAMERAS {
            return;
        }
        let state = map.entry(ip).or_default();
        if active {
            let ext = super::motion::MotionExtension::from_label(label)
                .unwrap_or(super::motion::MotionExtension::OTHER);
            state.motion_object = Some((ext, now));
        } else {
            state.motion_object = None;
        }
    }

    /// Returns the fail-closed 4-byte `motion` RTP header extension value for one camera.
    #[must_use]
    pub fn snapshot_motion_for_rtp(
        &self,
        ip: IpAddr,
        privacy_allowed: bool,
        now: Instant,
    ) -> super::motion::MotionExtension {
        if !privacy_allowed {
            return super::motion::MotionExtension::NONE;
        }
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&ip)
            .map_or(super::motion::MotionExtension::NONE, |state| {
                state.effective_motion(now)
            })
    }

    /// Builds a fail-closed ephemeral `LiveStreamMetadata` notification for browser viewers.
    #[must_use]
    pub fn snapshot_for_notification(
        &self,
        ip: IpAddr,
        source_id: &str,
        privacy_allowed: bool,
        now: Instant,
        now_ms: i64,
    ) -> proto::LiveStreamMetadata {
        if !privacy_allowed {
            return proto::LiveStreamMetadata {
                source_id: source_id.to_owned(),
                active_hints: Vec::new(),
                audio_present: false,
                sound_activity: false,
                audio_level_dbov: u32::from(AUDIO_LEVEL_SILENCE_DBOV),
                updated_at_ms: now_ms,
            };
        }
        let (hint_flags, audio) = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&ip)
            .map_or((0, None), |state| {
                (state.effective_hints(now), state.effective_audio(now))
            });
        proto::LiveStreamMetadata {
            source_id: source_id.to_owned(),
            active_hints: hint_flags_to_names(hint_flags),
            audio_present: audio.is_some(),
            sound_activity: audio.is_some_and(|(_, active)| active),
            audio_level_dbov: u32::from(audio.map_or(AUDIO_LEVEL_SILENCE_DBOV, |(level, _)| level)),
            updated_at_ms: now_ms,
        }
    }

    /// Marks the current effective state as notified after a hint-edge push.
    pub fn mark_notified(&self, ip: IpAddr, now: Instant) {
        if let Some(state) = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(&ip)
        {
            state.last_notified_at = Some(now);
            state.last_notified_hints = state.effective_hints(now);
            let audio = state.effective_audio(now);
            state.last_notified_level = audio.map_or(AUDIO_LEVEL_SILENCE_DBOV, |(level, _)| level);
            state.last_notified_activity = audio.is_some_and(|(_, active)| active);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn audio_level_distinguishes_silence_from_loud_signal() {
        assert_eq!(compute_audio_level_pcm_i16(&[0; 160]), (127, false));
        let loud = [16_384_i16; 160];
        let (dbov, active) = compute_audio_level_pcm_i16(&loud);
        assert_eq!(dbov, 6);
        assert!(active);

        let g711_silence =
            compute_audio_level_for_frame(AudioCodec::G711Alaw, &[0xd5; 80]).unwrap();
        assert!(!g711_silence.1);
        assert!(g711_silence.0 >= 60);
    }

    #[test]
    fn store_respects_ttl_and_privacy_fail_closed() {
        let store = LiveMetadataStore::default();
        let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));
        let t0 = Instant::now();

        assert!(store.record_hint(ip, "motion", true, t0));
        assert!(store.record_hint(ip, "person", true, t0));
        assert!(store.record_audio_level(ip, 30, true, t0));

        let active = store.snapshot_for_notification(ip, "cam-1", true, t0, 123);
        assert_eq!(active.active_hints, vec!["motion", "person"]);
        assert!(active.audio_present);
        assert!(active.sound_activity);
        assert_eq!(active.audio_level_dbov, 30);
        assert_eq!(
            store.snapshot_motion_for_rtp(ip, true, t0),
            super::super::motion::MotionExtension(2)
        );

        let denied_notice = store.snapshot_for_notification(ip, "cam-1", false, t0, 123);
        assert!(denied_notice.active_hints.is_empty());
        assert!(!denied_notice.audio_present);
        assert_eq!(denied_notice.audio_level_dbov, 127);
        assert_eq!(
            store.snapshot_motion_for_rtp(ip, false, t0),
            super::super::motion::MotionExtension::NONE
        );

        let after_audio_ttl =
            store.snapshot_for_notification(ip, "cam-1", true, t0 + Duration::from_secs(3), 123);
        assert!(!after_audio_ttl.audio_present);
        assert_eq!(after_audio_ttl.active_hints, vec!["motion", "person"]);

        let after_hint_ttl =
            store.snapshot_for_notification(ip, "cam-1", true, t0 + Duration::from_secs(16), 123);
        assert!(after_hint_ttl.active_hints.is_empty());
        assert_eq!(
            store.snapshot_motion_for_rtp(ip, true, t0 + Duration::from_secs(16)),
            super::super::motion::MotionExtension::NONE
        );

        store.clear_camera(ip);
        let cleared = store.snapshot_for_notification(ip, "cam-1", true, t0, 123);
        assert!(cleared.active_hints.is_empty());
        assert!(!cleared.audio_present);
    }
}
