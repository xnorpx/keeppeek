//! Bounded retention decisions for whole, independently decodable recording intervals.
//!
//! Durations run from the recording interval's exclusive end. Evaluation matches canonical
//! events by exact type and camera or stream identity. Detection metadata never implies motion.
//! Decisions never delete media, override evidence holds, or activate settings.

use crate::storage::metadata::TimelineEvent;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

pub mod settings;

/// Maximum independent rules evaluated for one camera.
pub const MAX_RULES: usize = 16;
/// Maximum canonical event revisions accepted in one recording decision.
pub const MAX_EVENTS: usize = 256;
const MAX_SELECTOR_BYTES: usize = 128;

/// A nonempty half-open UTC interval, measured in integer milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval {
    start_ms: i64,
    end_ms: i64,
}

impl Interval {
    pub const fn start_ms(self) -> i64 {
        self.start_ms
    }

    pub const fn end_ms(self) -> i64 {
        self.end_ms
    }

    pub fn new(start_ms: i64, end_ms: i64) -> Result<Self> {
        if start_ms >= end_ms {
            bail!("retention interval must have a start before its end");
        }
        Ok(Self { start_ms, end_ms })
    }

    const fn overlaps(self, other: Self) -> bool {
        self.start_ms < other.end_ms && other.start_ms < self.end_ms
    }
}

/// Exact canonical event evidence required by a rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum Predicate {
    Continuous,
    Motion,
    /// Event types include canonical labels such as `person` and `package`.
    Event {
        event_type: Box<str>,
    },
}

/// Validated rule. Zero duration disables the rule without falling back to inheritance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawRule")]
pub struct Rule {
    id: Box<str>,
    duration_ms: i64,
    predicate: Predicate,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRule {
    id: Box<str>,
    duration_ms: u64,
    predicate: Predicate,
}

impl TryFrom<RawRule> for Rule {
    type Error = anyhow::Error;

    fn try_from(raw: RawRule) -> Result<Self> {
        Self::new(raw.id, raw.duration_ms, raw.predicate)
    }
}

impl Rule {
    pub fn new(id: impl Into<Box<str>>, duration_ms: u64, predicate: Predicate) -> Result<Self> {
        let id = id.into();
        validate_selector(&id)?;
        if let Predicate::Event { event_type } = &predicate {
            validate_selector(event_type)?;
        }
        let duration_ms = i64::try_from(duration_ms)?;
        Ok(Self {
            id,
            duration_ms,
            predicate,
        })
    }

    fn matches(&self, event: &TimelineEvent) -> bool {
        match &self.predicate {
            Predicate::Continuous => false,
            Predicate::Motion => event.kind == "motion",
            Predicate::Event { event_type } => event.kind == event_type.as_ref(),
        }
    }
}

pub(super) fn validate_selector(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > MAX_SELECTOR_BYTES
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        bail!("retention selectors must contain 1 to 128 ASCII identifier bytes");
    }
    Ok(())
}

/// Immutable rules for one effective camera policy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawPolicy")]
pub struct Policy {
    rules: Box<[Rule]>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPolicy {
    #[serde(default, deserialize_with = "bounded_rules")]
    rules: Vec<Rule>,
}

fn bounded_rules<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<Rule>, D::Error> {
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = Vec<Rule>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("at most 16 retention rules")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut sequence: A,
        ) -> Result<Self::Value, A::Error> {
            let mut rules = Vec::with_capacity(MAX_RULES);
            while let Some(rule) = sequence.next_element()? {
                if rules.len() == MAX_RULES {
                    return Err(serde::de::Error::custom("retention rule limit exceeded"));
                }
                rules.push(rule);
            }
            Ok(rules)
        }
    }
    deserializer.deserialize_seq(Visitor)
}

impl TryFrom<RawPolicy> for Policy {
    type Error = anyhow::Error;

    fn try_from(raw: RawPolicy) -> Result<Self> {
        Self::new(raw.rules)
    }
}

/// One finalized recording interval and its already committed retention obligation.
#[derive(Debug, Clone, Copy)]
pub struct Recording<'a> {
    pub camera_id: &'a str,
    pub stream_id: &'a str,
    pub interval: Interval,
    pub protected: bool,
    pub committed_deadline_ms: Option<i64>,
}

