//! Completes journaled recording retention through pinned-root removal receipts.

use super::{Manager, Publication, Reply, Request, VolumeHealth, VolumeState};
use crate::storage::catalog::locations::recordings::{Action, Job, Reason};
use std::time::{Duration, Instant};

pub(super) const PRIORITY_OPERATIONS_MAX: usize = 64;
pub(super) const PRESSURE_BACKOFF_BASE: Duration = Duration::from_secs(2);
const PRESSURE_BACKOFF_MAX: Duration = Duration::from_secs(60);
pub(super) const THUMBNAIL_HYSTERESIS_MAX_BYTES: u64 = 128 * 1024 * 1024;

const _: () = {
    assert!(PRESSURE_BACKOFF_BASE.as_secs() > 0);
    assert!(PRESSURE_BACKOFF_BASE.as_secs() <= PRESSURE_BACKOFF_MAX.as_secs());
    assert!(THUMBNAIL_HYSTERESIS_MAX_BYTES > 0);
};

pub(super) fn thumbnail_hysteresis_bytes(capacity_bytes: u64) -> u64 {
    (capacity_bytes / 10).min(THUMBNAIL_HYSTERESIS_MAX_BYTES)
}

pub(super) struct PressureInspectionGuard<'a> {
    manager: &'a Manager,
    volume_id: super::super::VolumeId,
}

