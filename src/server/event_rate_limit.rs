//! Bounded token-bucket rate limiters protecting KeepPeek NVR from runaway event producers.

use crate::webrtc::SessionId;
use std::{
    collections::HashMap,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

/// Steady-state metadata `PublishEvent` rate per `(session, camera)`.
pub(super) const PUBLISH_EVENT_SOURCE_RATE_PER_SEC: f64 = 5.0;
/// Burst allowance for metadata `PublishEvent` per `(session, camera)`.
pub(super) const PUBLISH_EVENT_SOURCE_BURST: f64 = 30.0;
/// Steady-state metadata `PublishEvent` rate across one session.
pub(super) const PUBLISH_EVENT_SESSION_RATE_PER_SEC: f64 = 50.0;
/// Burst allowance for metadata `PublishEvent` across one session.
pub(super) const PUBLISH_EVENT_SESSION_BURST: f64 = 100.0;

/// Steady-state JPEG `StartEventPublication` rate per `(session, camera)` (1 per 5 seconds).
pub(super) const IMAGE_PUBLICATION_SOURCE_RATE_PER_SEC: f64 = 0.2;
/// Burst allowance for JPEG `StartEventPublication` per `(session, camera)`.
pub(super) const IMAGE_PUBLICATION_SOURCE_BURST: f64 = 25.0;
/// Steady-state JPEG `StartEventPublication` rate across one session.
pub(super) const IMAGE_PUBLICATION_SESSION_RATE_PER_SEC: f64 = 4.0;
/// Burst allowance for JPEG `StartEventPublication` across one session.
pub(super) const IMAGE_PUBLICATION_SESSION_BURST: f64 = 30.0;

const MAX_TRACKED_SOURCES_PER_SESSION: usize = 256;
const STALE_BUCKET_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, Debug)]
struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

impl TokenBucket {
    const fn new(capacity: f64, now: Instant) -> Self {
        Self {
            tokens: capacity,
            last_refill: now,
        }
    }

    fn refill(&mut self, rate_per_sec: f64, capacity: f64, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        self.tokens = elapsed.mul_add(rate_per_sec, self.tokens).min(capacity);
        self.last_refill = now;
    }
}

#[derive(Debug)]
struct SessionBuckets {
    publish_session: TokenBucket,
    image_session: TokenBucket,
    publish_sources: HashMap<String, TokenBucket>,
    image_sources: HashMap<String, TokenBucket>,
}

impl SessionBuckets {
    fn new(now: Instant) -> Self {
        Self {
            publish_session: TokenBucket::new(PUBLISH_EVENT_SESSION_BURST, now),
            image_session: TokenBucket::new(IMAGE_PUBLICATION_SESSION_BURST, now),
            publish_sources: HashMap::new(),
            image_sources: HashMap::new(),
        }
    }

    fn evict_stale_publish(&mut self, now: Instant) {
        self.publish_sources.retain(|_, bucket| {
            now.saturating_duration_since(bucket.last_refill) < STALE_BUCKET_TTL
        });
    }

    fn evict_stale_image(&mut self, now: Instant) {
        self.image_sources.retain(|_, bucket| {
            now.saturating_duration_since(bucket.last_refill) < STALE_BUCKET_TTL
        });
    }

