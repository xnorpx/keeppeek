//! Opt-in real HTTP/WebRTC owner for the isolated TLS browser authentication tests.

use super::*;
use crate::access::{external, oidc, oidc_transport};
use crate::storage::{
    RecordingCatalog, VideoCodec,
    volumes::{
        PlacementRule, PlacementStrategy, Volume, VolumeConfiguration, VolumeId, VolumeRole,
        VolumeState, root::Root, runtime::Manager,
    },
};
use std::io::BufRead;

/// Local OIDC provider wiring supplied by a test harness or standalone example binary.
#[doc(hidden)]
pub struct BrowserOidcServer {
    pub issuer: String,
    pub ca_certificate_der: Vec<u8>,
    pub set_mode: Box<dyn FnMut(bool, bool)>,
}

struct BrowserFixture {
    state: ServerState,
    oidc_config: external::Oidc,
    oidc_transport: oidc_transport::Transport,
    set_oidc_mode: Box<dyn FnMut(bool, bool)>,
    directory: PathBuf,
    origin: String,
    administrator: bool,
    available: bool,
    guest_recording: Option<GuestRecording>,
}

struct GuestRecording {
    catalog: Option<RecordingCatalog>,
    _manager: Manager,
    directory: PathBuf,
    start_ms: i64,
}

impl GuestRecording {
    fn open(origin: &str) -> (ServerState, Self) {
        let (directory, catalog, manager) = create_guest_volume(16 * 1024 * 1024);
        let (start_ms, end_ms) = write_guest_h264_recording(&directory, catalog.handle());
        let mut state = guest_camera_state();
        state.catalog = Some(catalog.handle());
        state.storage_config.long_term_path = directory.join("legacy");
        state.storage_config.volume_runtime = Some(Arc::new(manager.clone()));
        let config_path = write_guest_config(&mut state, &directory, origin);
        pin_guest_metadata(&mut state, &manager);
        state.sharing = Arc::new(sharing::Runtime::new(
            &config::load_config(&config_path).unwrap(),
        ));
        state.sharing.open(&state.storage_config).unwrap();
        let event = guest_timeline_event("guest-range-event", "127.0.0.1", start_ms, end_ms);
        catalog.handle().insert_event(event).unwrap();
        state = state.with_event_store(
            EventStore::new(catalog.handle(), &directory.join("event-thumbnails"), 0).unwrap(),
        );
        (
            state,
            Self {
                catalog: Some(catalog),
                _manager: manager,
                directory,
                start_ms,
            },
        )
    }
}

impl Drop for GuestRecording {
    fn drop(&mut self) {
        self.catalog.take().unwrap().shutdown();
        std::fs::remove_dir_all(&self.directory).unwrap();
    }
}

fn create_guest_volume(limit: u64) -> (PathBuf, RecordingCatalog, Manager) {
    let base = std::env::temp_dir();
    #[cfg(unix)]
    let base = std::fs::canonicalize(base).unwrap();
    let path = base.join(format!("keeppeek-auth-guest-vol-{}", Uuid::new_v4()));
    std::fs::create_dir(&path).unwrap();
    let root = path.join("primary");
    std::fs::create_dir(&root).unwrap();
    protect_fixture_dir(&root);
    let catalog = RecordingCatalog::open(&path.join("catalog.db")).unwrap();
    let primary_id = VolumeId::parse("primary").unwrap();
    let configuration = VolumeConfiguration {
        volumes: vec![Volume {
            id: primary_id.clone(),
            root,
            roles: vec![VolumeRole::Active, VolumeRole::Export],
            state: VolumeState::Enabled,
            priority: 0,
            capacity_bytes: Some(limit),
            minimum_free_bytes: 0,
            warning_free_bytes: 0,
            critical_free_bytes: 0,
            sources: vec![],
            groups: vec![],
        }],
        placement: [VolumeRole::Active, VolumeRole::Export]
            .into_iter()
            .map(|role| PlacementRule {
                role,
                source: None,
                group: None,
                candidates: vec![primary_id.clone()],
                strategy: PlacementStrategy::Priority,
                allow_fallback: false,
            })
            .collect(),
    };
    let manager = Manager::new(configuration, catalog.handle()).unwrap();
    (path, catalog, manager)
}