impl Drop for PressureInspectionGuard<'_> {
    fn drop(&mut self) {
        self.manager
            .inner
            .pressure_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .in_flight
            .remove(&self.volume_id);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RetirementStep {
    NotFound,
    Completed {
        follow_up: Option<String>,
        reason: Reason,
        bytes_removed: u64,
    },
    Deferred,
}

fn serves_recordings(volume: &super::super::Volume) -> bool {
    volume.roles.iter().any(|role| {
        matches!(
            role,
            super::super::VolumeRole::Active | super::super::VolumeRole::Archive
        )
    })
}

fn is_thumbnail_only(volume: &super::super::Volume) -> bool {
    !serves_recordings(volume) && volume.roles.contains(&super::super::VolumeRole::Thumbnail)
}

fn proactive_pressure_runway_bytes(
    volume: &super::super::Volume,
    safety_target: Option<super::SafetyRetentionTarget>,
) -> u64 {
    // Non-recording volumes sharing a filesystem must not trigger recording runway checks above their floor.
    if !serves_recordings(volume) {
        return 0;
    }
    let warning_free_bytes = safety_target.map_or(volume.warning_free_bytes, |target| {
        volume.warning_free_bytes.max(target.recovery_free_bytes)
    });
    warning_free_bytes.saturating_sub(volume.minimum_free_bytes.max(volume.critical_free_bytes))
}

impl Manager {
    pub(crate) fn attach_safety_health(
        &self,
        safety: crate::storage::safety::StorageSafetyHealthRegistry,
    ) {
        let _ = self.inner.safety_health.set(safety);
    }

    pub(super) fn safety_health(
        &self,
    ) -> Option<&crate::storage::safety::StorageSafetyHealthRegistry> {
        self.inner.safety_health.get()
    }

    pub(crate) fn request_safety_retention(&self, target: super::SafetyRetentionTarget) {
        *self
            .inner
            .safety_retention_target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(target);
        self.inner
            .rescan_requested
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(crate) fn clear_safety_retention_target(&self) {
        *self
            .inner
            .safety_retention_target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub(super) fn safety_retention_target(&self) -> Option<super::SafetyRetentionTarget> {
        *self
            .inner
            .safety_retention_target
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn exceeds_safety_archive_target(
        &self,
        volume: &super::super::Volume,
        observation_owned_bytes: u64,
        tracked_bytes: u64,
        safety_target: Option<super::SafetyRetentionTarget>,
    ) -> anyhow::Result<bool> {
        let Some(archive_target) = safety_target.and_then(|target| target.archive_target_bytes)
        else {
            return Ok(false);
        };
        if !serves_recordings(volume) || observation_owned_bytes == 0 {
            return Ok(false);
        }
        let other_ids: Vec<_> = self
            .inner
            .configuration
            .volumes
            .iter()
            .filter(|candidate| candidate.id != volume.id && serves_recordings(candidate))
            .map(|candidate| candidate.id.clone())
            .collect();
        let mut total_owned = observation_owned_bytes;
        if !other_ids.is_empty() {
            for candidate in self.inner.observations(&other_ids)? {
                total_owned = total_owned.saturating_add(candidate.owned_bytes);
            }
        }
        Ok(total_owned.saturating_add(tracked_bytes) > archive_target)
    }

    pub(crate) fn queue_recording_expiry(
        &self,
        id: &super::super::VolumeId,
        recording_id: &str,
    ) -> anyhow::Result<()> {
        let volume = self
            .inner
            .configuration
            .volumes
            .iter()
            .find(|volume| volume.id == *id)
            .ok_or_else(|| anyhow::anyhow!("expiry volume is not configured"))?;
        if !matches!(volume.state, VolumeState::Enabled | VolumeState::Draining) {
            return Ok(());
        }
        let observations = self.inner.observations(std::slice::from_ref(id))?;
        if observations
            .first()
            .is_none_or(|volume| volume.health != VolumeHealth::Online)
        {
            return Ok(());
        }
        if let Reply::RecordingRetirement(Some(job)) =
            self.inner
                .catalog
                .volume_location(Request::RecordingRetention(Action::Expire {
                    volume: id.to_string(),
                    recording_id: recording_id.into(),
                }))?
        {
            self.push_priority_operation(job.operation);
        }
        Ok(())
    }

    pub(super) fn push_priority_operation(&self, operation: String) {
        let mut queue = self
            .inner
            .priority_operations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !queue.iter().any(|existing| existing == &operation)
            && queue.len() < PRIORITY_OPERATIONS_MAX
        {
            queue.push_back(operation);
        }
        self.inner
            .rescan_requested
            .store(true, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn take_priority_operations(&self) -> Vec<String> {
        self.inner
            .priority_operations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    pub(super) fn collect_priority_retirements(&self) -> Vec<String> {
        let mut operations = Vec::new();
        for volume in &self.inner.configuration.volumes {
            match self.inspect_volume_retention(&volume.id, 0, false) {
                Ok(Some(operation)) => operations.push(operation),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(volume = %volume.id, %error, "volume pressure inspection deferred");
                }
            }
        }
        operations
    }

    fn record_pressure_demand(
        &self,
        id: &super::super::VolumeId,
        required_bytes: u64,
    ) -> (u64, u64) {
        let mut demand = self
            .inner
            .pressure_demand_bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if required_bytes > 0 {
            demand.next_generation = demand.next_generation.wrapping_add(1);
            let generation = demand.next_generation;
            let entry = demand.volumes.entry(id.clone()).or_insert((0, generation));
            entry.0 = entry.0.max(required_bytes);
            entry.1 = generation;
            return *entry;
        }
        demand
            .volumes
            .get(id)
            .copied()
            .unwrap_or((0, demand.next_generation))
    }

    fn clear_pressure_demand(&self, id: &super::super::VolumeId) {
        self.inner
            .pressure_demand_bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .volumes
            .remove(id);
    }

    fn clear_pressure_demand_if(&self, id: &super::super::VolumeId, generation: u64) {
        let mut demand = self
            .inner
            .pressure_demand_bytes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if demand
            .volumes
            .get(id)
            .is_some_and(|&(_, current)| current == generation)
        {
            demand.volumes.remove(id);
        }
    }

    pub(super) fn queue_recording_retention(
        &self,
        id: &super::super::VolumeId,
        required_bytes: u64,
    ) -> anyhow::Result<Option<String>> {
        self.inspect_volume_retention(id, required_bytes, true)
    }

    pub(super) fn try_acquire_pressure_inspection(
        &self,
        id: &super::super::VolumeId,
        now: Instant,
    ) -> Option<PressureInspectionGuard<'_>> {
        let mut control = self
            .inner
            .pressure_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if control.in_flight.contains(id) {
            return None;
        }
        if control
            .backoff
            .get(id)
            .is_some_and(|&(_, retry_after)| now < retry_after)
        {
            return None;
        }
        control.in_flight.insert(id.clone());
        Some(PressureInspectionGuard {
            manager: self,
            volume_id: id.clone(),
        })
    }

    pub(super) fn record_pressure_outcome(
        &self,
        id: &super::super::VolumeId,
        result: &anyhow::Result<Option<String>>,
        now: Instant,
    ) {
        let mut control = self
            .inner
            .pressure_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match result {
            Ok(_) => {
                control.backoff.remove(id);
            }
            Err(error) if error.is::<crate::storage::catalog::locations::UnconfirmedOutcome>() => {
                let attempts = control
                    .backoff
                    .get(id)
                    .map_or(1, |&(prev, _)| prev.saturating_add(1));
                let shift = attempts.saturating_sub(1).min(5);
                let delay = PRESSURE_BACKOFF_BASE
                    .saturating_mul(1 << shift)
                    .min(PRESSURE_BACKOFF_MAX);
                control.backoff.insert(id.clone(), (attempts, now + delay));
            }
            Err(_) => {}
        }
    }

    pub(super) fn thumbnail_hysteresis_active(&self, id: &super::super::VolumeId) -> bool {
        self.inner
            .pressure_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .thumbnail_hysteresis_active
            .contains(id)
    }

    fn set_thumbnail_hysteresis(&self, id: &super::super::VolumeId, active: bool) {
        let mut control = self
            .inner
            .pressure_control
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if active {
            control.thumbnail_hysteresis_active.insert(id.clone());
        } else {
            control.thumbnail_hysteresis_active.remove(id);
        }
    }

    #[cfg(test)]
    pub(super) fn inspect_volume_retention_with_simulated_capacity_for_test(
        &self,
        id: &super::super::VolumeId,
        capacity_bytes: u64,
        over_cap: bool,
    ) {
        let floor = capacity_bytes.saturating_sub(thumbnail_hysteresis_bytes(capacity_bytes));
        let active = over_cap || (self.thumbnail_hysteresis_active(id) && capacity_bytes > floor);
        self.set_thumbnail_hysteresis(id, active);
    }

    pub(super) fn inspect_volume_retention(
        &self,
        id: &super::super::VolumeId,
        required_bytes: u64,
        notify_worker: bool,
    ) -> anyhow::Result<Option<String>> {
        // Record valid demand before single-flight coalescing so a concurrent scan cannot lose it.
        if required_bytes > 0
            && let Some(volume) = self
                .inner
                .configuration
                .volumes
                .iter()
                .find(|volume| volume.id == *id)
            && matches!(volume.state, VolumeState::Enabled | VolumeState::Draining)
            && volume
                .capacity_bytes
                .is_none_or(|cap| required_bytes <= cap)
        {
            let _ = self.record_pressure_demand(id, required_bytes);
            if notify_worker {
                self.inner
                    .rescan_requested
                    .store(true, std::sync::atomic::Ordering::Release);
            }
        }
        let Some(_guard) = self.try_acquire_pressure_inspection(id, Instant::now()) else {
            return Ok(None);
        };
        let result = self.inspect_volume_retention_inner(id, required_bytes, notify_worker);
        self.record_pressure_outcome(id, &result, Instant::now());
        result
    }

    fn evaluate_thumbnail_capacity_pressure(
        &self,
        id: &super::super::VolumeId,
        capacity_bytes: Option<u64>,
        owned_bytes: u64,
        tracked: u64,
    ) -> bool {
        capacity_bytes.is_some_and(|cap| {
            let over_cap = owned_bytes.saturating_add(tracked) > cap;
            let hysteresis_floor = cap.saturating_sub(thumbnail_hysteresis_bytes(cap));
            if over_cap {
                self.set_thumbnail_hysteresis(id, true);
                true
            } else if self.thumbnail_hysteresis_active(id) && owned_bytes > hysteresis_floor {
                true
            } else {
                self.set_thumbnail_hysteresis(id, false);
                false
            }
        })
    }

    fn inspect_volume_retention_inner(
        &self,
        id: &super::super::VolumeId,
        required_bytes: u64,
        notify_worker: bool,
    ) -> anyhow::Result<Option<String>> {
        let volume = self
            .inner
            .configuration
            .volumes
            .iter()
            .find(|volume| volume.id == *id)
            .ok_or_else(|| anyhow::anyhow!("retention volume is not configured"))?;
        if !matches!(volume.state, VolumeState::Enabled | VolumeState::Draining) {
            self.clear_pressure_demand(id);
            self.set_thumbnail_hysteresis(id, false);
            return Ok(None);
        }
        if volume
            .capacity_bytes
            .is_some_and(|cap| required_bytes > cap)
        {
            return Ok(None);
        }
        let observations = self.inner.observations(std::slice::from_ref(id))?;
        let observation = observations.first().expect("configured volume observation");
        if observation.health != VolumeHealth::Online {
            return Ok(None);
        }
        let floor = volume.minimum_free_bytes.max(volume.critical_free_bytes);
        let max_reclaimable = observation
            .available_bytes
            .saturating_add(observation.owned_bytes)
            .saturating_sub(floor);
        if required_bytes > max_reclaimable {
            return Ok(None);
        }
        let safety_target = self.safety_retention_target();
        let (tracked, generation) = self.record_pressure_demand(id, required_bytes);
        let disk_required = tracked.max(proactive_pressure_runway_bytes(volume, safety_target));
        let thumbnail_only = is_thumbnail_only(volume);
        let thumbnail_over_target = thumbnail_only
            && self.evaluate_thumbnail_capacity_pressure(
                id,
                volume.capacity_bytes,
                observation.owned_bytes,
                tracked,
            );
        let reason = if thumbnail_over_target
            || (!thumbnail_only
                && volume
                    .capacity_bytes
                    .is_some_and(|cap| observation.owned_bytes.saturating_add(tracked) > cap))
            || self.exceeds_safety_archive_target(
                volume,
                observation.owned_bytes,
                tracked,
                safety_target,
            )? {
            Reason::Capacity
        } else if observation.available_bytes < floor.saturating_add(disk_required) {
            Reason::DiskPressure
        } else {
            self.clear_pressure_demand_if(id, generation);
            return Ok(None);
        };
        let allow_image_fallback = matches!(reason, Reason::Capacity)
            || observation.available_bytes < floor.saturating_add(tracked);
        self.admit_pressure_retention(id, reason, allow_image_fallback, notify_worker, generation)
    }

    fn admit_pressure_retention(
        &self,
        id: &super::super::VolumeId,
        reason: Reason,
        allow_image_fallback: bool,
        notify_worker: bool,
        demand_generation: u64,
    ) -> anyhow::Result<Option<String>> {
        let result = self
            .inner
            .catalog
            .volume_location(Request::RecordingRetention(Action::Begin {
                volume: id.to_string(),
                reason,
            }))?;
        match result {
            Reply::RecordingRetirement(Some(job)) => {
                if let Some(safety) = self.safety_health() {
                    safety.set_retention_block(false, 0);
                }
                if notify_worker {
                    self.push_priority_operation(job.operation.clone());
                }
                Ok(Some(job.operation))
            }
            Reply::RecordingRetirement(None) => {
                let admitted = allow_image_fallback
                    && matches!(
                        self.inner
                            .catalog
                            .volume_location(Request::ImagePressure(id.to_string()))?,
                        Reply::ImagePressure(true)
                    );
                if admitted {
                    if let Some(safety) = self.safety_health() {
                        safety.set_retention_block(false, 0);
                    }
                    if notify_worker {
                        self.inner
                            .rescan_requested
                            .store(true, std::sync::atomic::Ordering::Release);
                    }
                } else {
                    if let Some(safety) = self.safety_health() {
                        let held = self
                            .inner
                            .catalog
                            .count_retention_held_recordings()
                            .unwrap_or(0);
                        safety.set_retention_block(held > 0, held);
                    }
                    // Clear tracked demand and hysteresis when no eligible item can be retired.
                    self.clear_pressure_demand_if(id, demand_generation);
                    self.set_thumbnail_hysteresis(id, false);
                }
                Ok(None)
            }
            _ => anyhow::bail!("invalid recording retention reply"),
        }
    }

    pub(super) fn request_pressure_retention(
        &self,
        rejected: &[super::super::RejectedVolume],
        required_bytes: u64,
    ) {
        use super::super::RejectionReason;
        for rejected in rejected {
            if !matches!(
                rejected.reason,
                RejectionReason::CapacityExceeded | RejectionReason::InsufficientSpace
            ) {
                continue;
            }
            if let Err(error) = self.queue_recording_retention(&rejected.id, required_bytes) {
                tracing::warn!(volume = %rejected.id, %error, "volume retention admission deferred");
            }
        }
    }

    pub(super) fn step_recording_retirement(
        &self,
        operation: &str,
    ) -> anyhow::Result<RetirementStep> {
        let Reply::RecordingRetirement(job) = self
            .inner
            .catalog
            .volume_location(Request::RecordingRetention(Action::Load(operation.into())))?
        else {
            anyhow::bail!("invalid recording retirement reply");
        };
        let Some(job) = job else {
            return Ok(RetirementStep::NotFound);
        };
        if job.acknowledged {
            return Ok(RetirementStep::Completed {
                follow_up: None,
                reason: job.reason,
                bytes_removed: 0,
            });
        }
        let _worker = self.inner.catalog.claim_volume_move(operation)?;
        let location = &job.location;
        let index = self
            .inner
            .configuration
            .volumes
            .iter()
            .position(|volume| volume.id.as_str() == location.volume)
            .ok_or_else(|| anyhow::anyhow!("recording volume is not configured"))?;
        anyhow::ensure!(
            location.generation == 1,
            "recording volume generation changed"
        );
        let path = self.inner.configuration.volumes[index]
            .root
            .join(&location.relative_key);
        if self
            .inner
            .catalog
            .reader_leases()
            .conflicts(&location.object.id, &path.to_string_lossy())?
        {
            return Ok(RetirementStep::Deferred);
        }
        self.remove_recording(index, &job)?;
        let bytes_removed = job.location.bytes;
        let follow_up = match self.inspect_volume_retention(
            &self.inner.configuration.volumes[index].id,
            0,
            false,
        ) {
            Ok(next) => next,
            Err(error) => {
                tracing::warn!(
                    volume = %self.inner.configuration.volumes[index].id,
                    %error,
                    "volume follow-up retention deferred"
                );
                None
            }
        };
        Ok(RetirementStep::Completed {
            follow_up,
            reason: job.reason,
            bytes_removed,
        })
    }

    #[cfg(test)]
    pub(crate) fn finish_recording_retirement(&self, operation: &str) -> anyhow::Result<bool> {
        match self.step_recording_retirement(operation)? {
            RetirementStep::NotFound => Ok(false),
            RetirementStep::Deferred => Ok(true),
            RetirementStep::Completed { follow_up, .. } => {
                if let Some(next) = follow_up {
                    self.push_priority_operation(next);
                }
                Ok(true)
            }
        }
    }

    fn remove_recording(&self, index: usize, job: &Job) -> anyhow::Result<()> {
        let root = self.inner.writable_root(index)?;
        let location = &job.location;
        if !job.complete {
            root.retire_owned(
                &location.relative_key,
                &location.file_identity,
                location.bytes,
                location.digest,
                &job.operation,
            )?;
            self.inner
                .catalog
                .volume_location(Request::RecordingRetention(Action::Complete(Publication {
                    operation: job.operation.clone(),
                    bytes: location.bytes,
                    file_identity: location.file_identity.clone(),
                    digest: location.digest,
                })))?;
        }
        root.acknowledge_retirement(
            &location.relative_key,
            &location.file_identity,
            location.bytes,
            location.digest,
            &job.operation,
        )?;
        self.inner
            .catalog
            .volume_location(Request::RecordingRetention(Action::Acknowledge(
                job.operation.clone(),
            )))?;
        Ok(())
    }
}
