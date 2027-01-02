use std::collections::{HashMap, VecDeque};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};
mod speaker;

pub(in crate::server) use speaker::{TapoTalkbackOutcome, evaluate_camera_talkback};

use crate::cameras::reolink::ReolinkDoorbellCapabilities;

use super::{CameraConfig, CameraEntry, MAX_CAMERA_METADATA_WORKERS, ServerState};

const PENDING_MAX: usize = 128;
const REPROBE_COOLDOWN: Duration = Duration::from_secs(60);
const REPROBE_HISTORY_MAX: usize = 1024;

impl CameraEntry {
    pub(super) fn speaker_available(&self) -> bool {
        evaluate_camera_talkback(self).status == crate::cameras::TalkbackStatus::Supported
    }

    fn may_read_audio_outputs(
        &self,
        answered_metadata: bool,
        wake: Option<crate::battery_wake::BatteryWakeHealth>,
    ) -> bool {
        if self.sleep_when_idle
            || self.configuration.transport == crate::cameras::CameraTransport::Udp
            || wake.is_some_and(|state| state.registered || state.wake_pending_age_ms.is_some())
        {
            return false;
        }
        // A wired Reolink may also supply a P2P UID. The existing metadata request
        // confirms it is awake before this worker makes any additional reads.
        self.battery_uid.is_none()
            || (answered_metadata
                && self.configuration.transport == crate::cameras::CameraTransport::Tcp)
    }
}

#[derive(Default)]
pub(super) struct Queue {
    state: Mutex<Pending>,
    idle: Condvar,
}

#[derive(Default)]
struct Pending {
    entries: VecDeque<CameraEntry>,
    workers: usize,
    last_attempt: HashMap<String, Instant>,
}

pub(super) fn enqueue_if_incomplete(state: &ServerState, camera_id: &str) {
    let Some(entry) = state.camera(camera_id) else {
        return;
    };
    if entry.info.model.is_some() || entry.sleep_when_idle {
        return;
    }
    let now = Instant::now();
    {
        let mut pending = state
            .camera_metadata
            .state
            .lock()
            .expect("camera metadata queue is not poisoned");
        if pending
            .last_attempt
            .get(camera_id)
            .is_some_and(|at| now.saturating_duration_since(*at) < REPROBE_COOLDOWN)
        {
            return;
        }
        if pending.last_attempt.len() >= REPROBE_HISTORY_MAX {
            pending
                .last_attempt
                .retain(|_, at| now.saturating_duration_since(*at) < REPROBE_COOLDOWN);
        }
        pending.last_attempt.insert(camera_id.to_owned(), now);
    }
    enqueue(state, vec![entry.configuration]);
}

pub(super) fn enqueue(state: &ServerState, configs: Vec<CameraConfig>) {
    let mut pending = state
        .camera_metadata
        .state
        .lock()
        .expect("camera metadata queue is not poisoned");
    for config in configs {
        let Some(entry) = state.camera(&config.ip.to_string()) else {
            continue;
        };
        if let Some(queued) = pending
            .entries
            .iter_mut()
            .find(|queued| queued.info.id == entry.info.id)
        {
            *queued = entry;
        } else if pending.entries.len() < PENDING_MAX {
            pending.entries.push_back(entry);
        } else {
            tracing::warn!(ip = %config.ip, "camera metadata queue is full");
        }
    }
    let available = MAX_CAMERA_METADATA_WORKERS - pending.workers;
    for _ in 0..available.min(pending.entries.len()) {
        let worker = state.clone();
        pending.workers += 1;
        let spawn = std::thread::Builder::new()
            .name("camera-metadata".to_owned())
            .spawn(move || run(&worker));
        if let Err(error) = spawn {
            pending.workers -= 1;
            tracing::warn!(%error, "camera metadata worker could not start");
        }
    }
}

