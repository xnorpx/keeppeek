use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::{CameraEntry, ControlCommandError, ServerState, proto, ptz_capability, unsupported};
use crate::server::{SessionId, control_ok};

const TAPO_PTZ_MAX_HOLD: Duration = Duration::from_secs(15);
const TAPO_PTZ_STEPS_MAX: usize = 300;
const PTZ_COALESCE_MAX: usize = 256;

fn session_ptz_seqs() -> &'static Mutex<HashMap<(SessionId, String), u64>> {
    static SEQS: OnceLock<Mutex<HashMap<(SessionId, String), u64>>> = OnceLock::new();
    SEQS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn bump_session_ptz_seq(session_id: SessionId, source_id: &str) -> u64 {
    let mut seqs = session_ptz_seqs()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = (session_id, source_id.to_owned());
    // ponytail: bounded clear-on-full map; evict oldest session if deployments exceed 256 active PTZ streams.
    if !seqs.contains_key(&key) && seqs.len() >= PTZ_COALESCE_MAX {
        seqs.clear();
    }
    let next = seqs.get(&key).copied().unwrap_or(0).wrapping_add(1);
    seqs.insert(key, next);
    next
}

fn is_latest_session_ptz_seq(session_id: SessionId, source_id: &str, seq: u64) -> bool {
    let seqs = session_ptz_seqs()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    seqs.get(&(session_id, source_id.to_owned()))
        .is_some_and(|latest| *latest == seq)
}

fn remove_session_ptz_seqs(session_id: SessionId) {
    let mut seqs = session_ptz_seqs()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    seqs.retain(|(sid, _), _| *sid != session_id);
}

const _: () = {
    assert!(TAPO_PTZ_STEPS_MAX > 0);
};

struct TapoHoldState {
    angle_deg: u16,
    deadline: Instant,
    wakeup_seq: u64,
    needs_stop_before_step: bool,
}

struct TapoHoldShared {
    cancelled: AtomicBool,
    cv: Condvar,
    lock: Mutex<TapoHoldState>,
}

pub(super) struct TapoPtzHold {
    shared: Arc<TapoHoldShared>,
    worker: Option<JoinHandle<()>>,
}