/// A policy decision, independent of storage admission, filesystem ownership, and deletion.
#[derive(Debug, PartialEq, Eq)]
pub struct Decision<'a> {
    pub deadline_ms: Option<i64>,
    pub matching_rules: Vec<&'a str>,
    pub protected: bool,
    pub reason: Reason,
}

/// The obligation that controls the resulting retention decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    MatchingRules,
    CommittedDeadline,
    Protected,
    NoMatchingEvidence,
}

impl Decision<'_> {
    /// Reports policy expiration only. Storage must authorize deletion separately.
    pub fn expired(&self, now_ms: i64) -> bool {
        !self.protected && self.deadline_ms.is_none_or(|deadline| now_ms >= deadline)
    }
}

impl Policy {
    pub(crate) fn requires_event_evidence(&self) -> bool {
        self.rules
            .iter()
            .any(|rule| rule.duration_ms != 0 && rule.predicate != Predicate::Continuous)
    }

    pub fn new(rules: Vec<Rule>) -> Result<Self> {
        if rules.len() > MAX_RULES {
            bail!("retention rule limit exceeded");
        }
        // ponytail: The duplicate-ID scan is bounded to 16 rules; index IDs if that ceiling grows.
        for (index, rule) in rules.iter().enumerate() {
            if rules[..index].iter().any(|previous| previous.id == rule.id) {
                bail!("retention rule IDs must be unique");
            }
        }
        Ok(Self {
            rules: rules.into_boxed_slice(),
        })
    }

    /// Evaluates an immutable snapshot of canonical current event revisions.
    ///
    /// Event types match exactly. Camera events without a stream apply camera-wide, and events
    /// with a stream apply only to that logical stream. Open events extend to the recording end,
    /// and zero-duration pulses cover one millisecond. Invalid or duplicate in-scope revisions
    /// fail instead of fabricating evidence. Existing deadlines can only extend.
    pub fn resolve<'a>(
        &'a self,
        recording: Recording<'_>,
        events: &[TimelineEvent],
    ) -> Result<Decision<'a>> {
        let observations = recording_events(recording, events)?;
        let mut deadline_ms = None;
        let mut matching_rules = Vec::with_capacity(self.rules.len());
        for rule in &self.rules {
            if rule.duration_ms == 0 {
                continue;
            }
            let matches = rule.predicate == Predicate::Continuous
                || observations.iter().any(|(interval, event)| {
                    recording.interval.overlaps(*interval) && rule.matches(event)
                });
            if matches {
                let deadline = recording
                    .interval
                    .end_ms
                    .checked_add(rule.duration_ms)
                    .ok_or_else(|| anyhow::anyhow!("retention deadline exceeds the UTC range"))?;
                deadline_ms =
                    Some(deadline_ms.map_or(deadline, |previous: i64| previous.max(deadline)));
                matching_rules.push(rule.id.as_ref());
            }
        }
        let reason = if recording.protected {
            Reason::Protected
        } else if recording
            .committed_deadline_ms
            .is_some_and(|previous| deadline_ms.is_none_or(|candidate| previous >= candidate))
        {
            Reason::CommittedDeadline
        } else if deadline_ms.is_some() {
            Reason::MatchingRules
        } else {
            Reason::NoMatchingEvidence
        };
        let deadline_ms = deadline_ms
            .into_iter()
            .chain(recording.committed_deadline_ms)
            .max();
        Ok(Decision {
            deadline_ms,
            matching_rules,
            protected: recording.protected,
            reason,
        })
    }
}