fn run(state: &ServerState) {
    loop {
        let entry = {
            let mut pending = state
                .camera_metadata
                .state
                .lock()
                .expect("camera metadata queue is not poisoned");
            let Some(entry) = pending.entries.pop_front() else {
                pending.workers -= 1;
                state.camera_metadata.idle.notify_all();
                return;
            };
            entry
        };
        if !current(state, &entry) {
            continue;
        }
        let wake = state
            .battery_wake
            .as_ref()
            .zip(entry.battery_uid.as_deref())
            .map(|(wake, uid)| wake.health(uid));
        let allow_active_probes = !entry.sleep_when_idle
            && !wake.is_some_and(|state| state.registered || state.wake_pending_age_ms.is_some());
        let effective_manufacturer = state.camera_info(&entry).manufacturer;
        let identified = crate::cameras::identify::identify_camera(
            &entry.configuration,
            effective_manufacturer.as_deref(),
            allow_active_probes,
        );
        let answered_metadata = identified.onvif_answered;
        state.apply_identified_camera(&entry, &identified);
        {
            let mut pending = state
                .camera_metadata
                .state
                .lock()
                .expect("camera metadata queue is not poisoned");
            if pending.last_attempt.len() < REPROBE_HISTORY_MAX {
                pending
                    .last_attempt
                    .insert(entry.info.id.clone(), Instant::now());
            }
        }
        if current(state, &entry) {
            probe_reolink_metadata(state, &entry, answered_metadata, wake);
        }
        if current(state, &entry) {
            state.probe_hikvision_capabilities(entry.configuration.ip);
        }
        if current(state, &entry) {
            state.probe_dahua_capabilities(entry.configuration.ip);
        }
        if current(state, &entry) {
            state.probe_tapo_capabilities(entry.configuration.ip);
        }
        if current(state, &entry) {
            state.probe_tapo_speaker(&entry, identified.ports.media);
        }
        if current(state, &entry) {
            state.mark_talkback_probed(&entry);
        }
    }
}

fn probe_reolink_metadata(
    state: &ServerState,
    entry: &CameraEntry,
    answered_metadata: bool,
    wake: Option<crate::battery_wake::BatteryWakeHealth>,
) {
    let Some(control) = entry.control.as_ref() else {
        return;
    };
    let (capabilities, reolink_profiles) = if entry.may_read_audio_outputs(answered_metadata, wake)
    {
        super::logged_in_reolink(control)
            .map(|mut client| {
                let channel = u32::from(crate::reolink::CONFIGURED_CHANNEL);
                let capabilities = client.get_audio_output_capabilities(channel, &control.username);
                let profiles = client.get_enc(channel).ok().unwrap_or_default();
                let _ = client.logout();
                (capabilities, profiles)
            })
            .unwrap_or_default()
    } else {
        (ReolinkDoorbellCapabilities::default(), Vec::new())
    };
    if !reolink_profiles.is_empty() {
        state.apply_reolink_profiles(entry, &reolink_profiles);
    }
    let may_query_speaker = capabilities.talkback;
    apply_audio_capabilities(state, entry, capabilities);
    if may_query_speaker {
        state.probe_reolink_speaker(entry);
    }
}

pub(super) fn forget_removed_audio(state: &ServerState, source_id: &str) {
    let mut entries = state
        .cameras
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(camera) = entries.iter_mut().find(|entry| entry.info.id == source_id) else {
        return;
    };
    camera.control_revision = std::sync::Arc::new(());
    camera.talkback_probed = false;
    camera.tapo_talkback = None;
    camera.info.capabilities.two_way_audio = false;
    camera.info.capabilities.talkback_duplex = crate::cameras::TalkbackDuplexMode::Unknown;
    if let Some(report) = &mut camera.dahua {
        report.talkback = None;
    }
    if camera.info.is_reolink {
        camera.reolink_talk_probed = false;
        camera.reolink_speaker_probed = false;
        camera.reolink_talk_permitted = false;
        camera.reolink_profile_verified = false;
        camera.reolink_talk_duplex = crate::cameras::TalkbackDuplexMode::Unknown;
        camera.reolink_talk_sample_rate_hz = None;
        camera.info.capabilities.quick_replies.clear();
        camera.info.capabilities.chimes.clear();
        camera.info.capabilities.doorbell = Default::default();
    }
    state.talkback.retire_source(source_id, &state.webrtc);
    drop(entries);
    state.webrtc.refresh_camera_capabilities(source_id);
}

