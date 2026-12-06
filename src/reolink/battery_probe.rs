//! Read-only Baichuan probe for battery info, stream catalog, and `<HaCfg>` support.

use crate::{
    cameras::{BAICHUAN_PORT, CameraTransport},
    shutdown::Shutdown,
};
use reo_proto::{
    AlarmCommand, AlertEvent, BcSession, BcSessionConfig, COMMAND_AI_ALARM_READ,
    COMMAND_BATTERY_INFO, COMMAND_EMAIL_READ, COMMAND_EMAIL_TASK_READ, COMMAND_FIRMWARE_DETAILS,
    COMMAND_HA_CFG_READ, COMMAND_MOTION_DETECT_READ, COMMAND_PIR_READ, COMMAND_PUSH_INFO,
    COMMAND_PUSH_TASK_READ, COMMAND_STREAM_CATALOG, COMMAND_SUPPORT, DeviceCommand, DeviceEvent,
    EncryptionMode, LoginParams, NotificationCommand, NotificationEvent, VideoCommand, VideoEvent,
    session::{Command, Event, Input, Output},
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};
use url::Url;

use super::{BaichuanTransport, TcpBaichuanTransport, UdpBaichuanTransport, drain_outputs_simple};

const MIN_TIMEOUT_SECS: u64 = 1;
const MAX_TIMEOUT_SECS: u64 = 60;
const PROBE_OUTPUT_BUFFER_BYTES: usize = 64 * 1024;
pub(super) const PROBE_READ_BUFFER_BYTES: usize = 64 * 1024;
const UNPARSEABLE_URL_PLACEHOLDER: &str = "<unparseable-url>";

#[derive(Debug, Clone)]
pub struct ReolinkProbeOptions {
    pub camera_ip: IpAddr,
    pub port: u16,
    pub transport: CameraTransport,
    pub uid: Option<String>,
    pub username: String,
    pub password: String,
    pub channel: u8,
    pub timeout: Duration,
}