impl TapoPtzHold {
    fn start(
        camera: CameraEntry,
        angle_deg: u16,
        step_ms: u64,
        child_id: Option<String>,
        max_hold: Duration,
    ) -> Result<Self, ControlCommandError> {
        super::tapo_move_step(&camera, angle_deg, child_id.as_deref())?;
        let shared = Arc::new(TapoHoldShared {
            cancelled: AtomicBool::new(false),
            cv: Condvar::new(),
            lock: Mutex::new(TapoHoldState {
                angle_deg,
                deadline: Instant::now() + max_hold,
                wakeup_seq: 0,
                needs_stop_before_step: false,
            }),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("tapo-ptz-hold".to_owned())
            .spawn(move || {
                run_tapo_hold_loop(camera, step_ms, child_id, worker_shared);
            })
            .map_err(|_| unavailable("unable to start Tapo PTZ hold scheduler"))?;
        Ok(Self {
            shared,
            worker: Some(worker),
        })
    }

    fn update(&self, angle_deg: u16, max_hold: Duration) {
        let mut state = self
            .shared
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.deadline = Instant::now() + max_hold;
        if state.angle_deg != angle_deg {
            state.angle_deg = angle_deg;
            state.needs_stop_before_step = true;
            state.wakeup_seq = state.wakeup_seq.wrapping_add(1);
            self.shared.cv.notify_all();
        }
    }

    fn angle_deg(&self) -> u16 {
        self.shared
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .angle_deg
    }

    fn cancel_and_join(&mut self) {
        self.shared.cancelled.store(true, Ordering::Release);
        {
            let _guard = self
                .shared
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.shared.cv.notify_all();
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for TapoPtzHold {
    fn drop(&mut self) {
        self.cancel_and_join();
    }
}

fn run_tapo_hold_loop(
    camera: CameraEntry,
    step_ms: u64,
    child_id: Option<String>,
    shared: Arc<TapoHoldShared>,
) {
    let step_interval = Duration::from_millis(step_ms.clamp(50, 10_000));
    let mut seen_seq = 0u64;
    for _ in 0..TAPO_PTZ_STEPS_MAX {
        let (angle_deg, remaining, needs_stop) = {
            let mut guard = shared
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = Instant::now();
            if now >= guard.deadline {
                drop(guard);
                let _ = super::tapo_motor_stop(&camera, child_id.as_deref());
                return;
            }
            let wait_for = step_interval.min(guard.deadline.saturating_duration_since(now));
            if guard.wakeup_seq == seen_seq {
                let (next_guard, _) = shared
                    .cv
                    .wait_timeout_while(guard, wait_for, |state| {
                        !shared.cancelled.load(Ordering::Acquire) && state.wakeup_seq == seen_seq
                    })
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard = next_guard;
            }
            if shared.cancelled.load(Ordering::Acquire) {
                return;
            }
            seen_seq = guard.wakeup_seq;
            let needs_stop = guard.needs_stop_before_step;
            guard.needs_stop_before_step = false;
            (
                guard.angle_deg,
                guard.deadline.saturating_duration_since(Instant::now()),
                needs_stop,
            )
        };
        if remaining.is_zero() {
            let _ = super::tapo_motor_stop(&camera, child_id.as_deref());
            return;
        }
        if needs_stop {
            let _ = super::tapo_motor_stop(&camera, child_id.as_deref());
        }
        if let Err(err) = super::tapo_move_step(&camera, angle_deg, child_id.as_deref()) {
            if !err.message.contains("privacy mode") {
                let _ = super::tapo_motor_stop(&camera, child_id.as_deref());
            }
            return;
        }
    }
    let _ = super::tapo_motor_stop(&camera, child_id.as_deref());
}

pub(in crate::server) struct Owner {
    pub session_id: SessionId,
    camera: CameraEntry,
    active_dahua_code: Option<::dahua::PtzCode>,
    tapo_hold: Option<TapoPtzHold>,
}

pub(in crate::server) fn handle_ptz(
    state: &ServerState,
    session_id: SessionId,
    command: proto::PtzCommand,
) -> Result<control_ok::Result, ControlCommandError> {
    super::super::camera_access::for_session(state, session_id)?;
    handle_ptz_authorized(state, session_id, command)
}

pub(in crate::server) struct PtzTimerSlot {
    generation: u64,
    cancel: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
}

fn bump_ptz_generation(
    state: &ServerState,
    source_id: &str,
) -> (u64, Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>) {
    let mut timers = state
        .ptz_timers
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let next_generation = timers
        .get(source_id)
        .map_or(1, |slot| slot.generation.wrapping_add(1));
    if let Some(prev) = timers.get(source_id) {
        let mut cancelled = prev
            .cancel
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *cancelled = true;
        prev.cancel.1.notify_all();
    }
    let cancel = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    timers.insert(
        source_id.to_owned(),
        PtzTimerSlot {
            generation: next_generation,
            cancel: Arc::clone(&cancel),
        },
    );
    (next_generation, cancel)
}

pub(in crate::server) fn mcp_schedule_stop_generation(
    state: &ServerState,
    source_id: &str,
) -> (u64, Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>) {
    bump_ptz_generation(state, source_id)
}

pub(in crate::server) fn handle_ptz_authorized(
    state: &ServerState,
    session_id: SessionId,
    command: proto::PtzCommand,
) -> Result<control_ok::Result, ControlCommandError> {
    if state
        .privacy
        .decision(&command.source_id, chrono::Utc::now())
        .map_err(|_| unavailable("camera privacy policy could not be evaluated"))?
        .0
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "camera privacy is active",
        ));
    }
    let action = command.action.ok_or_else(|| {
        ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "PTZ command has no action",
        )
    })?;
    let is_continuous = matches!(action, proto::ptz_command::Action::Continuous(_));
    let is_stop = matches!(action, proto::ptz_command::Action::Stop(_));
    let move_seq =
        (is_continuous || is_stop).then(|| bump_session_ptz_seq(session_id, &command.source_id));
    let mut owners = if is_continuous || is_stop {
        state
            .ptz_owners
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    } else {
        state.ptz_owners.try_lock().map_err(|_| {
            ControlCommandError::new(
                proto::ErrorCode::Rejected,
                409,
                "another PTZ command is in progress",
            )
        })?
    };
    if is_continuous
        && let Some(seq) = move_seq
        && !is_latest_session_ptz_seq(session_id, &command.source_id, seq)
    {
        return Ok(control_ok::Result::PtzResult(proto::PtzResult {
            source_id: command.source_id,
            presets: Vec::new(),
        }));
    }
    let camera = resolve_ptz_camera(state, &owners, &command.source_id, &action)?;
    if !matches!(action, proto::ptz_command::Action::Stop(_)) && !ptz_capability(&camera).supported
    {
        return Err(unsupported("camera does not report usable PTZ support"));
    }
    if !super::available(&camera) {
        return Err(unavailable("PTZ transport is unavailable"));
    }
    let _ = bump_ptz_generation(state, &command.source_id);
    let presets = execute(&mut owners, &camera, session_id, action)?;
    Ok(control_ok::Result::PtzResult(proto::PtzResult {
        source_id: command.source_id,
        presets,
    }))
}

fn resolve_ptz_camera(
    state: &ServerState,
    owners: &HashMap<String, Owner>,
    source_id: &str,
    action: &proto::ptz_command::Action,
) -> Result<CameraEntry, ControlCommandError> {
    if matches!(action, proto::ptz_command::Action::Stop(_)) {
        owners
            .get(source_id)
            .map(|owner| owner.camera.clone())
            .or_else(|| state.camera(source_id))
    } else {
        state.camera(source_id)
    }
    .ok_or_else(|| ControlCommandError::new(proto::ErrorCode::NotFound, 404, "camera not found"))
}

fn execute(
    owners: &mut HashMap<String, Owner>,
    camera: &CameraEntry,
    session_id: SessionId,
    action: proto::ptz_command::Action,
) -> Result<Vec<proto::PtzPreset>, ControlCommandError> {
    if matches!(action, proto::ptz_command::Action::ListPresets(_)) {
        return super::presets(camera);
    }
    if owners
        .get(&camera.info.id)
        .is_some_and(|owner| owner.session_id != session_id)
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "camera PTZ is owned by another connection",
        ));
    }
    match action {
        proto::ptz_command::Action::Continuous(continuous) => {
            move_camera(owners, camera, session_id, &continuous)?;
        }
        proto::ptz_command::Action::Stop(_) => stop_action(owners, camera)?,
        proto::ptz_command::Action::GotoPreset(goto) => {
            goto_preset_action(owners, camera, session_id, goto)?;
        }
        _ => {
            return Err(unsupported(
                "PTZ action is not implemented by this camera transport",
            ));
        }
    }
    Ok(Vec::new())
}

