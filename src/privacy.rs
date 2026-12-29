pub use keeppeek_media_core::privacy::*;

use chrono::{DateTime, Utc};

pub(crate) fn observed_profile_policy(
    privacy: &PrivacyRegistry,
    source: &str,
    instant: DateTime<Utc>,
    recording_mode: crate::cameras::CameraRecordingMode,
    selected: Option<&crate::profiles::CameraProfileOverride>,
) -> anyhow::Result<crate::profiles::EffectiveCameraPolicy> {
    let (scheduled, held) = privacy.scheduled_and_held_privacy(source, instant)?;
    let mut observed = selected.cloned().unwrap_or_default();
    // A failed transition can retain the previous profile restriction. The schedule still has precedence.
    observed.privacy_enforced = if held {
        Some(true)
    } else {
        observed.privacy_enforced.filter(|active| !active)
    };
    Ok(crate::profiles::resolve_camera_policy(
        &crate::profiles::BaseCameraPolicy {
            available: true,
            recording_mode,
            privacy_enforced: scheduled,
            notifications_enabled: true,
        },
        Some(&observed),
    ))
}
