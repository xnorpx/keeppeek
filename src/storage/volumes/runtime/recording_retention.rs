//! Completes journaled recording retention through pinned-root removal receipts.

use super::{Manager, Publication, Reply, Request, VolumeHealth, VolumeState};
use crate::storage::catalog::locations::recordings::{Action, Job, Reason};

pub(super) const PRIORITY_OPERATIONS_MAX: usize = 64;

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

    fn inspect_volume_retention(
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
        let reason = if volume
            .capacity_bytes
            .is_some_and(|cap| observation.owned_bytes.saturating_add(tracked) > cap)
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
                    // Clear tracked demand only if no newer pressure demand superseded it concurrently.
                    self.clear_pressure_demand_if(id, demand_generation);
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