fn stop_action(
    owners: &mut HashMap<String, Owner>,
    camera: &CameraEntry,
) -> Result<(), ControlCommandError> {
    let mut active_code = None;
    if let Some(owner) = owners.get_mut(&camera.info.id) {
        active_code = owner.active_dahua_code;
        if let Some(mut hold) = owner.tapo_hold.take() {
            hold.cancel_and_join();
        }
    }
    super::stop_with_dahua_code(camera, active_code)
        .map_err(|_| unavailable("camera PTZ stop failed"))?;
    owners.remove(&camera.info.id);
    Ok(())
}

fn goto_preset_action(
    owners: &mut HashMap<String, Owner>,
    camera: &CameraEntry,
    session_id: SessionId,
    goto: proto::PtzPresetGoto,
) -> Result<(), ControlCommandError> {
    if owners.contains_key(&camera.info.id) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "stop continuous PTZ movement before selecting a preset",
        ));
    }
    if goto.preset_id == 0 {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "PTZ preset ID must be nonzero",
        ));
    }
    if !ptz_capability(camera).presets {
        return Err(unsupported("camera does not report preset support"));
    }
    if super::goto_preset(camera, goto.preset_id).is_err() {
        owners.insert(
            camera.info.id.clone(),
            Owner {
                session_id,
                camera: camera.clone(),
                active_dahua_code: None,
                tapo_hold: None,
            },
        );
        safety_stop(owners, camera);
        return Err(unavailable(
            "camera PTZ preset failed; its outcome may be unknown",
        ));
    }
    Ok(())
}