fn protect_fixture_dir(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("powershell.exe")
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-File"])
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/.github/scripts/protect-test-directory.ps1"
            ))
            .arg("-Directory")
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success(), "cannot protect auth guest fixture dir");
    }
}

fn load_h264_keyframe() -> bytes::Bytes {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("crates/test-camera/testdata/cc-4k-640x360-h264.mp4");
    let mut reader = mp4::read_mp4(std::fs::File::open(path).unwrap()).unwrap();
    let (&track_id, track) = reader
        .tracks()
        .iter()
        .find(|(_, track)| track.media_type().ok() == Some(mp4::MediaType::H264))
        .unwrap();
    let mp4::MediaConfig::AvcConfig(avc) = track.media_config_for_description(1).unwrap() else {
        panic!("guest fixture media must be H.264");
    };
    let sample = (1..=track.sample_count())
        .find_map(|id| {
            let sample = reader.read_sample(track_id, id).unwrap().unwrap();
            sample.is_sync.then_some(sample)
        })
        .unwrap();
    let mut data = Vec::new();
    for nal in [&avc.seq_param_set, &avc.pic_param_set] {
        data.extend_from_slice(&u32::try_from(nal.len()).unwrap().to_be_bytes());
        data.extend_from_slice(nal);
    }
    data.extend_from_slice(&sample.bytes);
    bytes::Bytes::from(data)
}

fn write_guest_h264_recording(directory: &Path, catalog: RecordingCatalogHandle) -> (i64, i64) {
    let started = Instant::now() - Duration::from_secs(2);
    let mut writer = crate::storage::medium_term::MediumTermWriter::create_with_catalog(
        &directory.join("recordings"),
        "front-door/sub",
        started,
        8 * 1024,
        catalog.clone(),
    )
    .unwrap();
    let payload = load_h264_keyframe();
    for frame in 0..2_u64 {
        let elapsed = Duration::from_secs(frame);
        writer
            .append_one(crate::storage::RecordingFrame {
                source_rtp: None,
                received_at: started + elapsed,
                timestamp: Some(elapsed),
                frame: crate::storage::MediaFrame::Video(crate::storage::VideoFrame {
                    codec: VideoCodec::H264,
                    is_keyframe: true,
                    width: 640,
                    height: 368,
                    data: payload.clone(),
                }),
            })
            .unwrap();
    }
    writer.finalize().unwrap();
    let fragments = catalog
        .media_fragments_in_range("front-door/sub", 0, i64::MAX)
        .unwrap();
    let last = fragments.last().unwrap();
    (
        fragments[0].start_ms,
        last.start_ms + i64::try_from(last.duration_ms).unwrap(),
    )
}

fn guest_camera_state() -> ServerState {
    let camera = CameraConfig {
        events: Default::default(),
        ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
        name: Some("front-door".to_owned()),
        display_name: Some("Front Door".to_owned()),
        manufacturer: None,
        username: String::new(),
        password: String::new(),
        onvif_port: None,
        http_port: None,
        main_rtsp_url: None,
        sub_rtsp_url: None,
        uid: None,
        backend: CameraBackend::Retina,
        transport: CameraTransport::Tcp,
        record_generic_motion_events: false,
        recording_mode: Default::default(),
        event_recording_duration_secs: 60,
        event_pre_recording_duration_secs: 0,
        event_recording_stream: Default::default(),
        recorded_audio: Default::default(),
        live_audio: Default::default(),
        tapo: None,
    };
    let mut state = ServerState::empty();
    state.cameras = Arc::new(RwLock::new(vec![camera_entry(&camera, None)]));
    state
}

fn write_guest_config(state: &mut ServerState, directory: &Path, origin: &str) -> PathBuf {
    let config_path = directory.join("camera-config.toml");
    let identity = Uuid::new_v4();
    config::write_private_file(
        &config_path,
        format!("[cameras.front]\nip = '127.0.0.1'\nprofile_identity = '{identity}'\n").as_bytes(),
    )
    .unwrap();
    state.camera_config_path = Some(config_path.clone());
    let mut settings: toml::Table = std::fs::read_to_string(&config_path)
        .unwrap()
        .parse()
        .unwrap();
    settings.insert(
        "sharing".into(),
        toml::Value::try_from(config::sharing::SharingConfig {
            enabled: true,
            public_origin: Some(origin.to_owned()),
            ..Default::default()
        })
        .unwrap(),
    );
    config::write_configuration_table(&config_path, &settings).unwrap();
    config_path
}