    fn take_publish(&mut self, source_id: &str, now: Instant) -> bool {
        if !self.publish_sources.contains_key(source_id)
            && self.publish_sources.len() >= MAX_TRACKED_SOURCES_PER_SESSION
        {
            self.evict_stale_publish(now);
            if self.publish_sources.len() >= MAX_TRACKED_SOURCES_PER_SESSION {
                return false;
            }
        }
        self.publish_session.refill(
            PUBLISH_EVENT_SESSION_RATE_PER_SEC,
            PUBLISH_EVENT_SESSION_BURST,
            now,
        );
        let source_bucket = self
            .publish_sources
            .entry(source_id.to_owned())
            .or_insert_with(|| TokenBucket::new(PUBLISH_EVENT_SOURCE_BURST, now));
        source_bucket.refill(
            PUBLISH_EVENT_SOURCE_RATE_PER_SEC,
            PUBLISH_EVENT_SOURCE_BURST,
            now,
        );
        if self.publish_session.tokens >= 1.0 && source_bucket.tokens >= 1.0 {
            self.publish_session.tokens -= 1.0;
            source_bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    fn take_image(&mut self, source_id: &str, now: Instant) -> bool {
        if !self.image_sources.contains_key(source_id)
            && self.image_sources.len() >= MAX_TRACKED_SOURCES_PER_SESSION
        {
            self.evict_stale_image(now);
            if self.image_sources.len() >= MAX_TRACKED_SOURCES_PER_SESSION {
                return false;
            }
        }
        self.image_session.refill(
            IMAGE_PUBLICATION_SESSION_RATE_PER_SEC,
            IMAGE_PUBLICATION_SESSION_BURST,
            now,
        );
        let source_bucket = self
            .image_sources
            .entry(source_id.to_owned())
            .or_insert_with(|| TokenBucket::new(IMAGE_PUBLICATION_SOURCE_BURST, now));
        source_bucket.refill(
            IMAGE_PUBLICATION_SOURCE_RATE_PER_SEC,
            IMAGE_PUBLICATION_SOURCE_BURST,
            now,
        );
        if self.image_session.tokens >= 1.0 && source_bucket.tokens >= 1.0 {
            self.image_session.tokens -= 1.0;
            source_bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// Snapshot of event ingestion admission and rate-limit counters for Prometheus export.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct MetricsSnapshot {
    pub(super) publish_events_accepted: u64,
    pub(super) publish_events_rate_limited: u64,
    pub(super) event_publication_rate_limited: u64,
}

/// Thread-safe registry tracking per-session and per-camera event/image token buckets.
#[derive(Default)]
pub(super) struct Registry {
    sessions: Mutex<HashMap<SessionId, SessionBuckets>>,
    publish_events_accepted: AtomicU64,
    publish_events_rate_limited: AtomicU64,
    event_publication_rate_limited: AtomicU64,
    #[cfg(test)]
    fixed_now: Mutex<Option<Instant>>,
}

impl Registry {
    fn now(&self) -> Instant {
        #[cfg(test)]
        {
            let fixed = *self
                .fixed_now
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(fixed) = fixed {
                return fixed;
            }
        }
        #[cfg(not(test))]
        let _ = self;
        Instant::now()
    }

    #[cfg(test)]
    pub(super) fn set_now_for_tests(&self, now: Option<Instant>) {
        *self
            .fixed_now
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = now;
    }

    pub(super) fn check_publish_event(&self, session_id: SessionId, source_id: &str) -> bool {
        self.check_publish_event_at(session_id, source_id, self.now())
    }

    fn check_publish_event_at(&self, session_id: SessionId, source_id: &str, now: Instant) -> bool {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let allowed = sessions
            .entry(session_id)
            .or_insert_with(|| SessionBuckets::new(now))
            .take_publish(source_id, now);
        if !allowed {
            self.publish_events_rate_limited
                .fetch_add(1, Ordering::Relaxed);
        }
        allowed
    }

    pub(super) fn record_publish_event_accepted(&self) {
        self.publish_events_accepted.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn check_image_publication(&self, session_id: SessionId, source_id: &str) -> bool {
        self.check_image_publication_at(session_id, source_id, self.now())
    }

    fn check_image_publication_at(
        &self,
        session_id: SessionId,
        source_id: &str,
        now: Instant,
    ) -> bool {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let allowed = sessions
            .entry(session_id)
            .or_insert_with(|| SessionBuckets::new(now))
            .take_image(source_id, now);
        if !allowed {
            self.event_publication_rate_limited
                .fetch_add(1, Ordering::Relaxed);
        }
        allowed
    }

    pub(super) fn close_session(&self, session_id: SessionId) {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&session_id);
    }

    pub(super) fn metrics_snapshot(&self) -> MetricsSnapshot {
        MetricsSnapshot {
            publish_events_accepted: self.publish_events_accepted.load(Ordering::Relaxed),
            publish_events_rate_limited: self.publish_events_rate_limited.load(Ordering::Relaxed),
            event_publication_rate_limited: self
                .event_publication_rate_limited
                .load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_event_bucket_bursts_isolates_sources_and_refills() {
        let registry = Registry::default();
        let session = SessionId::from_u64(1);
        let start = Instant::now();

        for _ in 0..(PUBLISH_EVENT_SOURCE_BURST as usize) {
            assert!(registry.check_publish_event_at(session, "front-door", start));
        }
        assert!(!registry.check_publish_event_at(session, "front-door", start));
        // Another camera on the same session retains its own bucket.
        assert!(registry.check_publish_event_at(session, "backyard", start));

        // 200ms refills 1 token at 5/sec.
        let later = start + Duration::from_millis(200);
        assert!(registry.check_publish_event_at(session, "front-door", later));
        assert!(!registry.check_publish_event_at(session, "front-door", later));
        assert_eq!(registry.metrics_snapshot().publish_events_rate_limited, 2);
    }

    #[test]
    fn image_publication_bucket_enforces_one_per_five_seconds_and_clears_on_close() {
        let registry = Registry::default();
        let session = SessionId::from_u64(7);
        let start = Instant::now();

        for _ in 0..(IMAGE_PUBLICATION_SOURCE_BURST as usize) {
            assert!(registry.check_image_publication_at(session, "porch", start));
        }
        assert!(!registry.check_image_publication_at(session, "porch", start));
        assert!(!registry.check_image_publication_at(
            session,
            "porch",
            start + Duration::from_secs(4)
        ));
        assert!(registry.check_image_publication_at(
            session,
            "porch",
            start + Duration::from_secs(5)
        ));
        assert_eq!(
            registry.metrics_snapshot().event_publication_rate_limited,
            2
        );

        registry.close_session(session);
        assert!(registry.sessions.lock().unwrap().is_empty());
        assert!(registry.check_image_publication_at(
            session,
            "porch",
            start + Duration::from_secs(5)
        ));
    }

    #[test]
    fn noisy_camera_does_not_drain_shared_session_bucket() {
        let registry = Registry::default();
        let session = SessionId::from_u64(42);
        let start = Instant::now();

        for _ in 0..(PUBLISH_EVENT_SOURCE_BURST as usize) {
            assert!(registry.check_publish_event_at(session, "noisy", start));
        }
        // Hammering past the per-camera burst must NOT consume the session bucket.
        for _ in 0..200 {
            assert!(!registry.check_publish_event_at(session, "noisy", start));
        }
        let remaining_session = registry.sessions.lock().unwrap()[&session]
            .publish_session
            .tokens;
        assert_eq!(
            remaining_session,
            PUBLISH_EVENT_SESSION_BURST - PUBLISH_EVENT_SOURCE_BURST
        );
        assert!(registry.check_publish_event_at(session, "quiet", start));
    }
}