fn move_camera(
    owners: &mut HashMap<String, Owner>,
    camera: &CameraEntry,
    session_id: SessionId,
    continuous: &proto::PtzContinuous,
) -> Result<(), ControlCommandError> {
    if owners
        .get(&camera.info.id)
        .is_some_and(|owner| !Arc::ptr_eq(&owner.camera.control_revision, &camera.control_revision))
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            409,
            "stop the previous camera target before moving its replacement",
        ));
    }
    let movement = super::movement(camera, continuous)?;
    if let Some((angle_deg, step_ms)) = movement.tapo_step() {
        if let Some(hold) = owners
            .get(&camera.info.id)
            .and_then(|owner| owner.tapo_hold.as_ref())
        {
            hold.update(angle_deg, TAPO_PTZ_MAX_HOLD);
            return Ok(());
        }
        return move_tapo_camera(owners, camera, session_id, angle_deg, step_ms);
    }
    let (previous_dahua_code, previous_tapo_angle) = cancel_existing_tapo_hold(owners, camera);
    if previous_tapo_angle.is_some() {
        let _ = super::tapo_motor_stop(camera, super::tapo_child_id(camera));
    }
    let next_dahua_code = movement.dahua_code();
    owners.insert(
        camera.info.id.clone(),
        Owner {
            session_id,
            camera: camera.clone(),
            active_dahua_code: next_dahua_code,
            tapo_hold: None,
        },
    );
    if let Err(error) = movement.send_with_previous_dahua_code(camera, previous_dahua_code) {
        tracing::warn!(source_id = %camera.info.id, %error, "camera PTZ movement failed");
        safety_stop(owners, camera);
        return Err(unavailable(
            "camera PTZ movement failed; its outcome may be unknown",
        ));
    }
    Ok(())
}

fn cancel_existing_tapo_hold(
    owners: &mut HashMap<String, Owner>,
    camera: &CameraEntry,
) -> (Option<::dahua::PtzCode>, Option<u16>) {
    let Some(owner) = owners.get_mut(&camera.info.id) else {
        return (None, None);
    };
    let dahua_code = owner.active_dahua_code;
    let prev_angle = owner.tapo_hold.as_mut().map(|hold| {
        let angle = hold.angle_deg();
        hold.cancel_and_join();
        angle
    });
    owner.tapo_hold = None;
    (dahua_code, prev_angle)
}

fn move_tapo_camera(
    owners: &mut HashMap<String, Owner>,
    camera: &CameraEntry,
    session_id: SessionId,
    angle_deg: u16,
    step_ms: u64,
) -> Result<(), ControlCommandError> {
    let child_id = super::tapo_child_id(camera).map(str::to_owned);
    match TapoPtzHold::start(
        camera.clone(),
        angle_deg,
        step_ms,
        child_id,
        TAPO_PTZ_MAX_HOLD,
    ) {
        Ok(hold) => {
            owners.insert(
                camera.info.id.clone(),
                Owner {
                    session_id,
                    camera: camera.clone(),
                    active_dahua_code: None,
                    tapo_hold: Some(hold),
                },
            );
            Ok(())
        }
        Err(err) => {
            if err._http_status >= 500 && err.code != proto::ErrorCode::UnsupportedRequest {
                owners.insert(
                    camera.info.id.clone(),
                    Owner {
                        session_id,
                        camera: camera.clone(),
                        active_dahua_code: None,
                        tapo_hold: None,
                    },
                );
                safety_stop(owners, camera);
            } else {
                owners.remove(&camera.info.id);
            }
            Err(err)
        }
    }
}

