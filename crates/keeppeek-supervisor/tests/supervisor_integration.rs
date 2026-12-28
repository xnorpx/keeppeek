use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use keeppeek_supervisor::acl::verify_supervisor_root_acl;
use keeppeek_supervisor::control::{
    ControlAction, ControlError, SupervisorUpdateState, is_supervisor_running, read_live_status,
    wait_for_control_completion, write_control_request,
};
use keeppeek_supervisor::fetch::{
    FetchError, ReleaseTransport, TransportResponse, is_cached_check_up_to_date,
};
use keeppeek_supervisor::manifest::{
    CURRENT_RUNNER_PROTOCOL_VERSION, ComponentKind, DEFAULT_STORAGE_SCHEMA,
    MANIFEST_SCHEMA_VERSION_V2, ManifestError, ReleaseManifestPayload, SchemaCompatibility,
    TrustedSigningKey, current_platform, hash_binary_file, public_key_from_seed, sign_manifest,
    verify_manifest_and_file,
};
use keeppeek_supervisor::slots::{
    LaunchPolicy, MAX_RETAINED_UNREFERENCED_SLOTS, SlotError, SlotStore, StageOptions,
};
use keeppeek_supervisor::supervisor::{
    ComponentConfig, ComponentPhase, SupervisorConfig, SupervisorError, SupervisorHandle,
    UpdateBackend,
};
use keeppeek_supervisor::version::{ReleaseVersion, UpdateChannel};
use keeppeek_supervisor::{
    ENV_ACTIVE_SLOT, ENV_ACTIVE_VERSION, ENV_COMPONENT, ENV_SUPERVISED,
    EXIT_CODE_RESTART_REQUESTED, host_supervisor_version_from_env,
    runner_protocol_version_from_env, signal_ready_from_env, stop_file_from_env, stop_requested,
};

const CHILD_MODE_ENV: &str = "KEEPPEEK_SUPERVISOR_TEST_CHILD_MODE";
const CHILD_SCENARIO_DIR_ENV: &str = "KEEPPEEK_SUPERVISOR_TEST_SCENARIO_DIR";

fn temp_dir(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock must be after UNIX_EPOCH")
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "keeppeek-supervisor-{label}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).expect("temp directory must be creatable");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    }
    dir
}

fn test_signing_material(seed_byte: u8, key_id: &str) -> ([u8; 32], TrustedSigningKey) {
    let seed = [seed_byte; 32];
    let public_key_bytes = public_key_from_seed(&seed).expect("seed must derive public key");
    let trusted = TrustedSigningKey {
        key_id: key_id.to_owned(),
        public_key_bytes,
    };
    (seed, trusted)
}

struct TestManifestSpec<'a> {
    channel: UpdateChannel,
    component: ComponentKind,
    version: ReleaseVersion,
    build_seq: u64,
    storage_schema: u32,
    key_id: &'a str,
}

fn signed_manifest_for_file(
    spec: &TestManifestSpec<'_>,
    binary_path: &Path,
    seed: &[u8; 32],
) -> keeppeek_supervisor::manifest::SignedReleaseManifest {
    let (size_bytes, sha256_hex) = hash_binary_file(binary_path).expect("binary must hash");
    let payload = ReleaseManifestPayload {
        schema_version: MANIFEST_SCHEMA_VERSION_V2,
        channel: spec.channel,
        component: spec.component,
        version: spec.version,
        build_seq: spec.build_seq,
        commit_sha: "0123456789abcdef".to_owned(),
        storage_schema: spec.storage_schema,
        runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
        min_supervisor_version: None,
        platform: current_platform(),
        binary_name: spec.component.current_binary_file_name().to_owned(),
        sha256_hex,
        size_bytes,
        schema_compatibility: SchemaCompatibility::ExpandContract,
        issued_at_unix_secs: 1_750_000_000,
        expires_at_unix_secs: 1_760_000_000,
        signing_key_id: spec.key_id.to_owned(),
    };
    sign_manifest(payload, seed).expect("manifest must sign")
}

fn child_helper_args() -> Vec<OsString> {
    vec![
        OsString::from("--exact"),
        OsString::from("child_helper_entrypoint"),
        OsString::from("--nocapture"),
    ]
}

fn copy_test_exe_with_unique_tag(dir: &Path, tag: &str) -> PathBuf {
    let current_exe = std::env::current_exe().expect("test executable path must exist");
    let ext = if cfg!(windows) { ".exe" } else { "" };
    let dest = dir.join(format!("helper-{tag}{ext}"));
    let mut bytes = fs::read(&current_exe).expect("test executable must be readable");
    // Appending distinct trailing comment bytes produces a distinct SHA-256 while preserving OS execution.
    bytes.extend_from_slice(format!("\nKEEPPEEK_TEST_TAG={tag}\n").as_bytes());
    fs::write(&dest, bytes).expect("unique test executable copy must write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).unwrap();
    }
    dest
}

#[test]
fn child_helper_entrypoint() {
    let Ok(mode) = std::env::var(CHILD_MODE_ENV) else {
        return;
    };
    let version = std::env::var(ENV_ACTIVE_VERSION).unwrap_or_else(|_| "fallback".to_owned());
    let slot = std::env::var(ENV_ACTIVE_SLOT).unwrap_or_else(|_| version.clone());
    let component = std::env::var(ENV_COMPONENT).unwrap_or_else(|_| "keeppeek".to_owned());
    let scenario_dir = std::env::var_os(CHILD_SCENARIO_DIR_ENV).map(PathBuf::from);
    let stop_file = stop_file_from_env();

    let effective_mode = scenario_dir
        .as_ref()
        .and_then(|dir| {
            fs::read_to_string(dir.join(format!("{component}-{slot}.mode")))
                .or_else(|_| fs::read_to_string(dir.join(format!("{component}-{version}.mode"))))
                .ok()
        })
        .map_or(mode, |content| content.trim().to_owned());

    match effective_mode.as_str() {
        "crash_immediately" => std::process::exit(9),
        "panic_immediately" => {
            keeppeek_supervisor::install_panic_hook_from_env();
            panic!("boom on rtsp://admin:panicleak@192.168.1.99/stream");
        }
        "hang_without_ready" => {
            while !stop_requested(stop_file.as_deref()) {
                thread::sleep(Duration::from_millis(20));
            }
            std::process::exit(0);
        }
        _ => {
            assert_eq!(std::env::var(ENV_SUPERVISED).as_deref(), Ok("1"));
            assert!(
                host_supervisor_version_from_env().is_some(),
                "host supervisor version env var must be passed to supervised child"
            );
            assert_eq!(
                runner_protocol_version_from_env(),
                Some(CURRENT_RUNNER_PROTOCOL_VERSION),
                "runner protocol version env var must be passed to supervised child"
            );
            signal_ready_from_env(&version).expect("ready marker must write");
            let restart_trigger = scenario_dir
                .as_ref()
                .map(|dir| dir.join(format!("{component}-{version}.trigger_restart")));
            let crash_trigger = scenario_dir
                .as_ref()
                .map(|dir| dir.join(format!("{component}-{version}.trigger_crash")));
            while !stop_requested(stop_file.as_deref()) {
                if let Some(trigger) = restart_trigger.as_ref()
                    && trigger.exists()
                {
                    let _ = fs::remove_file(trigger);
                    std::process::exit(i32::from(EXIT_CODE_RESTART_REQUESTED));
                }
                if let Some(trigger) = crash_trigger.as_ref()
                    && trigger.exists()
                {
                    let _ = fs::remove_file(trigger);
                    std::process::exit(42);
                }
                thread::sleep(Duration::from_millis(20));
            }
            std::process::exit(0);
        }
    }
}