fn pin_guest_metadata(state: &mut ServerState, manager: &Manager) {
    let primary = &manager.configuration().volumes[0];
    let root = Root::open(&primary.root).unwrap();
    let identity = root.identity().clone();
    let handoff = Uuid::new_v4();
    let binding = crate::config::MetadataBinding {
        volume_id: primary.id.clone(),
        catalog_file: format!("catalog-{handoff}.db"),
        history_file: format!("exports-{handoff}.json"),
        catalog_id: Uuid::new_v4().to_string(),
        generation: 1,
        filesystem: identity.filesystem,
        root_identity: identity.directory,
    };
    root.initialize_history(&binding.history_file).unwrap();
    state.storage_config.recording_catalog_path = primary.root.join(&binding.catalog_file);
    state.storage_config.metadata = Some(binding);
}

fn guest_timeline_event(
    id: &str,
    camera_id: &str,
    start_ms: i64,
    end_ms: i64,
) -> crate::storage::metadata::TimelineEvent {
    crate::storage::metadata::TimelineEvent {
        id: id.to_owned(),
        revision: 1,
        camera_id: camera_id.to_owned(),
        stream: Some("main".to_owned()),
        source: crate::storage::metadata::EventSource::Camera,
        kind: "motion".to_owned(),
        start_time_ms: start_ms - 500,
        end_time_ms: Some(end_ms + 500),
        confidence: None,
        bbox: None,
        bbox_attachment_id: None,
        zone: None,
        text: None,
        payload: None,
        attachments: Vec::new(),
        canonical_attachment_id: None,
        icon_key: "motion".to_owned(),
        rejected_icon_key: None,
        thumbnail_filename: None,
        object: None,
        related_objects: Vec::new(),
        scene: None,
    }
}

impl BrowserFixture {
    fn new(origin: String, oidc_server: BrowserOidcServer) -> Self {
        let parsed = Url::parse(&origin).unwrap();
        assert_eq!(parsed.scheme(), "https");
        assert_eq!(parsed.host_str(), Some("127.0.0.1"));
        assert_eq!(parsed.origin().ascii_serialization(), origin);
        let directory =
            std::env::temp_dir().join(format!("keeppeek-browser-auth-{}", Uuid::new_v4()));
        std::fs::create_dir(&directory).unwrap();
        let (mut state, guest_recording) =
            if std::env::var_os("KEEPPEEK_GUEST_E2E_RECORDING").is_some() {
                let (state, recording) = GuestRecording::open(&origin);
                (state, Some(recording))
            } else {
                let mut state = ServerState::empty();
                state.camera_config_path = Some(directory.join("config.toml"));
                (state, None)
            };
        state.allowed_origins = Arc::new(HashSet::from([origin.clone()]));
        state.network_access = NetworkAccessPolicy::new(
            vec!["127.0.0.0/8".parse().unwrap(), "::1/128".parse().unwrap()],
            vec!["127.0.0.1/32".parse().unwrap()],
        );
        let (logging, dispatch) = LoggingService::for_test(
            crate::logging::LogFilterFile::new(directory.join("log-filter")),
            "info",
        );
        tracing::dispatcher::set_global_default(dispatch).unwrap();
        state.logging = Some(logging);
        let oidc_config: external::Oidc = toml::from_str(&format!(
            "issuer = '{}'\nclient_id = 'keeppeek'\nredirect_uri = '{origin}/auth/callback'\nprivate_networks = ['127.0.0.1/32']",
            oidc_server.issuer,
        ))
        .unwrap();
        let ca_cert = ureq::tls::Certificate::from_der(&oidc_server.ca_certificate_der).to_owned();
        let oidc_transport = oidc_transport::Transport::for_test(&oidc_config, ca_cert).unwrap();
        let mut fixture = Self {
            state,
            oidc_config,
            oidc_transport,
            set_oidc_mode: oidc_server.set_mode,
            directory,
            origin,
            administrator: false,
            available: true,
            guest_recording,
        };
        fixture.configure(false);
        fixture.state.access_manager = AccessManager::open_with_config_update(
            fixture.state.camera_config_path.as_ref().unwrap(),
            AccessKey::unset(),
            fixture.state.config_update.clone(),
        )
        .unwrap();
        fixture
    }