fn safety_stop(owners: &mut HashMap<String, Owner>, camera: &CameraEntry) {
    let active_code = owners
        .get(&camera.info.id)
        .and_then(|owner| owner.active_dahua_code);
    if super::stop_with_dahua_code(camera, active_code).is_ok() {
        owners.remove(&camera.info.id);
    } else {
        tracing::warn!(source_id = %camera.info.id, "camera PTZ movement outcome and safety stop are unconfirmed");
    }
}

pub(in crate::server) fn close_session(state: &ServerState, session_id: SessionId) {
    remove_session_ptz_seqs(session_id);
    let mut owners = state
        .ptz_owners
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    owners.retain(|source_id, owner| {
        if owner.session_id != session_id {
            return true;
        }
        let _ = bump_ptz_generation(state, source_id);
        if let Some(mut hold) = owner.tapo_hold.take() {
            hold.cancel_and_join();
        }
        if super::stop_with_dahua_code(&owner.camera, owner.active_dahua_code).is_ok() {
            return false;
        }
        tracing::warn!(%source_id, "unable to confirm stop of session-owned PTZ movement");
        true
    });
}

pub(in crate::server) fn stop_for_privacy(state: &ServerState, source_id: &str) -> bool {
    let mut owners = state
        .ptz_owners
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut owner) = owners.remove(source_id) else {
        return true;
    };
    let _ = bump_ptz_generation(state, source_id);
    if let Some(mut hold) = owner.tapo_hold.take() {
        hold.cancel_and_join();
    }
    if super::stop_with_dahua_code(&owner.camera, owner.active_dahua_code).is_ok() {
        return true;
    }
    owners.insert(source_id.to_owned(), owner);
    tracing::warn!(%source_id, "unable to confirm stop of privacy-blocked PTZ movement");
    false
}

/// Stops PTZ motion for `source_id` on behalf of MCP regardless of which session held ownership.
pub(in crate::server) fn mcp_force_stop(
    state: &ServerState,
    source_id: &str,
) -> Result<(), ControlCommandError> {
    let mut owners = state
        .ptz_owners
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = bump_ptz_generation(state, source_id);
    let camera = owners
        .get(source_id)
        .map(|owner| owner.camera.clone())
        .or_else(|| state.camera(source_id))
        .ok_or_else(|| {
            ControlCommandError::new(proto::ErrorCode::NotFound, 404, "camera not found")
        })?;
    if !super::available(&camera) {
        return Err(unavailable("PTZ transport is unavailable"));
    }
    stop_action(&mut owners, &camera)
}

/// Stops PTZ motion only if no newer PTZ action has superseded `expected_generation`.
pub(in crate::server) fn mcp_force_stop_if_generation(
    state: &ServerState,
    source_id: &str,
    expected_generation: u64,
) -> Result<(), ControlCommandError> {
    let mut owners = state
        .ptz_owners
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    {
        let timers = state
            .ptz_timers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if timers
            .get(source_id)
            .is_none_or(|slot| slot.generation != expected_generation)
        {
            return Ok(());
        }
    }
    let camera = owners
        .get(source_id)
        .map(|owner| owner.camera.clone())
        .or_else(|| state.camera(source_id))
        .ok_or_else(|| {
            ControlCommandError::new(proto::ErrorCode::NotFound, 404, "camera not found")
        })?;
    if !super::available(&camera) {
        return Err(unavailable("PTZ transport is unavailable"));
    }
    stop_action(&mut owners, &camera)
}