#[test]
fn manifest_v2_enforces_channel_isolation_major_line_launch_signature_and_gc() {
    let dir = temp_dir("manifest-v2-policy");
    let binary_v1 = dir.join("payload-v1.bin");
    let binary_v2 = dir.join("payload-v2.bin");
    fs::write(&binary_v1, b"keeppeek-signed-binary-content-v1").unwrap();
    fs::write(&binary_v2, b"keeppeek-signed-binary-content-v2").unwrap();
    let (rel_seed, rel_key) = test_signing_material(0x42, "release-key-1");
    let (main_seed, main_key) = test_signing_material(0x77, "main-key-1");

    let rel_manifest = signed_manifest_for_file(
        &TestManifestSpec {
            channel: UpdateChannel::Release,
            component: ComponentKind::Core,
            version: ReleaseVersion::new(0, 2, 0),
            build_seq: 0,
            storage_schema: DEFAULT_STORAGE_SCHEMA,
            key_id: "release-key-1",
        },
        &binary_v1,
        &rel_seed,
    );
    let main_manifest = signed_manifest_for_file(
        &TestManifestSpec {
            channel: UpdateChannel::Main,
            component: ComponentKind::Core,
            version: ReleaseVersion::new(0, 1, 0),
            build_seq: 42,
            storage_schema: DEFAULT_STORAGE_SCHEMA,
            key_id: "main-key-1",
        },
        &binary_v2,
        &main_seed,
    );

    verify_manifest_and_file(
        &rel_manifest,
        &binary_v1,
        std::slice::from_ref(&rel_key),
        UpdateChannel::Release,
        &current_platform(),
        1_750_000_000,
    )
    .expect("valid release manifest v2 must verify");

    // Cross-channel replay MUST fail even with a matching key.
    assert!(matches!(
        verify_manifest_and_file(
            &main_manifest,
            &binary_v2,
            std::slice::from_ref(&main_key),
            UpdateChannel::Release,
            &current_platform(),
            1_750_000_000,
        ),
        Err(ManifestError::ChannelMismatch {
            expected: UpdateChannel::Release,
            actual: UpdateChannel::Main
        })
    ));

    // Major increment (0.x -> 1.0.0) MUST require a fresh install.
    let store = SlotStore::new(dir.join("supervisor"));
    let major_jump = signed_manifest_for_file(
        &TestManifestSpec {
            channel: UpdateChannel::Release,
            component: ComponentKind::Core,
            version: ReleaseVersion::new(1, 0, 0),
            build_seq: 0,
            storage_schema: DEFAULT_STORAGE_SCHEMA,
            key_id: "release-key-1",
        },
        &binary_v2,
        &rel_seed,
    );
    let mut stage_opts = StageOptions::for_current_host(UpdateChannel::Release, 1_750_000_000);
    stage_opts.supervisor_version = ReleaseVersion::new(0, 1, 0);
    assert!(matches!(
        store.stage_signed_binary(
            &major_jump,
            &binary_v2,
            std::slice::from_ref(&rel_key),
            &stage_opts,
        ),
        Err(SlotError::MajorUpgradeRequiresFreshInstall {
            current_major: 0,
            candidate
        }) if candidate == ReleaseVersion::new(1, 0, 0)
    ));

    // Same major (0.1.0 -> 0.2.0) stages cleanly, and identical digest re-stage is an idempotent no-op.
    let first = store
        .stage_signed_binary(
            &rel_manifest,
            &binary_v1,
            std::slice::from_ref(&rel_key),
            &stage_opts,
        )
        .expect("0.2.0 same-major release must stage");
    assert!(first.changed);
    let second = store
        .stage_signed_binary(
            &rel_manifest,
            &binary_v1,
            std::slice::from_ref(&rel_key),
            &stage_opts,
        )
        .expect("identical digest re-stage must be idempotent");
    assert!(!second.changed);
    assert_eq!(second.slot_id, first.slot_id);

    store
        .commit_healthy(ComponentKind::Core, &first.slot_id)
        .expect("commit must promote 0.2.0");

    // Launch re-verifies Ed25519 signature WITHOUT failing on expired staging windows.
    let valid_policy = LaunchPolicy {
        release_keys: vec![rel_key.clone()],
        ..LaunchPolicy::default()
    };
    assert!(
        store
            .prepare_launch(ComponentKind::Core, None, &valid_policy)
            .is_ok()
    );
    // Launch fails closed when the signing key is missing from LaunchPolicy.
    let empty_policy = LaunchPolicy::default();
    assert!(matches!(
        store.prepare_launch(ComponentKind::Core, None, &empty_policy),
        Err(SlotError::SlotIntegrityFailed { .. })
    ));

    // Higher storage_schema requires --allow-breaking even if schema_compatibility claims ExpandContract.
    let schema_bump = signed_manifest_for_file(
        &TestManifestSpec {
            channel: UpdateChannel::Release,
            component: ComponentKind::Core,
            version: ReleaseVersion::new(0, 3, 0),
            build_seq: 0,
            storage_schema: DEFAULT_STORAGE_SCHEMA + 1,
            key_id: "release-key-1",
        },
        &binary_v2,
        &rel_seed,
    );
    assert!(matches!(
        store.stage_signed_binary(
            &schema_bump,
            &binary_v2,
            std::slice::from_ref(&rel_key),
            &stage_opts,
        ),
        Err(SlotError::BreakingSchemaRequiresOptIn(v)) if v == ReleaseVersion::new(0, 3, 0)
    ));

    // 8 consecutive local rebuilds at 0.1.0 create distinct slots without collision, leave release_floor untouched,
    // and GC unreferenced directories to MAX_RETAINED_UNREFERENCED_SLOTS.
    for index in 0_u32..8 {
        let local_bin = dir.join(format!("local-build-{index}.bin"));
        fs::write(&local_bin, format!("local-build-payload-{index}")).unwrap();
        let staged = store
            .stage_local_binary(
                ComponentKind::Core,
                &local_bin,
                ReleaseVersion::new(0, 1, 0),
                1_750_000_100 + u64::from(index),
                1,
            )
            .expect("local build must stage");
        assert!(staged.changed);
        store
            .commit_healthy(ComponentKind::Core, &staged.slot_id)
            .expect("local commit must succeed");
    }
    let state = store.load_state().unwrap();
    assert_eq!(state.core.release_floor, Some(ReleaseVersion::new(0, 2, 0)));
    let version_dir_count = fs::read_dir(store.root().join("versions"))
        .unwrap()
        .flatten()
        .count();
    assert!(
        version_dir_count <= 2 + MAX_RETAINED_UNREFERENCED_SLOTS,
        "expected GC to bound slot directories to <= {}, got {version_dir_count}",
        2 + MAX_RETAINED_UNREFERENCED_SLOTS
    );

    // Local slot refuses to launch unless host policy opts into allow_local = true.
    assert!(matches!(
        store.prepare_launch(ComponentKind::Core, None, &valid_policy),
        Err(SlotError::ChannelDisallowedByHostPolicy {
            channel: UpdateChannel::Local,
            ..
        })
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn live_local_dev_loop_applies_waits_rolls_back_and_recovers_with_acl_and_lock() {
    let dir = temp_dir("live-local-loop");
    let root = dir.join("supervisor");
    let scenario_dir = dir.join("scenarios");
    fs::create_dir_all(&scenario_dir).unwrap();
    let store = SlotStore::new(&root);

    let bin_v1 = copy_test_exe_with_unique_tag(&dir, "local-v1");
    let bin_bad = copy_test_exe_with_unique_tag(&dir, "local-bad");
    let bin_v3 = copy_test_exe_with_unique_tag(&dir, "local-v3");

    let staged_v1 = store
        .stage_local_binary(
            ComponentKind::Core,
            &bin_v1,
            ReleaseVersion::new(0, 1, 0),
            1_750_000_001,
            1,
        )
        .expect("v1 local must stage");
    verify_supervisor_root_acl(&root).expect("user-owned temp supervisor root must pass ACL check");

    let mut config = SupervisorConfig::new(&root);
    config.poll_interval_ms = 20;
    config.launch_policy.allow_local = true;
    config.enforce_root_acl = true;
    config.core.args = child_helper_args();
    config.core.extra_env = vec![
        (CHILD_MODE_ENV.to_owned(), "healthy".to_owned()),
        (
            CHILD_SCENARIO_DIR_ENV.to_owned(),
            scenario_dir.display().to_string(),
        ),
    ];
    config.core.readiness_timeout_ms = 5_000;
    config.core.probation_ms = 120;
    config.core.stop_grace_ms = 2_000;

    let mut handle = SupervisorHandle::start(config.clone()).expect("supervisor must start");
    assert!(is_supervisor_running(&root));
    // Second supervisor on the same root MUST fail closed on runtime/supervisor.lock.
    assert!(matches!(
        SupervisorHandle::start(config),
        Err(SupervisorError::Control(
            ControlError::AlreadyRunning { .. }
        ))
    ));

    let initial = handle
        .wait_until_running(ComponentKind::Core, 8_000)
        .expect("v1 must commit healthy");
    assert_eq!(initial.active_slot.as_ref(), Some(&staged_v1.slot_id));
    let live = read_live_status(&root)
        .unwrap()
        .expect("live status JSON must exist");
    assert_eq!(live.core.pid, initial.pid);
    assert!(live.allow_local);

    // Stage a crashing local build (same semver 0.1.0, different digest) and apply live with --wait.
    let staged_bad = store
        .stage_local_binary(
            ComponentKind::Core,
            &bin_bad,
            ReleaseVersion::new(0, 1, 0),
            1_750_000_002,
            1,
        )
        .expect("bad local build must stage");
    fs::write(
        scenario_dir.join(format!("keeppeek-{}.mode", staged_bad.slot_id)),
        "crash_immediately",
    )
    .unwrap();
    let bad_req = write_control_request(&root, ComponentKind::Core, ControlAction::ApplyPending)
        .expect("control request must write");
    let bad_wait =
        wait_for_control_completion(&root, ComponentKind::Core, &bad_req.request_id, 10_000);
    assert!(
        matches!(bad_wait, Err(ControlError::RolledBack { .. })),
        "expected RolledBack error on bad local build, got: {bad_wait:?}"
    );
    let after_rollback = store.load_state().unwrap();
    assert_eq!(
        after_rollback.core.active.as_ref(),
        Some(&staged_v1.slot_id)
    );
    assert!(
        after_rollback
            .core
            .quarantined
            .contains(&staged_bad.slot_id)
    );

    // Stage a fixed local build at the SAME 0.1.0 semver — digest is new so quarantine does NOT block it!
    let staged_v3 = store
        .stage_local_binary(
            ComponentKind::Core,
            &bin_v3,
            ReleaseVersion::new(0, 1, 0),
            1_750_000_003,
            1,
        )
        .expect("fixed local build at 0.1.0 must stage");
    let v3_req = write_control_request(&root, ComponentKind::Core, ControlAction::ApplyPending)
        .expect("v3 control request must write");
    let v3_snap =
        wait_for_control_completion(&root, ComponentKind::Core, &v3_req.request_id, 10_000)
            .expect("fixed local build must apply and pass probation");
    assert_eq!(v3_snap.running_slot.as_ref(), Some(&staged_v3.slot_id));
    assert_eq!(v3_snap.active_slot.as_ref(), Some(&staged_v3.slot_id));
    assert_ne!(v3_snap.pid, initial.pid);

    handle.stop();
    assert!(!is_supervisor_running(&root));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn signed_exit_75_upgrade_and_vision_isolation_work_with_manifest_v2() {
    let dir = temp_dir("signed-restart-vision");
    let root = dir.join("supervisor");
    let scenario_dir = dir.join("scenarios");
    fs::create_dir_all(&scenario_dir).unwrap();
    let store = SlotStore::new(&root);
    let (seed, trusted) = test_signing_material(0x99, "release-key-1");

    let core_v1_bin = copy_test_exe_with_unique_tag(&dir, "core-v1");
    let core_v2_bin = copy_test_exe_with_unique_tag(&dir, "core-v2");
    let vision_v1_bin = copy_test_exe_with_unique_tag(&dir, "vision-v1");
    let vision_v2_bin = copy_test_exe_with_unique_tag(&dir, "vision-v2");

    let mut stage_opts = StageOptions::for_current_host(UpdateChannel::Release, 1_750_000_000);
    stage_opts.supervisor_version = ReleaseVersion::new(0, 1, 0);
    stage_opts.max_boot_attempts = 1;

    let m_core_v1 = signed_manifest_for_file(
        &TestManifestSpec {
            channel: UpdateChannel::Release,
            component: ComponentKind::Core,
            version: ReleaseVersion::new(0, 3, 0),
            build_seq: 0,
            storage_schema: DEFAULT_STORAGE_SCHEMA,
            key_id: "release-key-1",
        },
        &core_v1_bin,
        &seed,
    );
    let m_vision_v1 = signed_manifest_for_file(
        &TestManifestSpec {
            channel: UpdateChannel::Release,
            component: ComponentKind::Vision,
            version: ReleaseVersion::new(0, 1, 0),
            build_seq: 0,
            storage_schema: DEFAULT_STORAGE_SCHEMA,
            key_id: "release-key-1",
        },
        &vision_v1_bin,
        &seed,
    );
    let core_v1_staged = store
        .stage_signed_binary(
            &m_core_v1,
            &core_v1_bin,
            std::slice::from_ref(&trusted),
            &stage_opts,
        )
        .unwrap();
    let vision_v1_staged = store
        .stage_signed_binary(
            &m_vision_v1,
            &vision_v1_bin,
            std::slice::from_ref(&trusted),
            &stage_opts,
        )
        .unwrap();

    let mut config = SupervisorConfig::new(&root);
    config.poll_interval_ms = 20;
    config.launch_policy.release_keys = vec![trusted.clone()];
    config.core.args = child_helper_args();
    config.core.extra_env = vec![
        (CHILD_MODE_ENV.to_owned(), "healthy".to_owned()),
        (
            CHILD_SCENARIO_DIR_ENV.to_owned(),
            scenario_dir.display().to_string(),
        ),
    ];
    config.core.readiness_timeout_ms = 5_000;
    config.core.probation_ms = 100;
    config.core.stop_grace_ms = 2_000;

    let mut vision = ComponentConfig::new(ComponentKind::Vision);
    vision.args = child_helper_args();
    vision.extra_env = vec![
        (CHILD_MODE_ENV.to_owned(), "healthy".to_owned()),
        (
            CHILD_SCENARIO_DIR_ENV.to_owned(),
            scenario_dir.display().to_string(),
        ),
    ];
    vision.readiness_timeout_ms = 5_000;
    vision.probation_ms = 100;
    vision.stop_grace_ms = 2_000;
    config.vision = Some(vision);

    let mut handle = SupervisorHandle::start(config).expect("dual supervisor must start");
    let core_initial = handle
        .wait_until_running(ComponentKind::Core, 8_000)
        .expect("core must reach running");
    let vision_initial = handle
        .wait_until_running(ComponentKind::Vision, 8_000)
        .expect("vision must reach running");
    let core_pid_before = core_initial.pid.expect("core pid");
    assert_eq!(
        vision_initial.active_slot.as_ref(),
        Some(&vision_v1_staged.slot_id)
    );

    // Crashing Vision upgrade rolls back without interrupting Core PID.
    let m_vision_v2 = signed_manifest_for_file(
        &TestManifestSpec {
            channel: UpdateChannel::Release,
            component: ComponentKind::Vision,
            version: ReleaseVersion::new(0, 1, 1),
            build_seq: 0,
            storage_schema: DEFAULT_STORAGE_SCHEMA,
            key_id: "release-key-1",
        },
        &vision_v2_bin,
        &seed,
    );
    let vision_v2_staged = store
        .stage_signed_binary(
            &m_vision_v2,
            &vision_v2_bin,
            std::slice::from_ref(&trusted),
            &stage_opts,
        )
        .unwrap();
    fs::write(
        scenario_dir.join(format!("keeppeek-vision-{}.mode", vision_v2_staged.slot_id)),
        "crash_immediately",
    )
    .unwrap();
    let vis_req =
        write_control_request(&root, ComponentKind::Vision, ControlAction::ApplyPending).unwrap();
    assert!(matches!(
        wait_for_control_completion(&root, ComponentKind::Vision, &vis_req.request_id, 8_000),
        Err(ControlError::RolledBack { .. })
    ));
    assert_eq!(handle.snapshot().core.pid, Some(core_pid_before));

    // Stage Core 0.3.1 and trigger exit code 75 self-restart.
    let m_core_v2 = signed_manifest_for_file(
        &TestManifestSpec {
            channel: UpdateChannel::Release,
            component: ComponentKind::Core,
            version: ReleaseVersion::new(0, 3, 1),
            build_seq: 0,
            storage_schema: DEFAULT_STORAGE_SCHEMA,
            key_id: "release-key-1",
        },
        &core_v2_bin,
        &seed,
    );
    let core_v2_staged = store
        .stage_signed_binary(
            &m_core_v2,
            &core_v2_bin,
            std::slice::from_ref(&trusted),
            &stage_opts,
        )
        .unwrap();
    fs::write(scenario_dir.join("keeppeek-0.3.0.trigger_restart"), b"1").unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let core_snap = handle.snapshot().core;
        if core_snap.phase == ComponentPhase::Running
            && core_snap.active_slot.as_ref() == Some(&core_v2_staged.slot_id)
        {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for core v2 promotion via exit 75: {core_snap:?}"
        );
        thread::sleep(Duration::from_millis(30));
    }

    handle.stop();
    let rolled = store
        .manual_rollback(
            ComponentKind::Core,
            &LaunchPolicy {
                release_keys: vec![trusted],
                ..LaunchPolicy::default()
            },
        )
        .expect("manual rollback to core v1 must succeed");
    assert_eq!(rolled.core.active.as_ref(), Some(&core_v1_staged.slot_id));
    assert_eq!(rolled.core.previous.as_ref(), Some(&core_v2_staged.slot_id));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unsigned_main_does_not_poison_signed_main_floor_and_failed_component_recovers_via_control() {
    let dir = temp_dir("unsigned-main-and-failed-recovery");
    let root = dir.join("supervisor");
    let scenario_dir = dir.join("scenario");
    fs::create_dir_all(&scenario_dir).unwrap();
    let store = SlotStore::new(&root);
    let (main_seed, main_key) = test_signing_material(0x55, "main-key-1");

    // Staging and committing an unsigned `main` binary with a unix-timestamp build_seq must not
    // raise `main_floor`.
    let unsigned_bin = copy_test_exe_with_unique_tag(&dir, "unsigned-main-1");
    let unsigned_sha = hash_binary_file(&unsigned_bin).unwrap().1;
    let unsigned_staged = store
        .stage_unsigned_main_binary(
            &unsigned_bin,
            &keeppeek_supervisor::slots::UnsignedMainStageOptions {
                component: ComponentKind::Core,
                version: ReleaseVersion::new(0, 1, 0),
                build_seq: 1_780_000_000,
                expected_sha256_hex: &unsigned_sha,
                supervisor_version: ReleaseVersion::new(0, 1, 0),
                now_unix_secs: 1_780_000_000,
                max_boot_attempts: 2,
            },
        )
        .unwrap();
    let committed = store
        .commit_healthy(ComponentKind::Core, &unsigned_staged.slot_id)
        .unwrap();
    assert!(
        committed.core.main_floor.is_none(),
        "unsigned main commit must never advance main_floor"
    );

    // Subsequent signed `main` manifest with CI run_number build_seq = 1 must stage cleanly.
    let signed_bin = copy_test_exe_with_unique_tag(&dir, "signed-main-1");
    let signed_manifest = signed_manifest_for_file(
        &TestManifestSpec {
            channel: UpdateChannel::Main,
            component: ComponentKind::Core,
            version: ReleaseVersion::new(0, 1, 0),
            build_seq: 1,
            storage_schema: DEFAULT_STORAGE_SCHEMA,
            key_id: "main-key-1",
        },
        &signed_bin,
        &main_seed,
    );
    let signed_staged = store
        .stage_signed_binary(
            &signed_manifest,
            &signed_bin,
            std::slice::from_ref(&main_key),
            &StageOptions {
                expected_channel: UpdateChannel::Main,
                expected_platform: current_platform(),
                supervisor_version: ReleaseVersion::new(0, 1, 0),
                runner_protocol_version: CURRENT_RUNNER_PROTOCOL_VERSION,
                now_unix_secs: 1_750_000_000,
                allow_breaking: false,
                max_boot_attempts: 2,
            },
        )
        .expect("signed main build_seq=1 must not be blocked by earlier unsigned main build");
    let committed_signed = store
        .commit_healthy(ComponentKind::Core, &signed_staged.slot_id)
        .unwrap();
    assert_eq!(
        committed_signed.core.main_floor,
        Some(keeppeek_supervisor::version::MainBuildFloor::new(
            ReleaseVersion::new(0, 1, 0),
            1
        ))
    );

    // A supervisor whose component enters `Failed` (no binary available) recovers live via
    // `ApplyPending`.
    let failed_root = dir.join("failed-recovery-root");
    let mut cfg = SupervisorConfig::new(&failed_root);
    cfg.launch_policy.allow_local = true;
    cfg.enforce_root_acl = true;
    cfg.poll_interval_ms = 25;
    cfg.core.args = child_helper_args();
    cfg.core
        .extra_env
        .push((CHILD_MODE_ENV.to_owned(), "healthy".to_owned()));
    cfg.core.extra_env.push((
        CHILD_SCENARIO_DIR_ENV.to_owned(),
        scenario_dir.to_string_lossy().into_owned(),
    ));
    cfg.core.probation_ms = 250;
    cfg.core.readiness_timeout_ms = 5_000;
    let mut handle = SupervisorHandle::start(cfg).unwrap();
    assert!(matches!(
        handle.wait_until_running(ComponentKind::Core, 5_000),
        Err(keeppeek_supervisor::supervisor::SupervisorError::ComponentFailed { .. })
    ));

    // Stage a valid local binary and send ApplyPending while the component is in Failed state.
    let recovery_store = SlotStore::new(&failed_root);
    let good_bin = copy_test_exe_with_unique_tag(&dir, "recovered-core-v1");
    let staged = recovery_store
        .stage_local_binary(
            ComponentKind::Core,
            &good_bin,
            ReleaseVersion::new(0, 1, 0),
            1_750_000_000,
            2,
        )
        .unwrap();
    let req = write_control_request(
        &failed_root,
        ComponentKind::Core,
        ControlAction::ApplyPending,
    )
    .unwrap();
    let recovered =
        wait_for_control_completion(&failed_root, ComponentKind::Core, &req.request_id, 8_000)
            .expect("Failed component must recover live when ApplyPending is issued");
    assert_eq!(recovered.phase, ComponentPhase::Running);
    assert_eq!(recovered.active_slot.as_ref(), Some(&staged.slot_id));

    handle.stop();
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn unix_acl_check_rejects_world_writable_root() {
    use std::os::unix::fs::PermissionsExt;

    let dir = temp_dir("acl-world-writable");
    let root = dir.join("supervisor");
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(verify_supervisor_root_acl(&root).is_err());
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    assert!(verify_supervisor_root_acl(&root).is_ok());
    let _ = fs::remove_dir_all(&dir);
}

type MockHttpRoute = (u16, Vec<(String, String)>, Vec<u8>);

struct LoopbackReleaseServer {
    base_url: String,
    routes: Arc<Mutex<HashMap<String, MockHttpRoute>>>,
    hits: Arc<Mutex<HashMap<String, usize>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LoopbackReleaseServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback mock server");
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();
        let routes: Arc<Mutex<HashMap<String, MockHttpRoute>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let hits: Arc<Mutex<HashMap<String, usize>>> = Arc::new(Mutex::new(HashMap::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let srv_routes = Arc::clone(&routes);
        let srv_hits = Arc::clone(&hits);
        let srv_stop = Arc::clone(&stop);

        let handle = thread::spawn(move || {
            while !srv_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => serve_mock_connection(stream, &srv_routes, &srv_hits),
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            routes,
            hits,
            stop,
            handle: Some(handle),
        }
    }

    fn set_route(&self, path: &str, status: u16, headers: Vec<(String, String)>, body: Vec<u8>) {
        self.routes
            .lock()
            .unwrap()
            .insert(path.to_owned(), (status, headers, body));
    }

    fn hit_count(&self, path: &str) -> usize {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }

    fn transport(&self) -> LoopbackTestTransport {
        LoopbackTestTransport {
            api_base: self.base_url.clone(),
            counter: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl Drop for LoopbackReleaseServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_mock_connection(
    mut stream: TcpStream,
    routes: &Arc<Mutex<HashMap<String, MockHttpRoute>>>,
    hits: &Arc<Mutex<HashMap<String, usize>>>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(&stream);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let path = req_line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let mut if_none_match = None;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line).unwrap_or(0);
        if read == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("if-none-match")
        {
            if_none_match = Some(v.trim().to_owned());
        }
    }
    *hits.lock().unwrap().entry(path.clone()).or_insert(0) += 1;
    let (mut status, headers, mut body) = routes
        .lock()
        .unwrap()
        .get(&path)
        .cloned()
        .unwrap_or_else(|| (404, Vec::new(), b"not found".to_vec()));
    if let Some(tag) = if_none_match
        && headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("etag") && v == &tag)
    {
        status = 304;
        body.clear();
    }
    let mut resp = format!(
        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        resp.push_str(&format!("{k}: {v}\r\n"));
    }
    resp.push_str("\r\n");
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

struct LoopbackTestTransport {
    api_base: String,
    counter: Arc<AtomicUsize>,
}

impl ReleaseTransport for LoopbackTestTransport {
    fn api_base(&self) -> &str {
        &self.api_base
    }

    fn get(
        &self,
        url: &str,
        accept: &str,
        if_none_match: Option<&str>,
    ) -> Result<TransportResponse, FetchError> {
        let _ = self.counter.fetch_add(1, Ordering::Relaxed);
        let rest = url
            .strip_prefix("http://")
            .ok_or_else(|| FetchError::DisallowedUrl {
                url: url.to_owned(),
                detail: "loopback test transport accepts only http://127.0.0.1".to_owned(),
            })?;
        let (host_port, path) = rest
            .find('/')
            .map_or((rest, "/"), |idx| (&rest[..idx], &rest[idx..]));
        if !host_port.starts_with("127.0.0.1:") {
            return Err(FetchError::DisallowedUrl {
                url: url.to_owned(),
                detail: "non-loopback host blocked".to_owned(),
            });
        }
        let mut stream =
            TcpStream::connect(host_port).map_err(|err| FetchError::Transport(err.to_string()))?;
        let mut req = format!(
            "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nAccept: {accept}\r\nConnection: close\r\n"
        );
        if let Some(etag) = if_none_match {
            req.push_str(&format!("If-None-Match: {etag}\r\n"));
        }
        req.push_str("\r\n");
        stream
            .write_all(req.as_bytes())
            .map_err(|err| FetchError::Transport(err.to_string()))?;
        let mut raw = Vec::new();
        stream
            .read_to_end(&mut raw)
            .map_err(|err| FetchError::Transport(err.to_string()))?;
        let header_end = raw
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or_else(|| FetchError::InvalidResponse("malformed HTTP response".to_owned()))?;
        let header_text = std::str::from_utf8(&raw[..header_end])
            .map_err(|err| FetchError::InvalidResponse(err.to_string()))?;
        let mut lines = header_text.lines();
        let status_line = lines
            .next()
            .ok_or_else(|| FetchError::InvalidResponse("missing status line".to_owned()))?;
        let status = status_line
            .split_whitespace()
            .nth(1)
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| FetchError::InvalidResponse("invalid HTTP status".to_owned()))?;
        let mut etag = None;
        let mut content_length = None;
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                if k.eq_ignore_ascii_case("etag") {
                    etag = Some(v.trim().to_owned());
                } else if k.eq_ignore_ascii_case("content-length") {
                    content_length = v.trim().parse::<u64>().ok();
                }
            }
        }
        let body = raw[header_end + 4..].to_vec();
        Ok(TransportResponse {
            status,
            etag,
            content_length,
            body: Box::new(Cursor::new(body)),
        })
    }
}

fn publish_master_build_on_server(
    server: &LoopbackReleaseServer,
    binary_path: &Path,
    seed: &[u8; 32],
    key_id: &str,
    build_seq: u64,
    commit_sha: &str,
    runner_protocol_version: u32,
) -> String {
    let platform = current_platform();
    let ext = if platform.starts_with("windows-") {
        ".exe"
    } else {
        ""
    };
    let installer_name = if platform.starts_with("windows-") {
        format!("keeppeek-master-{platform}-installer.exe")
    } else if platform.starts_with("macos-") {
        format!("keeppeek-master-{platform}.dmg")
    } else {
        format!("keeppeek-master-{platform}.tar.gz")
    };
    let (size_bytes, sha256_hex) = hash_binary_file(binary_path).unwrap();
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let manifest = sign_manifest(
        ReleaseManifestPayload {
            schema_version: MANIFEST_SCHEMA_VERSION_V2,
            channel: UpdateChannel::Main,
            component: ComponentKind::Core,
            version: ReleaseVersion::new(0, 1, 0),
            build_seq,
            commit_sha: commit_sha.to_owned(),
            storage_schema: DEFAULT_STORAGE_SCHEMA,
            runner_protocol_version,
            min_supervisor_version: None,
            platform: platform.clone(),
            binary_name: ComponentKind::Core.current_binary_file_name().to_owned(),
            sha256_hex: sha256_hex.clone(),
            size_bytes,
            schema_compatibility: SchemaCompatibility::ExpandContract,
            issued_at_unix_secs: now_secs.saturating_sub(60),
            expires_at_unix_secs: now_secs.saturating_add(86_400),
            signing_key_id: key_id.to_owned(),
        },
        seed,
    )
    .unwrap();
    let release_json = serde_json::json!({
        "tag_name": "master",
        "html_url": "https://github.com/xnorpx/keeppeek/releases/tag/master",
        "draft": false,
        "prerelease": true,
        "assets": [
            { "name": format!("keeppeek-master-{platform}.manifest.json"), "browser_download_url": format!("{}/manifest", server.base_url) },
            { "name": format!("keeppeek-master-{platform}{ext}"), "browser_download_url": format!("{}/binary", server.base_url) },
            { "name": installer_name, "browser_download_url": "https://github.com/xnorpx/keeppeek/releases/download/master/keeppeek-master-installer.exe" }
        ]
    });
    server.set_route(
        "/repos/xnorpx/keeppeek/releases/tags/master",
        200,
        vec![("ETag".to_owned(), format!("\"master-seq-{build_seq}\""))],
        serde_json::to_vec(&release_json).unwrap(),
    );
    server.set_route(
        "/manifest",
        200,
        Vec::new(),
        serde_json::to_vec(&manifest).unwrap(),
    );
    server.set_route("/binary", 200, Vec::new(), fs::read(binary_path).unwrap());
    sha256_hex
}

#[test]
fn runtime_autoupdate_manual_notify_auto_apply_breaking_and_installer_upgrade_work_end_to_end() {
    let dir = temp_dir("runtime-autoupdate-e2e");
    let root = dir.join("supervisor");
    let config_path = dir.join("config.toml");
    let fallback_bin = copy_test_exe_with_unique_tag(&dir, "installer-v1");
    let build_101_bin = copy_test_exe_with_unique_tag(&dir, "master-101");
    let build_102_bin = copy_test_exe_with_unique_tag(&dir, "master-102");
    let build_103_breaking_bin = copy_test_exe_with_unique_tag(&dir, "master-103-breaking");
    let installer_v2_bin = copy_test_exe_with_unique_tag(&dir, "installer-v2-fresh");

    let (main_seed, main_key) = test_signing_material(0x88, "main-e2e-key");
    let server = LoopbackReleaseServer::start();
    let sha_101 = publish_master_build_on_server(
        &server,
        &build_101_bin,
        &main_seed,
        "main-e2e-key",
        101,
        "1010101010abcdef",
        CURRENT_RUNNER_PROTOCOL_VERSION,
    );

    // 1. Start in `manual` mode -> zero background network requests.
    fs::write(
        &config_path,
        "[updates]\nchannel = \"main\"\nmode = \"manual\"\n",
    )
    .unwrap();
    let make_config = || {
        let mut cfg = SupervisorConfig::new(&root);
        cfg.poll_interval_ms = 20;
        cfg.launch_policy.main_keys = vec![main_key.clone()];
        cfg.core.fallback_binary = Some(fallback_bin.clone());
        cfg.core.args = child_helper_args();
        cfg.core
            .extra_env
            .push((CHILD_MODE_ENV.to_owned(), "healthy".to_owned()));
        cfg.core.readiness_timeout_ms = 5_000;
        cfg.core.probation_ms = 120;
        cfg.core.stop_grace_ms = 2_000;
        cfg.auto_update.config_path = Some(config_path.clone());
        cfg.auto_update.startup_delay = Duration::from_millis(20);
        cfg.auto_update.check_interval = Duration::from_millis(40);
        cfg.auto_update.error_backoff_initial = Duration::from_millis(40);
        cfg.auto_update.error_backoff_max = Duration::from_millis(120);
        cfg.auto_update.backend = UpdateBackend::custom(server.transport());
        cfg
    };

    let mut handle = SupervisorHandle::start(make_config()).expect("supervisor must start");
    let initial = handle
        .wait_until_running(ComponentKind::Core, 8_000)
        .expect("fallback child must reach running");
    assert_eq!(initial.running_slot, None);
    let initial_pid = initial.pid.expect("initial pid");
    thread::sleep(Duration::from_millis(120));
    assert_eq!(
        server.hit_count("/repos/xnorpx/keeppeek/releases/tags/master"),
        0,
        "manual mode must not perform background checks"
    );
    assert_eq!(server.hit_count("/binary"), 0);

    // 2. On-demand `ControlAction::ApplyUpdate` in manual mode downloads, verifies, stages & hot-swaps!
    let apply_req = write_control_request(
        &root,
        ComponentKind::Core,
        ControlAction::ApplyUpdate {
            channel: UpdateChannel::Main,
        },
    )
    .unwrap();
    let after_apply =
        wait_for_control_completion(&root, ComponentKind::Core, &apply_req.request_id, 12_000)
            .expect("ApplyUpdate must stage and hot-swap cleanly");
    assert_ne!(after_apply.pid, Some(initial_pid));
    let slot_101 = after_apply.active_slot.clone().expect("active slot 101");
    assert_eq!(slot_101.build_seq(), Some(101));
    assert_eq!(server.hit_count("/binary"), 1);
    let live_after_101 = read_live_status(&root).unwrap().expect("live status");
    assert_eq!(live_after_101.update_state, SupervisorUpdateState::Idle);
    let check_101 = live_after_101.last_check.as_ref().expect("last_check 101");
    assert!(is_cached_check_up_to_date(
        ReleaseVersion::new(0, 1, 0),
        Some(101),
        Some("1010101010abcdef"),
        Some(&sha_101),
        check_101,
    ));

    // 3. Publish build 102 and switch to `notify` via `ReloadPolicy`: checks without swapping.
    let sha_102 = publish_master_build_on_server(
        &server,
        &build_102_bin,
        &main_seed,
        "main-e2e-key",
        102,
        "1020202020abcdef",
        CURRENT_RUNNER_PROTOCOL_VERSION,
    );
    fs::write(
        &config_path,
        "[updates]\nchannel = \"main\"\nmode = \"notify\"\n",
    )
    .unwrap();
    let reload_notify =
        write_control_request(&root, ComponentKind::Core, ControlAction::ReloadPolicy).unwrap();
    let notify_snap =
        wait_for_control_completion(&root, ComponentKind::Core, &reload_notify.request_id, 5_000)
            .expect("ReloadPolicy must complete without restarting child");
    assert_eq!(notify_snap.pid, after_apply.pid);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let live = read_live_status(&root).unwrap().expect("live status");
        if live
            .last_check
            .as_ref()
            .and_then(|item| item.remote_build_seq)
            == Some(102)
        {
            assert!(!is_cached_check_up_to_date(
                ReleaseVersion::new(0, 1, 0),
                Some(101),
                Some("1010101010abcdef"),
                Some(&sha_101),
                live.last_check.as_ref().unwrap(),
            ));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for notify check of build 102"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        server.hit_count("/binary"),
        1,
        "notify mode must never download binary"
    );
    assert_eq!(handle.snapshot().core.pid, after_apply.pid);

    // 4. Switch to `auto` via `ReloadPolicy`: downloads ONLY binary+manifest, hot-swaps live to 102!
    fs::write(
        &config_path,
        "[updates]\nchannel = \"main\"\nmode = \"auto\"\n",
    )
    .unwrap();
    let reload_auto =
        write_control_request(&root, ComponentKind::Core, ControlAction::ReloadPolicy).unwrap();
    let _ = wait_for_control_completion(&root, ComponentKind::Core, &reload_auto.request_id, 5_000)
        .expect("ReloadPolicy to auto must complete");

    let deadline = Instant::now() + Duration::from_secs(12);
    let pid_102 = loop {
        let snap = handle.snapshot();
        if snap.core.phase == ComponentPhase::Running
            && snap
                .core
                .active_slot
                .as_ref()
                .and_then(keeppeek_supervisor::version::SlotId::build_seq)
                == Some(102)
            && snap.update_state == SupervisorUpdateState::Idle
        {
            let check_102 = snap.last_check.as_ref().expect("last_check 102");
            assert!(is_cached_check_up_to_date(
                ReleaseVersion::new(0, 1, 0),
                Some(102),
                Some("1020202020abcdef"),
                Some(&sha_102),
                check_102,
            ));
            break snap.core.pid.expect("pid 102");
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for auto-update to build 102: {snap:?}"
        );
        thread::sleep(Duration::from_millis(30));
    };
    assert_ne!(Some(pid_102), after_apply.pid);
    assert_eq!(server.hit_count("/binary"), 2);

    // 5. Publish build 103 with breaking runner protocol v2: Auto MUST NOT download or swap!
    let _ = publish_master_build_on_server(
        &server,
        &build_103_breaking_bin,
        &main_seed,
        "main-e2e-key",
        103,
        "1030303030abcdef",
        CURRENT_RUNNER_PROTOCOL_VERSION + 1,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let live = read_live_status(&root).unwrap().expect("live status");
        if live
            .last_check
            .as_ref()
            .and_then(|item| item.remote_build_seq)
            == Some(103)
        {
            let check_103 = live.last_check.as_ref().unwrap();
            assert!(check_103.requires_fresh_install);
            assert!(
                check_103
                    .breaking_runner_reason
                    .as_deref()
                    .is_some_and(|reason| reason.contains("runner protocol v2"))
            );
            assert!(check_103.installer_url.is_some());
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for breaking build 103 check"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        server.hit_count("/binary"),
        2,
        "breaking runner update must never download binary"
    );
    assert_eq!(handle.snapshot().core.pid, Some(pid_102));

    // 6. Fresh installer replacing fallback binary supersedes stale active slot 102 on next start!
    handle.stop();
    fs::write(
        &config_path,
        "[updates]\nchannel = \"main\"\nmode = \"manual\"\n",
    )
    .unwrap();
    fs::copy(&installer_v2_bin, &fallback_bin).unwrap();
    let mut handle2 =
        SupervisorHandle::start(make_config()).expect("supervisor restart after installer");
    let post_installer = handle2
        .wait_until_running(ComponentKind::Core, 8_000)
        .expect("fresh fallback binary must boot cleanly");
    assert_eq!(post_installer.running_slot, None);
    assert_eq!(post_installer.active_slot, None);

    handle2.stop();
    drop(server);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn apply_update_rejected_during_probation_and_manual_disk_poll_heals_missed_reload() {
    let dir = temp_dir("probation-guard-and-manual-poll");
    let root = dir.join("supervisor");
    let config_path = dir.join("config.toml");
    let fallback_bin = copy_test_exe_with_unique_tag(&dir, "fallback-base");
    let build_201_bin = copy_test_exe_with_unique_tag(&dir, "master-201-probation");
    let build_202_bin = copy_test_exe_with_unique_tag(&dir, "master-202-during-probation");

    let (main_seed, main_key) = test_signing_material(0x99, "main-probation-key");
    let server = LoopbackReleaseServer::start();
    let _ = publish_master_build_on_server(
        &server,
        &build_201_bin,
        &main_seed,
        "main-probation-key",
        201,
        "2010101010abcdef",
        CURRENT_RUNNER_PROTOCOL_VERSION,
    );

    // Start in `manual` mode with a 1-hour network check interval and fast 40ms local policy poll.
    fs::write(
        &config_path,
        "[updates]\nchannel = \"main\"\nmode = \"manual\"\n",
    )
    .unwrap();
    let mut cfg = SupervisorConfig::new(&root);
    cfg.poll_interval_ms = 20;
    cfg.launch_policy.main_keys = vec![main_key];
    cfg.core.fallback_binary = Some(fallback_bin);
    cfg.core.args = child_helper_args();
    cfg.core
        .extra_env
        .push((CHILD_MODE_ENV.to_owned(), "healthy".to_owned()));
    cfg.core.readiness_timeout_ms = 5_000;
    cfg.core.probation_ms = 1_500;
    cfg.core.stop_grace_ms = 2_000;
    cfg.auto_update.config_path = Some(config_path.clone());
    cfg.auto_update.startup_delay = Duration::from_millis(20);
    cfg.auto_update.check_interval = Duration::from_secs(3_600);
    cfg.auto_update.manual_policy_poll_interval = Duration::from_millis(40);
    cfg.auto_update.backend = UpdateBackend::custom(server.transport());

    let mut handle = SupervisorHandle::start(cfg).expect("supervisor must start");
    let _ = handle
        .wait_until_running(ComponentKind::Core, 8_000)
        .expect("fallback child must reach running");

    // 1. Even with 40ms local disk policy polling, `manual` mode makes ZERO network requests.
    thread::sleep(Duration::from_millis(160));
    assert_eq!(
        server.hit_count("/repos/xnorpx/keeppeek/releases/tags/master"),
        0,
        "manual local disk poll must never hit the network"
    );

    // 2. Stage build 201 via `ApplyUpdate` and wait until core enters `Probation` (1.5s window).
    let apply_201 = write_control_request(
        &root,
        ComponentKind::Core,
        ControlAction::ApplyUpdate {
            channel: UpdateChannel::Main,
        },
    )
    .unwrap();
    let probation_deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let snap = handle.snapshot();
        if snap.core.phase == ComponentPhase::Probation {
            assert_eq!(
                snap.core
                    .pending_slot
                    .as_ref()
                    .and_then(keeppeek_supervisor::version::SlotId::build_seq),
                Some(201)
            );
            break;
        }
        assert!(
            Instant::now() < probation_deadline,
            "timed out waiting for build 201 to enter probation: {snap:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(server.hit_count("/binary"), 1);

    // Publish build 202 while build 201 is actively probating, and issue another `ApplyUpdate`.
    let _ = publish_master_build_on_server(
        &server,
        &build_202_bin,
        &main_seed,
        "main-probation-key",
        202,
        "2020202020abcdef",
        CURRENT_RUNNER_PROTOCOL_VERSION,
    );
    let _ = write_control_request(
        &root,
        ComponentKind::Core,
        ControlAction::ApplyUpdate {
            channel: UpdateChannel::Main,
        },
    )
    .unwrap();

    // S2: The second `ApplyUpdate` must be rejected without downloading or overwriting pending 201.
    let reject_deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let snap = handle.snapshot();
        if snap.last_update_error.as_deref() == Some("update in progress, retry") {
            assert_eq!(server.hit_count("/binary"), 1);
            assert_eq!(
                snap.core
                    .pending_slot
                    .as_ref()
                    .and_then(keeppeek_supervisor::version::SlotId::build_seq),
                Some(201)
            );
            break;
        }
        assert!(
            Instant::now() < reject_deadline,
            "timed out waiting for busy probation rejection: {snap:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }

    // Build 201 finishes probation cleanly and promotes to active, clearing the transient error.
    let promoted =
        wait_for_control_completion(&root, ComponentKind::Core, &apply_201.request_id, 8_000)
            .expect("build 201 probation must commit cleanly");
    assert_eq!(
        promoted
            .active_slot
            .as_ref()
            .and_then(keeppeek_supervisor::version::SlotId::build_seq),
        Some(201)
    );
    assert_eq!(server.hit_count("/binary"), 1);
    let after_commit = handle.snapshot();
    assert_eq!(after_commit.update_state, SupervisorUpdateState::Idle);
    assert_eq!(after_commit.last_update_error, None);

    // 3. S3: Edit config.toml to `notify` WITHOUT sending `ReloadPolicy` IPC; the 40ms local disk
    // poll must pick up the change and immediately run a `notify` check for build 202 (even with a
    // 1-hour `check_interval`).
    fs::write(
        &config_path,
        "[updates]\nchannel = \"main\"\nmode = \"notify\"\n",
    )
    .unwrap();
    let notify_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let live = read_live_status(&root).unwrap().expect("live status");
        if live
            .last_check
            .as_ref()
            .and_then(|item| item.remote_build_seq)
            == Some(202)
        {
            assert_eq!(
                live.update_policy.mode,
                keeppeek_supervisor::control::UpdatePolicyMode::Notify
            );
            break;
        }
        assert!(
            Instant::now() < notify_deadline,
            "timed out waiting for manual disk poll to pick up notify mode and check build 202"
        );
        thread::sleep(Duration::from_millis(25));
    }
    assert_eq!(
        server.hit_count("/binary"),
        1,
        "notify mode discovered via disk poll must not download binary"
    );

    // 4. NIT: Switching `notify -> manual -> notify` via `ReloadPolicy` triggers a prompt check
    // without waiting the 1-hour `check_interval`.
    fs::write(
        &config_path,
        "[updates]\nchannel = \"main\"\nmode = \"manual\"\n",
    )
    .unwrap();
    let to_manual =
        write_control_request(&root, ComponentKind::Core, ControlAction::ReloadPolicy).unwrap();
    let _ = wait_for_control_completion(&root, ComponentKind::Core, &to_manual.request_id, 5_000)
        .expect("reload to manual");
    let checks_before = server.hit_count("/repos/xnorpx/keeppeek/releases/tags/master");
    fs::write(
        &config_path,
        "[updates]\nchannel = \"main\"\nmode = \"notify\"\n",
    )
    .unwrap();
    let to_notify =
        write_control_request(&root, ComponentKind::Core, ControlAction::ReloadPolicy).unwrap();
    let _ = wait_for_control_completion(&root, ComponentKind::Core, &to_notify.request_id, 5_000)
        .expect("reload to notify");
    let prompt_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if server.hit_count("/repos/xnorpx/keeppeek/releases/tags/master") > checks_before {
            break;
        }
        assert!(
            Instant::now() < prompt_deadline,
            "Manual -> Notify reload must check promptly instead of waiting 1 hour"
        );
        thread::sleep(Duration::from_millis(20));
    }

    handle.stop();
    drop(server);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn degraded_http_server_activates_on_crash_loop_and_releases_port_on_recovery() {
    let dir = temp_dir("degraded-server-handoff");
    let root = dir.join("supervisor");
    let scenario_dir = dir.join("scenario");
    fs::create_dir_all(&scenario_dir).unwrap();
    let child_bin = copy_test_exe_with_unique_tag(&dir, "degraded-core");
    let log_path = dir.join("keeppeek-service.log");
    fs::write(
        &log_path,
        "2026-12-27T17:29:50Z INFO starting KeepPeek thin SCM supervisor\n\
         2026-12-27T17:29:59Z ERROR rtsp://admin:topsecret@192.168.1.50/stream failed\n",
    )
    .unwrap();

    // Reserve an unused loopback port, then drop the probe listener so the degraded server binds it.
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let bind_addr = probe.local_addr().unwrap();
    drop(probe);

    fs::write(
        scenario_dir.join("keeppeek-fallback.mode"),
        "crash_immediately",
    )
    .unwrap();

    let mut cfg = SupervisorConfig::new(&root);
    cfg.core.fallback_binary = Some(child_bin);
    cfg.core.args = child_helper_args();
    cfg.core.extra_env = vec![
        (CHILD_MODE_ENV.to_owned(), "healthy".to_owned()),
        (
            CHILD_SCENARIO_DIR_ENV.to_owned(),
            scenario_dir.display().to_string(),
        ),
    ];
    cfg.core.restart_backoff_ms = 50;
    cfg.core.crash_loop_max_exits = 3;
    cfg.core.crash_loop_window_ms = 30_000;
    cfg.degraded_server = Some(keeppeek_supervisor::degraded::DegradedServerConfig {
        bind_addr: Some(bind_addr),
        config_path: None,
        log_file_path: Some(log_path),
        service_version: "0.1.0 (integration)".to_owned(),
        redactor: None,
        access_key: None,
    });

    let mut handle = SupervisorHandle::start(cfg).expect("supervisor must start");
    let fail_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if handle.snapshot().core.phase == ComponentPhase::Failed {
            break;
        }
        assert!(
            Instant::now() < fail_deadline,
            "timed out waiting for crash-loop transition into Failed"
        );
        thread::sleep(Duration::from_millis(25));
    }

    // Degraded server must answer 503 with redacted JSON + HTML diagnostics on the target port.
    let connect_deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        if let Ok(stream) = TcpStream::connect(bind_addr) {
            break stream;
        }
        assert!(
            Instant::now() < connect_deadline,
            "degraded HTTP server never started listening on {bind_addr}"
        );
        thread::sleep(Duration::from_millis(25));
    };
    stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut json_resp = String::new();
    stream.read_to_string(&mut json_resp).unwrap();
    assert!(json_resp.starts_with("HTTP/1.1 503 Service Unavailable\r\n"));
    assert!(json_resp.contains("\"reason\": \"child_crash_loop\""));
    assert!(json_resp.contains("\"last_exit_code\": 9"));
    assert!(json_resp.contains("\"last_exit_hex\": \"0x00000009\""));

    let mut html_stream = TcpStream::connect(bind_addr).unwrap();
    html_stream
        .write_all(
            b"GET / HTTP/1.1\r\nHost: localhost\r\nAccept: text/html\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    let mut html_resp = String::new();
    html_stream.read_to_string(&mut html_resp).unwrap();
    assert!(html_resp.contains("KeepPeek Service Degraded"));
    assert!(html_resp.contains("rtsp://[REDACTED]@192.168.1.50/stream"));
    assert!(!html_resp.contains("topsecret"));

    // Recover by switching scenario to healthy and issuing Restart IPC.
    fs::write(scenario_dir.join("keeppeek-fallback.mode"), "healthy").unwrap();
    let req = write_control_request(&root, ComponentKind::Core, ControlAction::Restart).unwrap();
    let recovered = wait_for_control_completion(&root, ComponentKind::Core, &req.request_id, 8_000)
        .expect("core must recover after Restart control request");
    assert_eq!(recovered.phase, ComponentPhase::Running);

    // Port must have been released cleanly before child respawn.
    let rebound = TcpListener::bind(bind_addr)
        .expect("degraded HTTP server must release its port on recovery");
    drop(rebound);

    let persisted = SlotStore::new(&root).load_state().unwrap();
    assert_eq!(
        persisted.last_known_bind.as_deref(),
        Some(bind_addr.to_string().as_str())
    );

    handle.stop();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn post_probation_crash_loop_rolls_back_to_previous_slot_before_degraded_mode() {
    let dir = temp_dir("post-probation-auto-rollback");
    let root = dir.join("supervisor");
    let scenario_dir = dir.join("scenario");
    fs::create_dir_all(&scenario_dir).unwrap();

    let v1_bin = copy_test_exe_with_unique_tag(&dir, "ppr-v1");
    let v2_bin = copy_test_exe_with_unique_tag(&dir, "ppr-v2");
    let store = SlotStore::new(&root);
    let s1 = store
        .stage_local_binary(
            ComponentKind::Core,
            &v1_bin,
            ReleaseVersion::new(0, 1, 0),
            1_750_000_000,
            1,
        )
        .unwrap();
    store
        .commit_healthy(ComponentKind::Core, &s1.slot_id)
        .unwrap();

    let mut cfg = SupervisorConfig::new(&root);
    cfg.launch_policy.allow_local = true;
    cfg.core.args = child_helper_args();
    cfg.core.extra_env = vec![
        (CHILD_MODE_ENV.to_owned(), "healthy".to_owned()),
        (
            CHILD_SCENARIO_DIR_ENV.to_owned(),
            scenario_dir.display().to_string(),
        ),
    ];
    cfg.core.probation_ms = 200;
    cfg.core.restart_backoff_ms = 50;
    cfg.core.crash_loop_max_exits = 3;
    cfg.core.crash_loop_window_ms = 30_000;
    cfg.core.post_probation_rollback_window_secs = 3_600;

    let mut handle = SupervisorHandle::start(cfg).expect("supervisor must start on v1");
    handle
        .wait_until_running(ComponentKind::Core, 8_000)
        .expect("v1 must reach Running");

    // Stage and apply v2; v2 passes probation and promotes to active.
    let s2 = store
        .stage_local_binary(
            ComponentKind::Core,
            &v2_bin,
            ReleaseVersion::new(0, 2, 0),
            1_750_000_100,
            1,
        )
        .unwrap();
    let req =
        write_control_request(&root, ComponentKind::Core, ControlAction::ApplyPending).unwrap();
    let promoted = wait_for_control_completion(&root, ComponentKind::Core, &req.request_id, 8_000)
        .expect("v2 must pass probation and commit");
    assert_eq!(promoted.active_slot, Some(s2.slot_id.clone()));
    assert_eq!(promoted.previous_slot, Some(s1.slot_id.clone()));

    // Now simulate delayed post-probation crashes of v2: future spawns crash immediately, and
    // trigger the running v2 child to exit with code 42.
    fs::write(
        scenario_dir.join(format!("keeppeek-{}.mode", s2.slot_id.as_str())),
        "crash_immediately",
    )
    .unwrap();
    fs::write(scenario_dir.join("keeppeek-0.2.0.trigger_crash"), "1").unwrap();

    let rollback_deadline = Instant::now() + Duration::from_secs(12);
    loop {
        let snap = handle.snapshot().core;
        if snap.phase == ComponentPhase::Running && snap.running_slot.as_ref() == Some(&s1.slot_id)
        {
            assert!(snap.rollback_count >= 1);
            break;
        }
        assert!(
            Instant::now() < rollback_deadline,
            "timed out waiting for post-probation automatic rollback to v1; last snapshot={snap:?}"
        );
        thread::sleep(Duration::from_millis(40));
    }

    let final_state = store.load_state().unwrap();
    assert_eq!(final_state.core.active, Some(s1.slot_id));
    assert!(final_state.core.quarantined.contains(&s2.slot_id));

    handle.stop();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn child_panic_hook_reports_redacted_panic_to_supervisor_and_degraded_http_server() {
    let dir = temp_dir("child-panic-hook");
    let root = dir.join("supervisor");
    let child_bin = copy_test_exe_with_unique_tag(&dir, "panic-core");

    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let bind_addr = probe.local_addr().unwrap();
    drop(probe);

    let mut cfg = SupervisorConfig::new(&root);
    cfg.core.fallback_binary = Some(child_bin);
    cfg.core.args = child_helper_args();
    cfg.core.extra_env = vec![(CHILD_MODE_ENV.to_owned(), "panic_immediately".to_owned())];
    cfg.core.restart_backoff_ms = 50;
    cfg.core.crash_loop_max_exits = 2;
    cfg.core.crash_loop_window_ms = 30_000;
    cfg.degraded_server = Some(keeppeek_supervisor::degraded::DegradedServerConfig {
        bind_addr: Some(bind_addr),
        config_path: None,
        log_file_path: None,
        service_version: "0.1.0 (panic-test)".to_owned(),
        redactor: None,
        access_key: None,
    });

    let mut handle = SupervisorHandle::start(cfg).expect("supervisor must start");
    let fail_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if handle.snapshot().core.phase == ComponentPhase::Failed {
            break;
        }
        assert!(
            Instant::now() < fail_deadline,
            "timed out waiting for panicking child to enter Failed"
        );
        thread::sleep(Duration::from_millis(25));
    }

    let snap = handle.snapshot().core;
    let panic = snap
        .last_panic
        .expect("supervisor snapshot must capture child panic report");
    assert!(panic.message.contains("boom on"));
    assert!(
        panic
            .location
            .as_deref()
            .is_some_and(|loc| loc.contains("supervisor_integration.rs"))
    );

    let connect_deadline = Instant::now() + Duration::from_secs(5);
    let mut json_stream = loop {
        if let Ok(stream) = TcpStream::connect(bind_addr) {
            break stream;
        }
        assert!(Instant::now() < connect_deadline);
        thread::sleep(Duration::from_millis(25));
    };
    json_stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .unwrap();
    let mut json_resp = String::new();
    json_stream.read_to_string(&mut json_resp).unwrap();
    assert!(json_resp.contains("\"last_panic\""));
    assert!(json_resp.contains("rtsp://[REDACTED]@192.168.1.99/stream"));
    assert!(!json_resp.contains("panicleak"));

    let mut html_stream = TcpStream::connect(bind_addr).unwrap();
    html_stream
        .write_all(
            b"GET / HTTP/1.1\r\nHost: localhost\r\nAccept: text/html\r\nConnection: close\r\n\r\n",
        )
        .unwrap();
    let mut html_resp = String::new();
    html_stream.read_to_string(&mut html_resp).unwrap();
    assert!(html_resp.contains("Last Child Panic"));
    assert!(html_resp.contains("rtsp://[REDACTED]@192.168.1.99/stream"));
    assert!(!html_resp.contains("panicleak"));

    // Unauthenticated proxied/remote requests must not see panic details.
    let mut remote_stream = TcpStream::connect(bind_addr).unwrap();
    remote_stream
        .write_all(
            b"GET /health HTTP/1.1\r\nHost: example.com\r\nX-Forwarded-For: 203.0.113.10\r\n\r\n",
        )
        .unwrap();
    let mut remote_resp = String::new();
    remote_stream.read_to_string(&mut remote_resp).unwrap();
    assert!(!remote_resp.contains("last_panic"));
    assert!(!remote_resp.contains("boom on"));

    handle.stop();
    let _ = fs::remove_dir_all(&dir);
}

struct MockHealthServer {
    addr: std::net::SocketAddr,
    status_code: Arc<std::sync::atomic::AtomicU16>,
    stop: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

impl MockHealthServer {
    fn start(initial_status: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let status_code = Arc::new(std::sync::atomic::AtomicU16::new(initial_status));
        let stop = Arc::new(AtomicBool::new(false));
        let loop_status = Arc::clone(&status_code);
        let loop_stop = Arc::clone(&stop);
        let join = thread::spawn(move || {
            while !loop_stop.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                        let mut buf = [0_u8; 256];
                        let _ = stream.read(&mut buf);
                        let code = loop_status.load(Ordering::Acquire);
                        let response = format!(
                            "HTTP/1.1 {code} Status\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                        );
                        let _ = stream.write_all(response.as_bytes());
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            addr,
            status_code,
            stop,
            join: Some(join),
        }
    }

    fn set_status(&self, code: u16) {
        self.status_code.store(code, Ordering::Release);
    }
}

impl Drop for MockHealthServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

#[test]
fn unhealthy_http_server_triggers_automatic_downgrade_during_and_after_probation() {
    let dir = temp_dir("http-health-auto-downgrade");
    let root = dir.join("supervisor");
    let v1_bin = copy_test_exe_with_unique_tag(&dir, "health-v1");
    let v2_bin = copy_test_exe_with_unique_tag(&dir, "health-v2");
    let v3_bin = copy_test_exe_with_unique_tag(&dir, "health-v3");

    let store = SlotStore::new(&root);
    let s1 = store
        .stage_local_binary(
            ComponentKind::Core,
            &v1_bin,
            ReleaseVersion::new(0, 1, 0),
            1_750_000_000,
            1,
        )
        .unwrap();
    store
        .commit_healthy(ComponentKind::Core, &s1.slot_id)
        .unwrap();

    let mock_http = MockHealthServer::start(200);
    let notices = Arc::new(Mutex::new(Vec::new()));
    let notices_cb = Arc::clone(&notices);

    let mut cfg = SupervisorConfig::new(&root);
    cfg.launch_policy.allow_local = true;
    cfg.core.args = child_helper_args();
    cfg.core.extra_env = vec![(CHILD_MODE_ENV.to_owned(), "healthy".to_owned())];
    cfg.core.probation_ms = 150;
    cfg.core.restart_backoff_ms = 50;
    cfg.core.health_probe_addr = Some(mock_http.addr);
    cfg.core.health_probe_interval_ms = 80;
    cfg.core.health_probe_max_failures = 2;
    cfg.core.post_probation_rollback_window_secs = 3_600;
    cfg.on_automatic_rollback = Some(keeppeek_supervisor::supervisor::RollbackCallback::new(
        move |notice| {
            notices_cb.lock().unwrap().push(notice.clone());
        },
    ));

    let mut handle = SupervisorHandle::start(cfg).expect("supervisor must start on v1");
    handle
        .wait_until_running(ComponentKind::Core, 8_000)
        .expect("v1 must reach Running");

    // 1. Probation failure: server returns HTTP 503 during v2 probation -> automatic downgrade to v1.
    let s2 = store
        .stage_local_binary(
            ComponentKind::Core,
            &v2_bin,
            ReleaseVersion::new(0, 2, 0),
            1_750_000_100,
            1,
        )
        .unwrap();
    mock_http.set_status(503);
    let req2 =
        write_control_request(&root, ComponentKind::Core, ControlAction::ApplyPending).unwrap();
    let err = wait_for_control_completion(&root, ComponentKind::Core, &req2.request_id, 8_000);
    assert!(
        matches!(err, Err(ControlError::RolledBack { .. })),
        "unhealthy HTTP 503 during probation must trigger automatic downgrade, got {err:?}"
    );
    mock_http.set_status(200);
    handle
        .wait_until_running(ComponentKind::Core, 8_000)
        .expect("downgraded v1 must return to Running");
    assert_eq!(
        store.load_state().unwrap().core.active,
        Some(s1.slot_id.clone())
    );
    assert!(
        store
            .load_state()
            .unwrap()
            .core
            .quarantined
            .contains(&s2.slot_id)
    );
    assert_eq!(notices.lock().unwrap().len(), 1);
    assert_eq!(notices.lock().unwrap()[0].failed_slot, s2.slot_id);
    assert_eq!(
        notices.lock().unwrap()[0].restored_slot,
        Some(s1.slot_id.clone())
    );

    // 2. Post-probation health failure: v3 passes probation with HTTP 200, then turns HTTP 500 ->
    // supervisor detects consecutive failed HTTP probes and downgrades back to v1.
    let s3 = store
        .stage_local_binary(
            ComponentKind::Core,
            &v3_bin,
            ReleaseVersion::new(0, 3, 0),
            1_750_000_200,
            1,
        )
        .unwrap();
    let req3 =
        write_control_request(&root, ComponentKind::Core, ControlAction::ApplyPending).unwrap();
    let promoted = wait_for_control_completion(&root, ComponentKind::Core, &req3.request_id, 8_000)
        .expect("healthy v3 must pass probation and promote");
    assert_eq!(promoted.active_slot, Some(s3.slot_id.clone()));

    mock_http.set_status(500);
    let downgrade_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let state = store.load_state().unwrap();
        let notice_count = notices.lock().unwrap().len();
        if state.core.active == Some(s1.slot_id.clone())
            && state.core.quarantined.contains(&s3.slot_id)
            && notice_count >= 2
        {
            break;
        }
        assert!(
            Instant::now() < downgrade_deadline,
            "timed out waiting for post-probation HTTP health downgrade from v3 to v1"
        );
        thread::sleep(Duration::from_millis(30));
    }
    mock_http.set_status(200);
    handle
        .wait_until_running(ComponentKind::Core, 8_000)
        .expect("v1 must resume Running after post-probation HTTP downgrade");
    let captured = notices.lock().unwrap();
    assert_eq!(captured.len(), 2);
    assert_eq!(captured[1].failed_slot, s3.slot_id);
    assert_eq!(captured[1].restored_slot, Some(s1.slot_id));
    assert!(captured[1].reason.contains("HTTP health probe"));

    handle.stop();
    drop(mock_http);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn supervisor_start_never_reports_stopped_before_shutdown() {
    let dir = temp_dir("startup-phase-starting");
    let root = dir.join("supervisor");
    let v1_bin = copy_test_exe_with_unique_tag(&dir, "startup-v1");

    let store = SlotStore::new(&root);
    let slot = store
        .stage_local_binary(
            ComponentKind::Core,
            &v1_bin,
            ReleaseVersion::new(0, 1, 0),
            1_750_000_000,
            1,
        )
        .unwrap();
    store
        .commit_healthy(ComponentKind::Core, &slot.slot_id)
        .unwrap();

    // 1. Healthy startup: immediate snapshot after start() must not be Stopped.
    let mut cfg = SupervisorConfig::new(&root);
    cfg.launch_policy.allow_local = true;
    cfg.core.args = child_helper_args();
    cfg.core.extra_env = vec![(CHILD_MODE_ENV.to_owned(), "healthy".to_owned())];

    let mut handle = SupervisorHandle::start(cfg).expect("supervisor must start");
    let immediate = handle.snapshot().core.phase;
    assert_ne!(
        immediate,
        ComponentPhase::Stopped,
        "freshly started supervisor must report Starting (or later), never Stopped"
    );

    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let phase = handle.snapshot().core.phase;
        assert_ne!(
            phase,
            ComponentPhase::Stopped,
            "active supervisor must never observe Stopped before stop() is called"
        );
        if phase == ComponentPhase::Running {
            break;
        }
        assert!(Instant::now() < deadline, "timed out waiting for Running");
        thread::sleep(Duration::from_millis(20));
    }

    handle.stop();
    assert_eq!(handle.snapshot().core.phase, ComponentPhase::Stopped);

    // 2. Failing startup into degraded mode: immediate snapshot is Starting and transitions to Failed, never Stopped.
    let mut degraded_cfg = SupervisorConfig::new(&root);
    degraded_cfg.launch_policy.allow_local = true;
    degraded_cfg.core.args = child_helper_args();
    degraded_cfg.core.extra_env = vec![(CHILD_MODE_ENV.to_owned(), "panic_immediately".to_owned())];
    degraded_cfg.core.restart_backoff_ms = 20;

    let mut degraded_handle =
        SupervisorHandle::start(degraded_cfg).expect("degraded supervisor must start");
    assert_ne!(
        degraded_handle.snapshot().core.phase,
        ComponentPhase::Stopped,
        "freshly started failing supervisor must not report Stopped"
    );

    let fail_deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let phase = degraded_handle.snapshot().core.phase;
        assert_ne!(
            phase,
            ComponentPhase::Stopped,
            "failing supervisor must transition to Failed, never Stopped"
        );
        if phase == ComponentPhase::Failed {
            break;
        }
        assert!(
            Instant::now() < fail_deadline,
            "timed out waiting for Failed"
        );
        thread::sleep(Duration::from_millis(20));
    }

    degraded_handle.stop();
    assert_eq!(
        degraded_handle.snapshot().core.phase,
        ComponentPhase::Stopped
    );
    let _ = fs::remove_dir_all(&dir);
}