    fn configure(&self, proxy: bool) {
        let path = self.state.camera_config_path.as_ref().unwrap();
        let mut root = if self.guest_recording.is_some() {
            std::fs::read_to_string(path).unwrap().parse().unwrap()
        } else {
            toml::Table::new()
        };
        root.insert(
            "external_auth".into(),
            toml::Value::try_from(self.settings(proxy)).unwrap(),
        );
        config::write_configuration_table(path, &root).unwrap();
        let config = config::load_config(path).unwrap();
        let next = authentication::Registry::new(&config, self.state.api_session_policy);
        authentication::activate_configuration(&self.state, Some(next));
        *self.state.oidc_cache.lock().unwrap() = oidc::Cache::default();
        if !proxy {
            self.state
                .oidc_cache
                .lock()
                .unwrap()
                .get(1, "company", Instant::now(), || {
                    oidc::Provider::discover(&self.oidc_config, self.oidc_transport.clone())
                })
                .unwrap();
        }
        expire_api_sessions(&self.state);
    }

    fn settings(&self, proxy: bool) -> external::Config {
        let method = if proxy {
            external::Method::Proxy(external::Proxy {
                trusted_peers: vec!["127.0.0.1/32".parse().unwrap()],
                subject_header: "X-KeepPeek-Subject".into(),
                role_header: "X-KeepPeek-Role".into(),
                name_header: Some("X-KeepPeek-Name".into()),
                secret_header: None,
                shared_secret: None,
            })
        } else {
            external::Method::Oidc(self.oidc_config.clone())
        };
        let claim = if proxy { "role" } else { "groups" };
        let mappings = [
            (AccessRole::Administrator, "administrators", "administrator"),
            (AccessRole::User, "viewers", "user"),
        ]
        .into_iter()
        .map(|(role, oidc_value, proxy_value)| external::Mapping {
            claim: claim.into(),
            value: if proxy { proxy_value } else { oidc_value }.into(),
            role,
            camera_access: (role == AccessRole::User)
                .then(crate::access::CameraAccess::unrestricted),
        })
        .collect();
        external::Config {
            allowed_origins: vec![self.origin.clone()],
            bearer_enabled: false,
            bearer_transition_until_ms: None,
            providers: vec![external::Provider {
                id: "company".into(),
                name: "Fixture sign-in".into(),
                mappings,
                method,
            }],
        }
    }

    fn command(&mut self, command: &str) -> bool {
        match command {
            "stop" => return false,
            "outage" => self.available = false,
            "healthy" => self.available = true,
            "user" => self.administrator = false,
            "administrator" => self.administrator = true,
            "revoke" => revoke_browsers(&self.state),
            "proxy" => self.configure(true),
            "oidc" => self.configure(false),
            "audit" => println!(
                "KEEPPEEK_AUTH_AUDIT {}",
                serde_json::json!({
                    "audit": self.state.access_manager.list_audit(1_000),
                    "logs": self.state.logging.as_ref().unwrap().snapshot(None, 1_000),
                })
            ),
            _ => panic!("unknown browser fixture command"),
        }
        (self.set_oidc_mode)(self.available, self.administrator);
        println!("KEEPPEEK_AUTH_ACK {command}");
        true
    }
}

impl Drop for BrowserFixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.directory).unwrap();
    }
}

fn revoke_browsers(state: &ServerState) {
    use proto::external_authentication_command::Action;
    let result = administer(
        state,
        Action::ListSessions(proto::ListBrowserSessions {
            page_size: Some(32),
            page_token: String::new(),
        }),
    );
    let control_ok::Result::ExternalAuthenticationResult(result) = result else {
        panic!("unexpected administration response")
    };
    let Some(proto::external_authentication_result::Result::Sessions(result)) = result.result
    else {
        panic!("unexpected session response")
    };
    assert!(result.next_page_token.is_empty());
    for session in result.sessions {
        administer(
            state,
            Action::RevokeSession(proto::RevokeBrowserSession {
                session_id: session.session_id,
            }),
        );
    }
}