fn apply_audio_capabilities(
    state: &ServerState,
    previous: &CameraEntry,
    capabilities: ReolinkDoorbellCapabilities,
) {
    let mut cameras = state
        .cameras
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(camera) = cameras.iter_mut().find(|camera| {
        camera.info.id == previous.info.id
            && std::sync::Arc::ptr_eq(&camera.control_revision, &previous.control_revision)
    }) {
        let before = camera.speaker_available();
        let before_audio = camera.info.capabilities.audio;
        let before_doorbell = camera.info.capabilities.doorbell;
        let before_talkback = evaluate_camera_talkback(camera);
        let different_assets = |previous: &[crate::cameras::CameraAudioAsset],
                                next: &[(String, String)]| {
            !previous
                .iter()
                .map(|asset| (&asset.asset_id, &asset.display_name))
                .eq(next.iter().map(|(id, label)| (id, label)))
        };
        let assets_changed =
            different_assets(
                &camera.info.capabilities.quick_replies,
                &capabilities.quick_reply_assets,
            ) || different_assets(&camera.info.capabilities.chimes, &capabilities.chime_assets);
        camera.info.capabilities.audio |= capabilities.audio;
        camera.reolink_talk_probed = true;
        camera.reolink_talk_permitted = capabilities.talkback;
        if !camera.reolink_talk_permitted {
            camera.reolink_speaker_probed = false;
            camera.reolink_profile_verified = false;
            camera.reolink_talk_duplex = crate::cameras::TalkbackDuplexMode::Unknown;
            camera.reolink_talk_sample_rate_hz = None;
            camera.talkback_probed = true;
        }
        capabilities.apply_audio_assets(&mut camera.info.capabilities);
        let after_talkback = evaluate_camera_talkback(camera);
        if before && !camera.speaker_available() {
            state.talkback.retire_source(&camera.info.id, &state.webrtc);
        }
        let changed = assets_changed
            || before != camera.speaker_available()
            || before_audio != camera.info.capabilities.audio
            || before_doorbell != camera.info.capabilities.doorbell
            || before_talkback != after_talkback;
        drop(cameras);
        if changed {
            state.webrtc.refresh_camera_capabilities(&previous.info.id);
        }
    }
}

fn current(state: &ServerState, entry: &CameraEntry) -> bool {
    state.camera(&entry.info.id).is_some_and(|current| {
        std::sync::Arc::ptr_eq(&current.control_revision, &entry.control_revision)
    })
}

#[cfg(test)]
impl Queue {
    pub(super) fn wait_for_idle(&self, timeout: std::time::Duration) -> bool {
        let (pending, _) = self
            .idle
            .wait_timeout_while(
                self.state
                    .lock()
                    .expect("camera metadata queue is not poisoned"),
                timeout,
                |state| state.workers > 0 || !state.entries.is_empty(),
            )
            .expect("camera metadata queue is not poisoned");
        pending.workers == 0 && pending.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cameras::CameraBackend;

    #[test]
    fn audio_inventory_and_talk_permission_follow_the_configured_camera_revision() {
        let state = super::super::tests::media_test_state();
        let mut config = state.camera("127.0.0.1").unwrap().configuration;
        config.backend = CameraBackend::ReoProto;
        state.upsert_camera(super::super::camera_entry(&config, None));
        let current = state.camera("127.0.0.1").unwrap();
        let inventory = || ReolinkDoorbellCapabilities {
            audio: true,
            talkback: true,
            quick_reply_assets: vec![("2".into(), "Delivery".into())],
            chime_assets: vec![("hall".into(), "Hallway".into())],
            ..Default::default()
        };

        apply_audio_capabilities(&state, &current, inventory());
        let updated = state.camera("127.0.0.1").unwrap();
        assert!(updated.info.capabilities.audio);
        assert!(updated.reolink_talk_permitted);
        assert!(!updated.info.capabilities.two_way_audio);
        assert_eq!(updated.info.capabilities.quick_replies[0].asset_id, "2");
        assert_eq!(updated.info.capabilities.chimes[0].display_name, "Hallway");

        apply_audio_capabilities(&state, &current, Default::default());
        let cleared = state.camera("127.0.0.1").unwrap();
        assert!(!cleared.reolink_talk_permitted);
        assert!(cleared.info.capabilities.quick_replies.is_empty());
        assert!(cleared.info.capabilities.chimes.is_empty());

        state.upsert_camera(super::super::camera_entry(&config, None));
        apply_audio_capabilities(&state, &current, inventory());
        let replacement = state.camera("127.0.0.1").unwrap();
        assert!(!replacement.reolink_talk_permitted);
        assert!(replacement.info.capabilities.quick_replies.is_empty());
        assert!(replacement.info.capabilities.chimes.is_empty());
    }

    #[test]
    fn enqueue_if_incomplete_skips_known_model_and_sleeping_battery() {
        let state = super::super::tests::media_test_state();
        {
            let mut cameras = state
                .cameras
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cameras[0].info.model = Some("RLC-820A".to_owned());
        }
        enqueue_if_incomplete(&state, "127.0.0.1");
        {
            let pending = state
                .camera_metadata
                .state
                .lock()
                .expect("camera metadata queue is not poisoned");
            assert!(!pending.last_attempt.contains_key("127.0.0.1"));
            assert!(pending.entries.is_empty());
        }

        {
            let mut cameras = state
                .cameras
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cameras[0].info.model = None;
            cameras[0].sleep_when_idle = true;
        }
        enqueue_if_incomplete(&state, "127.0.0.1");
        let pending = state
            .camera_metadata
            .state
            .lock()
            .expect("camera metadata queue is not poisoned");
        assert!(!pending.last_attempt.contains_key("127.0.0.1"));
        assert!(pending.entries.is_empty());
    }
}