fn unavailable(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::Unavailable, 502, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cameras::CameraConfig;

    fn tapo_entry(port: u16, sha256: &str) -> CameraEntry {
        let cfg: CameraConfig = toml::from_str(&format!(
            concat!(
                "ip = '127.0.0.1'\n",
                "manufacturer = 'TP-Link'\n",
                "model = 'Tapo C225'\n",
                "username = 'Admin1'\n",
                "password = 'cam-secret'\n",
                "[tapo]\n",
                "protocol = 'legacy_https'\n",
                "control_port = {port}\n",
                "cloud_email = 'test'\n",
                "cloud_password = 'test'\n",
                "tls_mode = 'pinned_sha256'\n",
                "tls_sha256 = '{sha256}'\n",
            ),
            port = port,
            sha256 = sha256
        ))
        .unwrap();
        let mut entry = crate::server::camera_entry(&cfg, None);
        entry.info.capabilities.ptz = true;
        entry
    }

    #[test]
    fn tapo_hold_max_deadline_stops_and_rejects_privacy_synchronously() {
        let fake = test_tapo::FakeTapo::builder()
            .profile(test_tapo::DeviceProfile::ptz())
            .credentials("admin", "test")
            .endpoint_reply("do", test_tapo::Reply::raw(br#"{"error_code":0}"#.to_vec()))
            .start()
            .unwrap();
        let camera = tapo_entry(fake.legacy_address().port(), &fake.tls_cert().sha256_hex);

        let mut hold =
            TapoPtzHold::start(camera, 90, 200, None, Duration::from_millis(80)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let passthrough_count = loop {
            let count = fake
                .requests()
                .iter()
                .filter(|req| req.target().contains("stok="))
                .count();
            if count >= 2 || Instant::now() >= deadline {
                break count;
            }
            thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(
            passthrough_count, 2,
            "expected initial step + max-hold stop"
        );
        hold.cancel_and_join();

        let blocked = test_tapo::FakeTapo::builder()
            .profile(test_tapo::DeviceProfile::ptz())
            .credentials("admin", "test")
            .endpoint_reply(
                "do",
                test_tapo::Reply::raw(br#"{"error_code":-64324}"#.to_vec()),
            )
            .start()
            .unwrap();
        let blocked_cam = tapo_entry(
            blocked.legacy_address().port(),
            &blocked.tls_cert().sha256_hex,
        );
        let err = TapoPtzHold::start(blocked_cam, 90, 200, None, Duration::from_millis(80))
            .err()
            .expect("privacy mode should fail start synchronously");
        assert_eq!(err.code, proto::ErrorCode::Rejected);
        assert!(err.message.contains("privacy mode"));
    }

    #[test]
    fn session_ptz_seq_coalesces_per_session_and_camera() {
        let session_a = SessionId::from_u64(9001);
        let session_b = SessionId::from_u64(9002);
        let cam = "192.0.2.210";

        let a1 = bump_session_ptz_seq(session_a, cam);
        let b1 = bump_session_ptz_seq(session_b, cam);
        assert!(is_latest_session_ptz_seq(session_a, cam, a1));
        assert!(is_latest_session_ptz_seq(session_b, cam, b1));

        let a2 = bump_session_ptz_seq(session_a, cam);
        assert!(!is_latest_session_ptz_seq(session_a, cam, a1));
        assert!(is_latest_session_ptz_seq(session_a, cam, a2));
        assert!(is_latest_session_ptz_seq(session_b, cam, b1));

        remove_session_ptz_seqs(session_a);
        assert!(!is_latest_session_ptz_seq(session_a, cam, a2));
        assert!(is_latest_session_ptz_seq(session_b, cam, b1));
        remove_session_ptz_seqs(session_b);
    }
}