fn recording_events<'a>(
    recording: Recording<'_>,
    events: &'a [TimelineEvent],
) -> Result<Vec<(Interval, &'a TimelineEvent)>> {
    if events.len() > MAX_EVENTS {
        bail!("retention event snapshot limit exceeded");
    }
    if recording.camera_id.is_empty() || recording.stream_id.is_empty() {
        bail!("retention requires a stable camera and stream identity");
    }
    let mut observations: Vec<(Interval, &TimelineEvent)> = Vec::with_capacity(events.len());
    for event in events {
        if event.camera_id != recording.camera_id
            || event
                .stream
                .as_deref()
                .is_some_and(|stream| stream != recording.stream_id)
        {
            continue;
        }
        // ponytail: Duplicate checks cover at most 256 entries. Index IDs if that limit grows.
        if event.id.is_empty()
            || observations
                .iter()
                .any(|(_, previous)| previous.id == event.id)
        {
            bail!("retention needs unique canonical current event revisions");
        }
        let end_ms = match event.end_time_ms {
            Some(end) if end < event.start_time_ms => {
                bail!("retention event ends before it starts")
            }
            Some(end) if end == event.start_time_ms => end
                .checked_add(1)
                .ok_or_else(|| anyhow::anyhow!("retention pulse exceeds the UTC range"))?,
            Some(end) => end,
            None if event.start_time_ms >= recording.interval.end_ms => continue,
            None => recording.interval.end_ms,
        };
        observations.push((Interval::new(event.start_time_ms, end_ms)?, event));
    }
    Ok(observations)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::metadata::EventSource;

    fn sample_recording() -> Recording<'static> {
        Recording {
            camera_id: "front",
            stream_id: "main",
            interval: Interval::new(1_000, 11_000).unwrap(),
            protected: false,
            committed_deadline_ms: None,
        }
    }

    fn sample_event(id: &str, kind: &str, start_ms: i64, end_ms: Option<i64>) -> TimelineEvent {
        TimelineEvent {
            id: id.into(),
            revision: 1,
            camera_id: "front".into(),
            stream: None,
            source: EventSource::KeepPeek,
            kind: kind.into(),
            start_time_ms: start_ms,
            end_time_ms: end_ms,
            confidence: None,
            bbox: None,
            bbox_attachment_id: None,
            zone: None,
            text: None,
            payload: None,
            attachments: Vec::new(),
            canonical_attachment_id: None,
            icon_key: kind.into(),
            rejected_icon_key: None,
            thumbnail_filename: None,
            object: None,
            related_objects: Vec::new(),
            scene: None,
        }
    }

    #[test]
    fn half_open_interval_boundaries_and_event_shapes() {
        assert!(Interval::new(1_000, 1_000).is_err());
        assert!(Interval::new(1_001, 1_000).is_err());

        let policy = Policy::new(vec![
            Rule::new("motion", 60_000, Predicate::Motion).unwrap(),
        ])
        .unwrap();
        let rec = sample_recording();

        for (start, end, expected_match) in [
            (0, Some(1_000), false),
            (11_000, Some(12_000), false),
            (0, Some(1_001), true),
            (10_999, Some(12_000), true),
            (999, Some(999), false),
            (1_000, Some(1_000), true),
            (10_999, Some(10_999), true),
            (11_000, Some(11_000), false),
            (500, None, true),
            (10_999, None, true),
            (11_000, None, false),
            (12_000, None, false),
        ] {
            let decision = policy
                .resolve(rec, &[sample_event("evt-1", "motion", start, end)])
                .unwrap();
            assert_eq!(
                decision.deadline_ms.is_some(),
                expected_match,
                "half-open overlap mismatch for [{start}, {end:?})"
            );
            if expected_match {
                assert_eq!(decision.deadline_ms, Some(71_000));
                assert_eq!(decision.matching_rules, vec!["motion"]);
                assert_eq!(decision.reason, Reason::MatchingRules);
            } else {
                assert_eq!(decision.reason, Reason::NoMatchingEvidence);
                assert!(decision.matching_rules.is_empty());
            }
        }

        assert!(
            policy
                .resolve(
                    rec,
                    &[sample_event("bad-order", "motion", 2_000, Some(1_999))]
                )
                .is_err()
        );
        assert!(
            policy
                .resolve(
                    rec,
                    &[sample_event(
                        "pulse-max",
                        "motion",
                        i64::MAX,
                        Some(i64::MAX)
                    )]
                )
                .is_err()
        );
    }

    #[test]
    fn unmatched_vs_protected_and_committed_deadline_selection() {
        let motion_policy = Policy::new(vec![
            Rule::new("motion", 60_000, Predicate::Motion).unwrap(),
        ])
        .unwrap();
        let rec = sample_recording();

        let person_evt = sample_event("e-person", "person", 2_000, Some(3_000));
        let mut other_camera = sample_event("e-cam", "motion", 2_000, Some(3_000));
        other_camera.camera_id = "back".into();
        let mut other_stream = sample_event("e-sub", "motion", 2_000, Some(3_000));
        other_stream.stream = Some("sub".into());

        for unmatched in [person_evt, other_camera, other_stream] {
            let decision = motion_policy.resolve(rec, &[unmatched]).unwrap();
            assert_eq!(decision.reason, Reason::NoMatchingEvidence);
            assert_eq!(decision.deadline_ms, None);
            assert!(decision.expired(11_000));
        }

        let mut exact_stream = sample_event("e-main", "motion", 2_000, Some(3_000));
        exact_stream.stream = Some("main".into());
        assert_eq!(
            motion_policy
                .resolve(rec, &[exact_stream.clone()])
                .unwrap()
                .deadline_ms,
            Some(71_000)
        );

        let mut protected_unmatched = rec;
        protected_unmatched.protected = true;
        let decision = motion_policy.resolve(protected_unmatched, &[]).unwrap();
        assert_eq!(decision.reason, Reason::Protected);
        assert_eq!(decision.deadline_ms, None);
        assert!(!decision.expired(i64::MAX));

        let decision = motion_policy
            .resolve(protected_unmatched, &[exact_stream])
            .unwrap();
        assert_eq!(decision.reason, Reason::Protected);
        assert_eq!(decision.deadline_ms, Some(71_000));
        assert_eq!(decision.matching_rules, vec!["motion"]);
        assert!(!decision.expired(i64::MAX));

        let mut committed = rec;
        committed.committed_deadline_ms = Some(100_000);
        let kept = motion_policy
            .resolve(
                committed,
                &[sample_event("e-m", "motion", 2_000, Some(3_000))],
            )
            .unwrap();
        assert_eq!(kept.reason, Reason::CommittedDeadline);
        assert_eq!(kept.deadline_ms, Some(100_000));
        assert!(!kept.expired(99_999));
        assert!(kept.expired(100_000));

        committed.committed_deadline_ms = Some(50_000);
        let extended = motion_policy
            .resolve(
                committed,
                &[sample_event("e-m", "motion", 2_000, Some(3_000))],
            )
            .unwrap();
        assert_eq!(extended.reason, Reason::MatchingRules);
        assert_eq!(extended.deadline_ms, Some(71_000));
    }

    #[test]
    fn rule_precedence_zero_disable_and_input_bounds() {
        let disabled = Policy::new(vec![
            Rule::new("continuous", 0, Predicate::Continuous).unwrap(),
            Rule::new("motion", 0, Predicate::Motion).unwrap(),
        ])
        .unwrap();
        assert!(!disabled.requires_event_evidence());
        let decision = disabled
            .resolve(
                sample_recording(),
                &[sample_event("e1", "motion", 2_000, Some(3_000))],
            )
            .unwrap();
        assert_eq!(decision.reason, Reason::NoMatchingEvidence);
        assert!(decision.matching_rules.is_empty());

        let short = Rule::new("continuous", 10_000, Predicate::Continuous).unwrap();
        let long = Rule::new(
            "person",
            90_000,
            Predicate::Event {
                event_type: "person".into(),
            },
        )
        .unwrap();
        let events = [sample_event("p1", "person", 5_000, Some(6_000))];
        for rules in [vec![short.clone(), long.clone()], vec![long, short]] {
            let policy = Policy::new(rules).unwrap();
            assert!(policy.requires_event_evidence());
            let decision = policy.resolve(sample_recording(), &events).unwrap();
            assert_eq!(decision.deadline_ms, Some(101_000));
            assert_eq!(decision.matching_rules.len(), 2);
        }

        let dup = sample_event("dup", "motion", 2_000, Some(3_000));
        let policy =
            Policy::new(vec![Rule::new("motion", 1_000, Predicate::Motion).unwrap()]).unwrap();
        assert!(
            policy
                .resolve(sample_recording(), &[dup.clone(), dup])
                .is_err()
        );
        assert!(
            policy
                .resolve(
                    sample_recording(),
                    &[sample_event("", "motion", 2_000, Some(3_000))]
                )
                .is_err()
        );
        let mut missing_stream = sample_recording();
        missing_stream.stream_id = "";
        assert!(policy.resolve(missing_stream, &[]).is_err());

        let too_many_events: Vec<_> = (0..=MAX_EVENTS)
            .map(|i| sample_event(&format!("e-{i}"), "motion", 2_000, Some(3_000)))
            .collect();
        assert!(
            policy
                .resolve(sample_recording(), &too_many_events)
                .is_err()
        );

        let mut overflow_rec = sample_recording();
        overflow_rec.interval = Interval::new(i64::MAX - 10, i64::MAX).unwrap();
        let continuous = Policy::new(vec![
            Rule::new("continuous", 1, Predicate::Continuous).unwrap(),
        ])
        .unwrap();
        assert!(continuous.resolve(overflow_rec, &[]).is_err());
    }
}