fn administer(
    state: &ServerState,
    action: proto::external_authentication_command::Action,
) -> control_ok::Result {
    authentication::admin::dispatch(
        state,
        SessionId::from_u64(0),
        &ApiPrincipal::local("127.0.0.1".parse().unwrap()),
        ClientClassificationReason::DirectLocal,
        proto::ExternalAuthenticationCommand {
            action: Some(action),
        },
    )
    .unwrap()
}

fn commands() -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::sync_channel(4);
    std::thread::spawn(move || {
        let input = std::io::BufReader::new(std::io::stdin().take(16 * 1024));
        for line in input.lines().take(64) {
            let line = line.unwrap();
            assert!(line.len() <= 1_024);
            let command: serde_json::Value = serde_json::from_str(&line).unwrap();
            if tx
                .send(command["command"].as_str().unwrap().to_owned())
                .is_err()
            {
                break;
            }
        }
    });
    rx
}

/// Runs the isolated TLS browser authentication fixture until `stop`, EOF, or deadline.
#[doc(hidden)]
pub fn run_browser_fixture(
    origin: String,
    oidc_server: BrowserOidcServer,
    write_certificate: impl FnOnce(&Path) -> (PathBuf, PathBuf),
) {
    let mut fixture = BrowserFixture::new(origin, oidc_server);
    let (certificate_path, key_path) = write_certificate(&fixture.directory);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let shutdown = Shutdown::new();
    let (mut router, router_tx) = crate::runtime::Router::new().unwrap();
    let (ready, bound) = mpsc::sync_channel(1);
    let worker_state = fixture.state.clone();
    let worker_shutdown = shutdown.clone();
    let server = std::thread::spawn(move || {
        serve_with_state_on_listener_ready(
            listener,
            worker_shutdown,
            router_tx,
            worker_state,
            ready,
        )
        .unwrap()
    });
    let backend = format!(
        "http://{}",
        bound.recv_timeout(Duration::from_secs(10)).unwrap()
    );
    println!(
        "KEEPPEEK_AUTH_FIXTURE {}",
        serde_json::json!({
            "backend": backend,
            "issuer": fixture.oidc_config.issuer,
            "certificate_path": certificate_path,
            "key_path": key_path,
            "guest_recording_start_ms": fixture.guest_recording.as_ref().map(|r| r.start_ms),
        })
    );
    let commands = commands();
    let deadline = Instant::now() + Duration::from_secs(600);
    while Instant::now() < deadline {
        router
            .wait_and_drain(Some(Duration::from_millis(10)))
            .unwrap();
        match commands.try_recv() {
            Ok(command) if !fixture.command(&command) => break,
            Ok(_) | Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => break,
        }
    }
    shutdown.cancel();
    server.join().unwrap();
}

#[cfg(test)]
fn write_test_certificate(directory: &Path) -> (PathBuf, PathBuf) {
    let (cert, key) = test_tapo::generate_self_signed_p256(vec!["127.0.0.1".into()]).unwrap();
    let certificate_path = directory.join("tls-cert.pem");
    let key_path = directory.join("tls-key.pem");
    for (path, bytes) in [
        (&certificate_path, cert.pem()),
        (&key_path, key.pkcs8_pem().to_owned()),
    ] {
        let mut file = crate::backup::create_private_file(path).unwrap();
        file.write_all(bytes.as_bytes()).unwrap();
        file.sync_all().unwrap();
    }
    (certificate_path, key_path)
}

#[cfg(test)]
#[test]
#[ignore = "local TLS browser harness; launched only by the authentication E2E fixture"]
fn issue123_browser_fixture() {
    let origin = std::env::var("KEEPPEEK_AUTH_E2E_ORIGIN").expect("browser origin is required");
    let provider = oidc::FixtureProvider::for_browser(&origin);
    let issuer = provider.config.issuer.clone();
    let ca_certificate_der = provider.ca_certificate_der();
    let oidc_server = BrowserOidcServer {
        issuer,
        ca_certificate_der,
        set_mode: Box::new(move |available, administrator| {
            provider.browser_mode(available, administrator);
        }),
    };
    run_browser_fixture(origin, oidc_server, write_test_certificate);
}