impl ReolinkProbeOptions {
    /// Creates probe options targeting the standard Baichuan port (`9000`).
    pub const fn new(
        camera_ip: IpAddr,
        transport: CameraTransport,
        username: String,
        password: String,
    ) -> Self {
        Self {
            camera_ip,
            port: BAICHUAN_PORT,
            transport,
            uid: None,
            username,
            password,
            channel: 0,
            timeout: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HaCfgProbeReport {
    pub supported: bool,
    pub enabled: Option<bool>,
    pub verify_cert: Option<bool>,
    pub url_redacted: Option<String>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BatteryInfoReport {
    pub capacity: Option<u32>,
    pub temperature: Option<i32>,
    pub charging: Option<bool>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StreamCatalogReport {
    pub main_width: u32,
    pub main_height: u32,
    pub main_framerates: Vec<u32>,
    pub sub_width: u32,
    pub sub_height: u32,
    pub sub_framerates: Vec<u32>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceInfoReport {
    pub model: String,
    pub hardware_version: String,
    pub firmware_version: String,
    pub item_no: String,
    pub device_name: String,
    pub build_day: String,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SupportReport {
    pub capabilities: BTreeMap<String, String>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PirReport {
    pub enabled: Option<bool>,
    pub sensitivity: Option<u32>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AiAlarmReport {
    pub person: Option<bool>,
    pub vehicle: Option<bool>,
    pub dog_cat: Option<bool>,
    pub face: Option<bool>,
    pub package: Option<bool>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MotionDetectReport {
    pub enabled: Option<bool>,
    pub sensitivity: Option<u32>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EmailReport {
    pub enabled: Option<bool>,
    pub smtp_server: Option<String>,
    pub smtp_port: Option<u32>,
    pub sender_configured: Option<bool>,
    pub ssl: Option<bool>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToggleReport {
    pub enabled: Option<bool>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReolinkProbeReport {
    pub model: String,
    pub firmware: String,
    pub encryption: String,
    pub device_info: Option<DeviceInfoReport>,
    pub support: Option<SupportReport>,
    pub ha_cfg: Option<HaCfgProbeReport>,
    pub battery: Option<BatteryInfoReport>,
    pub stream_catalog: Option<StreamCatalogReport>,
    pub pir: Option<PirReport>,
    pub ai_alarm: Option<AiAlarmReport>,
    pub motion_detect: Option<MotionDetectReport>,
    pub email: Option<EmailReport>,
    pub email_task: Option<ToggleReport>,
    pub push_info: Option<ToggleReport>,
    pub push_task: Option<ToggleReport>,
}

#[derive(Default)]
struct ProbeCollector {
    identity: Option<(String, String, String)>,
    device_info: Option<DeviceInfoReport>,
    support: Option<SupportReport>,
    ha_cfg: Option<HaCfgProbeReport>,
    battery: Option<BatteryInfoReport>,
    stream_catalog: Option<StreamCatalogReport>,
    pir: Option<PirReport>,
    ai_alarm: Option<AiAlarmReport>,
    motion_detect: Option<MotionDetectReport>,
    email: Option<EmailReport>,
    email_task: Option<ToggleReport>,
    push_info: Option<ToggleReport>,
    push_task: Option<ToggleReport>,
}

impl ProbeCollector {
    const fn is_complete(&self) -> bool {
        self.identity.is_some()
            && self.device_info.is_some()
            && self.support.is_some()
            && self.ha_cfg.is_some()
            && self.battery.is_some()
            && self.stream_catalog.is_some()
            && self.pir.is_some()
            && self.ai_alarm.is_some()
            && self.motion_detect.is_some()
            && self.email.is_some()
            && self.email_task.is_some()
            && self.push_info.is_some()
            && self.push_task.is_some()
    }
}

/// Connects to a Reolink camera, reads battery/catalog/`<HaCfg>` capabilities, and logs out cleanly.
pub fn probe_baichuan_capabilities(
    options: &ReolinkProbeOptions,
    shutdown: &Shutdown,
) -> anyhow::Result<ReolinkProbeReport> {
    validate_options(options)?;
    let timeout = bound_timeout(options.timeout);
    let mut wire = connect_wire(options, shutdown)?;
    tracing::debug!(
        ip = %options.camera_ip,
        transport = ?options.transport,
        "BCUDP/TCP transport connected; starting Baichuan login"
    );

    let now = Instant::now();
    let deadline = now + timeout;
    let config = BcSessionConfig {
        keepalive_channel: options.channel,
        relogin_interval: Duration::from_secs(86_400),
        ..BcSessionConfig::default_client()
    };
    let mut session = BcSession::new(config, now);
    session.handle_input(Input::Command(Command::Login(LoginParams::new(
        &options.username,
        &options.password,
        EncryptionMode::FullAes,
    ))))?;

    let mut out_buf = vec![0u8; PROBE_OUTPUT_BUFFER_BYTES];
    let result = run_probe_loop(
        options,
        &mut session,
        wire.as_mut(),
        &mut out_buf,
        deadline,
        shutdown,
    );
    finish_probe_session(&mut session, wire.as_mut(), &mut out_buf);
    result
}

pub(super) fn validate_options(options: &ReolinkProbeOptions) -> anyhow::Result<()> {
    anyhow::ensure!(
        !options.username.trim().is_empty() && !options.password.is_empty(),
        "camera username and password must be non-empty"
    );
    anyhow::ensure!(
        options.username.len() <= reo_proto::USERNAME_CAP
            && options.password.len() <= reo_proto::PASSWORD_CAP,
        "camera credentials exceed Baichuan protocol limits"
    );
    if options.transport == CameraTransport::Udp {
        let has_uid = options
            .uid
            .as_deref()
            .is_some_and(|uid| !uid.trim().is_empty());
        anyhow::ensure!(has_uid, "BCUDP probe requires a non-empty camera UID");
    }
    Ok(())
}

pub(super) fn bound_timeout(timeout: Duration) -> Duration {
    timeout.clamp(
        Duration::from_secs(MIN_TIMEOUT_SECS),
        Duration::from_secs(MAX_TIMEOUT_SECS),
    )
}

fn connect_wire(
    options: &ReolinkProbeOptions,
    shutdown: &Shutdown,
) -> anyhow::Result<Box<dyn BaichuanTransport>> {
    match options.transport {
        CameraTransport::Tcp => {
            let addr = SocketAddr::new(options.camera_ip, options.port);
            Ok(Box::new(TcpBaichuanTransport::connect(addr)?))
        }
        CameraTransport::Udp => {
            let uid = options.uid.as_deref().unwrap_or_default().trim();
            Ok(Box::new(UdpBaichuanTransport::connect(
                options.camera_ip,
                uid,
                None,
                shutdown,
            )?))
        }
    }
}

fn run_probe_loop(
    options: &ReolinkProbeOptions,
    session: &mut BcSession,
    wire: &mut dyn BaichuanTransport,
    out_buf: &mut Vec<u8>,
    deadline: Instant,
    shutdown: &Shutdown,
) -> anyhow::Result<ReolinkProbeReport> {
    let mut recv_buf = vec![0u8; PROBE_READ_BUFFER_BYTES];
    let mut collector = ProbeCollector::default();
    let mut session_deadline = drain_outputs_simple(session, wire, out_buf)?;

    while !shutdown.is_cancelled() {
        if collector.is_complete() {
            return build_report(collector);
        }
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let receive_deadline = deadline.min(session_deadline);
        if let Some(read) = wire.receive(receive_deadline, &mut recv_buf)? {
            match session.handle_input(Input::TcpData(Instant::now(), &recv_buf[..read])) {
                Ok(()) => {}
                Err(reo_proto::BcError::XmlParse(msg)) => {
                    tracing::debug!(ip = %options.camera_ip, msg, "ignoring XML parse error during probe");
                }
                Err(error) => return Err(error.into()),
            }
        }
        session.handle_input(Input::Timeout(Instant::now()))?;
        session_deadline =
            poll_probe_outputs(options.channel, session, wire, out_buf, &mut collector)?;
    }

    if shutdown.is_cancelled() {
        anyhow::bail!("Baichuan probe cancelled");
    }
    if collector.identity.is_none() {
        anyhow::bail!("Baichuan probe timed out before login completed");
    }
    build_report(collector)
}

fn poll_probe_outputs(
    channel: u8,
    session: &mut BcSession,
    wire: &mut dyn BaichuanTransport,
    out_buf: &mut Vec<u8>,
    collector: &mut ProbeCollector,
) -> anyhow::Result<Instant> {
    loop {
        match session.poll_output(out_buf) {
            Ok(Output::TcpSend { data }) => wire.send(data)?,
            Ok(Output::Event(event)) => handle_probe_event(channel, event, session, collector)?,
            Ok(Output::Timeout(next)) => return Ok(next),
            Err(reo_proto::BcError::BufferTooSmall { needed, .. }) => out_buf.resize(needed, 0),
            Err(reo_proto::BcError::XmlParse(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

fn handle_probe_event(
    channel: u8,
    event: Event<'_>,
    session: &mut BcSession,
    collector: &mut ProbeCollector,
) -> anyhow::Result<()> {
    match event {
        Event::LoggedIn(result) => {
            collector.identity = Some((
                result.camera_identity.model.as_str().to_owned(),
                result.camera_identity.firmware.as_str().to_owned(),
                format!("{:?}", result.encryption),
            ));
            send_probe_queries(session, channel)?;
        }
        Event::LoginFailed(status) => fail_probe_login(status)?,
        Event::SessionTimeout => anyhow::bail!("Baichuan probe session timed out"),
        Event::Device(dev_event) => record_device_event(dev_event, collector),
        Event::Alarm(alarm_event) => record_alarm_event(alarm_event, collector),
        Event::Notification(notif_event) => record_notification_event(notif_event, collector),
        Event::Video(VideoEvent::StreamCatalog(info)) => {
            collector.stream_catalog = Some(StreamCatalogReport {
                main_width: info.main_width,
                main_height: info.main_height,
                main_framerates: info.main_framerates.iter().copied().collect(),
                sub_width: info.sub_width,
                sub_height: info.sub_height,
                sub_framerates: info.sub_framerates.iter().copied().collect(),
                error_status: None,
            });
        }
        Event::CommandFailed { msg_id, status, .. } => {
            record_command_failure(msg_id, status, collector);
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn fail_probe_login(status: u32) -> anyhow::Result<()> {
    let code = status & 0xFFFF;
    match code {
        401 => anyhow::bail!(
            "Baichuan login rejected (code 401: invalid credentials; check username/password in secrets.toml)"
        ),
        406 => anyhow::bail!(
            "Baichuan login rejected (code 406: camera may be bound as a Reolink Account Device, which blocks local password login)"
        ),
        _ => anyhow::bail!("Baichuan login failed (code {code}, status 0x{status:X})"),
    }
}

fn record_device_event(event: DeviceEvent, collector: &mut ProbeCollector) {
    match event {
        DeviceEvent::FirmwareDetails(info) => {
            collector.device_info = Some(DeviceInfoReport {
                model: info.model.as_str().to_owned(),
                hardware_version: info.hardware_version.as_str().to_owned(),
                firmware_version: info.firmware_version.as_str().to_owned(),
                item_no: info.item_no.as_str().to_owned(),
                device_name: info.device_name.as_str().to_owned(),
                build_day: info.build_day.as_str().to_owned(),
                error_status: None,
            });
        }
        DeviceEvent::Support(info) => {
            collector.support = Some(SupportReport {
                capabilities: info.capabilities,
                error_status: None,
            });
        }
        _ => {}
    }
}

fn record_alarm_event(event: AlertEvent, collector: &mut ProbeCollector) {
    match event {
        AlertEvent::Pir(cfg) => {
            collector.pir = Some(PirReport {
                enabled: Some(cfg.enabled),
                sensitivity: Some(cfg.sensitivity),
                error_status: None,
            });
        }
        AlertEvent::AiAlarm(cfg) => {
            collector.ai_alarm = Some(AiAlarmReport {
                person: Some(cfg.person),
                vehicle: Some(cfg.vehicle),
                dog_cat: Some(cfg.dog_cat),
                face: Some(cfg.face),
                package: Some(cfg.package),
                error_status: None,
            });
        }
        AlertEvent::MotionDetect(cfg) => {
            collector.motion_detect = Some(MotionDetectReport {
                enabled: Some(cfg.enabled),
                sensitivity: Some(cfg.sensitivity),
                error_status: None,
            });
        }
        _ => {}
    }
}

fn record_notification_event(event: NotificationEvent, collector: &mut ProbeCollector) {
    match event {
        NotificationEvent::HaCfg(Some(cfg)) => {
            collector.ha_cfg = Some(HaCfgProbeReport {
                supported: true,
                enabled: Some(cfg.enabled),
                verify_cert: Some(cfg.verify_cert),
                url_redacted: redact_webhook_url(&cfg.url),
                error_status: None,
            });
        }
        NotificationEvent::HaCfg(None) => {
            collector.ha_cfg = Some(HaCfgProbeReport {
                supported: false,
                enabled: None,
                verify_cert: None,
                url_redacted: None,
                error_status: None,
            });
        }
        NotificationEvent::BatteryInfo(info) => {
            collector.battery = Some(BatteryInfoReport {
                capacity: Some(info.capacity),
                temperature: Some(info.temperature),
                charging: Some(info.charging),
                error_status: None,
            });
        }
        NotificationEvent::Email(cfg) => {
            collector.email = Some(EmailReport {
                enabled: Some(cfg.enabled),
                smtp_server: Some(cfg.smtp_server.as_str().to_owned()),
                smtp_port: Some(cfg.smtp_port),
                sender_configured: Some(!cfg.sender.as_str().trim().is_empty()),
                ssl: Some(cfg.ssl),
                error_status: None,
            });
        }
        NotificationEvent::EmailTask(cfg) => {
            collector.email_task = Some(ToggleReport {
                enabled: Some(cfg.enabled),
                error_status: None,
            });
        }
        NotificationEvent::PushInfo(data) => {
            collector.push_info = Some(ToggleReport {
                enabled: Some(data.enabled),
                error_status: None,
            });
        }
        NotificationEvent::PushTask(data) => {
            collector.push_task = Some(ToggleReport {
                enabled: Some(data.enabled),
                error_status: None,
            });
        }
        _ => {}
    }
}

fn send_probe_queries(session: &mut BcSession, channel: u8) -> anyhow::Result<()> {
    session.handle_input(Input::Command(Command::Device(
        DeviceCommand::GetFirmwareDetails,
    )))?;
    session.handle_input(Input::Command(Command::Device(DeviceCommand::GetSupport)))?;
    session.handle_input(Input::Command(Command::Notification(
        NotificationCommand::GetHaCfg,
    )))?;
    session.handle_input(Input::Command(Command::Notification(
        NotificationCommand::GetBatteryInfo { channel },
    )))?;
    session.handle_input(Input::Command(Command::Video(
        VideoCommand::GetStreamCatalog,
    )))?;
    session.handle_input(Input::Command(Command::Alarm(AlarmCommand::GetPir {
        channel,
    })))?;
    session.handle_input(Input::Command(Command::Alarm(AlarmCommand::GetAiAlarm {
        channel,
    })))?;
    session.handle_input(Input::Command(Command::Alarm(
        AlarmCommand::GetMotionDetect { channel },
    )))?;
    session.handle_input(Input::Command(Command::Notification(
        NotificationCommand::GetEmail { channel },
    )))?;
    session.handle_input(Input::Command(Command::Notification(
        NotificationCommand::GetEmailTask { channel },
    )))?;
    session.handle_input(Input::Command(Command::Notification(
        NotificationCommand::GetPushInfo { channel },
    )))?;
    session.handle_input(Input::Command(Command::Notification(
        NotificationCommand::GetPushTask { channel },
    )))?;
    Ok(())
}

fn record_command_failure(msg_id: u32, status: u16, collector: &mut ProbeCollector) {
    match msg_id {
        COMMAND_FIRMWARE_DETAILS => {
            collector.device_info = Some(DeviceInfoReport {
                model: String::new(),
                hardware_version: String::new(),
                firmware_version: String::new(),
                item_no: String::new(),
                device_name: String::new(),
                build_day: String::new(),
                error_status: Some(status),
            });
        }
        COMMAND_SUPPORT => {
            collector.support = Some(SupportReport {
                capabilities: BTreeMap::new(),
                error_status: Some(status),
            });
        }
        COMMAND_HA_CFG_READ => {
            collector.ha_cfg = Some(HaCfgProbeReport {
                supported: false,
                enabled: None,
                verify_cert: None,
                url_redacted: None,
                error_status: Some(status),
            });
        }
        COMMAND_BATTERY_INFO => {
            collector.battery = Some(BatteryInfoReport {
                capacity: None,
                temperature: None,
                charging: None,
                error_status: Some(status),
            });
        }
        COMMAND_STREAM_CATALOG => {
            collector.stream_catalog = Some(StreamCatalogReport {
                main_width: 0,
                main_height: 0,
                main_framerates: Vec::new(),
                sub_width: 0,
                sub_height: 0,
                sub_framerates: Vec::new(),
                error_status: Some(status),
            });
        }
        COMMAND_PIR_READ => {
            collector.pir = Some(PirReport {
                enabled: None,
                sensitivity: None,
                error_status: Some(status),
            });
        }
        COMMAND_AI_ALARM_READ => {
            collector.ai_alarm = Some(AiAlarmReport {
                person: None,
                vehicle: None,
                dog_cat: None,
                face: None,
                package: None,
                error_status: Some(status),
            });
        }
        COMMAND_MOTION_DETECT_READ => {
            collector.motion_detect = Some(MotionDetectReport {
                enabled: None,
                sensitivity: None,
                error_status: Some(status),
            });
        }
        COMMAND_EMAIL_READ => {
            collector.email = Some(EmailReport {
                enabled: None,
                smtp_server: None,
                smtp_port: None,
                sender_configured: None,
                ssl: None,
                error_status: Some(status),
            });
        }
        COMMAND_EMAIL_TASK_READ => {
            collector.email_task = Some(ToggleReport {
                enabled: None,
                error_status: Some(status),
            });
        }
        COMMAND_PUSH_INFO => {
            collector.push_info = Some(ToggleReport {
                enabled: None,
                error_status: Some(status),
            });
        }
        COMMAND_PUSH_TASK_READ => {
            collector.push_task = Some(ToggleReport {
                enabled: None,
                error_status: Some(status),
            });
        }
        _ => {}
    }
}

fn build_report(collector: ProbeCollector) -> anyhow::Result<ReolinkProbeReport> {
    let (model, firmware, encryption) = collector
        .identity
        .ok_or_else(|| anyhow::anyhow!("Baichuan probe missing camera identity"))?;
    Ok(ReolinkProbeReport {
        model,
        firmware,
        encryption,
        device_info: collector.device_info,
        support: collector.support,
        ha_cfg: collector.ha_cfg,
        battery: collector.battery,
        stream_catalog: collector.stream_catalog,
        pir: collector.pir,
        ai_alarm: collector.ai_alarm,
        motion_detect: collector.motion_detect,
        email: collector.email,
        email_task: collector.email_task,
        push_info: collector.push_info,
        push_task: collector.push_task,
    })
}

/// Connects over TCP or BCUDP, grabs one JPEG snapshot from channel 0, and logs out cleanly.
pub fn grab_baichuan_snapshot(
    options: &ReolinkProbeOptions,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: &Shutdown,
) -> anyhow::Result<Vec<u8>> {
    validate_options(options)?;
    let deadline = Instant::now() + bound_timeout(options.timeout);
    let mut wire = connect_wire_with_wake(options, battery_wake, shutdown)?;
    let config = BcSessionConfig {
        keepalive_channel: options.channel,
        relogin_interval: Duration::from_secs(86_400),
        ..BcSessionConfig::default_client()
    };
    let mut session = BcSession::new(config, Instant::now());
    session.handle_input(Input::Command(Command::Login(LoginParams::new(
        &options.username,
        &options.password,
        EncryptionMode::FullAes,
    ))))?;

    let mut out_buf = vec![0u8; reo_proto::MAX_SNAPSHOT_BYTES.min(512 * 1024)];
    let result = run_snapshot_grab(
        options.channel,
        &mut session,
        wire.as_mut(),
        &mut out_buf,
        deadline,
        shutdown,
    );
    finish_probe_session(&mut session, wire.as_mut(), &mut out_buf);
    result
}

pub(super) fn connect_wire_with_wake(
    options: &ReolinkProbeOptions,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: &Shutdown,
) -> anyhow::Result<Box<dyn BaichuanTransport>> {
    match options.transport {
        CameraTransport::Tcp => connect_wire(options, shutdown),
        CameraTransport::Udp => {
            let uid = options.uid.as_deref().unwrap_or_default().trim();
            Ok(Box::new(UdpBaichuanTransport::connect(
                options.camera_ip,
                uid,
                battery_wake,
                shutdown,
            )?))
        }
    }
}

fn run_snapshot_grab(
    channel: u8,
    session: &mut BcSession,
    wire: &mut dyn BaichuanTransport,
    out_buf: &mut Vec<u8>,
    deadline: Instant,
    shutdown: &Shutdown,
) -> anyhow::Result<Vec<u8>> {
    let mut recv_buf = vec![0u8; PROBE_READ_BUFFER_BYTES];
    let mut session_deadline = drain_outputs_simple(session, wire, out_buf)?;
    while !shutdown.is_cancelled() && Instant::now() < deadline {
        if let Some(read) = wire.receive(deadline.min(session_deadline), &mut recv_buf)?
            && let Err(error) =
                session.handle_input(Input::TcpData(Instant::now(), &recv_buf[..read]))
            && !matches!(error, reo_proto::BcError::XmlParse(_))
        {
            return Err(error.into());
        }
        session.handle_input(Input::Timeout(Instant::now()))?;
        let mut captured = None;
        session_deadline = drain_snapshot_outputs(channel, session, wire, out_buf, &mut captured)?;
        if let Some(jpeg) = captured {
            return Ok(jpeg);
        }
    }
    anyhow::bail!("Baichuan snapshot grab timed out")
}

fn drain_snapshot_outputs(
    channel: u8,
    session: &mut BcSession,
    wire: &mut dyn BaichuanTransport,
    out_buf: &mut Vec<u8>,
    captured: &mut Option<Vec<u8>>,
) -> anyhow::Result<Instant> {
    loop {
        match session.poll_output(out_buf) {
            Ok(Output::TcpSend { data }) => wire.send(data)?,
            Ok(Output::Event(Event::LoggedIn(_))) => {
                session.handle_input(Input::Command(Command::Snapshot(
                    reo_proto::SnapshotRequest { channel },
                )))?;
            }
            Ok(Output::Event(Event::LoginFailed(status))) => fail_probe_login(status)?,
            Ok(Output::Event(Event::SnapshotData { data })) => {
                *captured = Some(data.to_vec());
            }
            Ok(Output::Event(Event::SnapshotFailed { status })) => {
                anyhow::bail!("Baichuan snapshot rejected with status {status}");
            }
            Ok(Output::Event(Event::SessionTimeout)) => {
                anyhow::bail!("Baichuan snapshot session timed out");
            }
            Ok(Output::Timeout(next)) => return Ok(next),
            Ok(Output::Event(_)) => {}
            Err(reo_proto::BcError::BufferTooSmall { needed, .. }) => out_buf.resize(needed, 0),
            Err(reo_proto::BcError::XmlParse(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
}

pub(super) fn finish_probe_session(
    session: &mut BcSession,
    wire: &mut dyn BaichuanTransport,
    out_buf: &mut Vec<u8>,
) {
    let _ = session.handle_input(Input::Command(Command::Logout));
    let _ = drain_outputs_simple(session, wire, out_buf);
    let _ = wire.close();
}

/// Keeps only scheme, host, port, and path from a `<HaCfg>` webhook URL.
fn redact_webhook_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let Ok(mut parsed) = Url::parse(trimmed) else {
        return Some(UNPARSEABLE_URL_PLACEHOLDER.to_owned());
    };
    if parsed.host_str().is_none() {
        return Some(UNPARSEABLE_URL_PLACEHOLDER.to_owned());
    }
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    parsed.set_query(None);
    parsed.set_fragment(None);
    Some(parsed.into())
}

#[cfg(test)]
mod tests;
