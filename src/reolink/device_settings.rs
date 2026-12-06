//! Synchronous Baichuan (`reo-proto`) settings read/write helpers for Reolink cameras,
//! including battery/BCUDP cameras that require `<Extension><channelId>` headers.

use crate::shutdown::Shutdown;
use quick_xml::{Reader, escape::unescape, events::Event as XmlEvent};
use reo_proto::{
    BcSession, BcSessionConfig, COMMAND_AI_ALARM_READ, COMMAND_AI_ALARM_WRITE,
    COMMAND_BATTERY_INFO, COMMAND_BATTERY_LIST, COMMAND_EMAIL_READ, COMMAND_EMAIL_TASK_READ,
    COMMAND_EMAIL_TASK_WRITE, COMMAND_EMAIL_TEST, COMMAND_EMAIL_WRITE, COMMAND_PIR_READ,
    COMMAND_PIR_WRITE, COMMAND_PUSH_TASK_READ, EncryptionMode, LoginParams,
    session::{Command, Event, Input, Output},
};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    fmt,
    time::{Duration, Instant},
};

use super::{
    BaichuanTransport, ReolinkProbeOptions,
    battery_probe::{
        PROBE_READ_BUFFER_BYTES, bound_timeout, connect_wire_with_wake, fail_probe_login,
        finish_probe_session, validate_options,
    },
    drain_outputs_simple,
};

const COMMAND_FTP_READ: u32 = 68;
const COMMAND_FTP_WRITE: u32 = 69;
const COMMAND_FTP_TASK_READ: u32 = 70;
const COMMAND_FTP_TASK_WRITE: u32 = 71;
const COMMAND_FTP_TEST_CANDIDATES: &[u32] = &[142, 140, 143, 144, 72];
const MAX_XML_PAYLOAD_BYTES: usize = 64 * 1024;
const SESSION_OUT_BUFFER_BYTES: usize = 64 * 1024;
const FTP_TEST_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const _: () = assert!(SESSION_OUT_BUFFER_BYTES >= MAX_XML_PAYLOAD_BYTES);

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct BaichuanPirSettings {
    pub supported: bool,
    pub enabled: Option<bool>,
    pub sensitivity: Option<u32>,
    pub sensitivity_tag: Option<String>,
    pub reduce_false_alarm: Option<bool>,
    pub interval: Option<u32>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct BaichuanAiAlarmSettings {
    pub ai_type: String,
    pub supported: bool,
    pub enabled: Option<bool>,
    pub sensitivity: Option<u32>,
    pub sensitivity_tag: Option<String>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct BaichuanBatterySettings {
    pub supported: bool,
    pub percent: Option<u32>,
    pub charge_status: Option<String>,
    pub temperature_c: Option<i32>,
    pub voltage_mv: Option<u32>,
    pub current_ma: Option<i32>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct BaichuanEmailSettings {
    pub supported: bool,
    pub enabled: Option<bool>,
    pub smtp_server: Option<String>,
    pub smtp_port: Option<u16>,
    pub ssl: Option<bool>,
    pub username_configured: bool,
    pub password_configured: bool,
    pub sender_configured: bool,
    pub recipient_configured: bool,
    pub attachment: Option<String>,
    pub attachment_type: Option<String>,
    pub email_attach_type: Option<String>,
    pub email_attach_ability: Option<String>,
    pub interval: Option<u32>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct BaichuanFtpSettings {
    pub supported: bool,
    pub server: Option<String>,
    pub port: Option<u16>,
    pub anonymous: Option<bool>,
    pub remote_dir: Option<String>,
    pub username_configured: bool,
    pub password_configured: bool,
    pub stream_type: Option<String>,
    pub mode: Option<String>,
    pub pic_policy: Option<String>,
    pub video_policy: Option<String>,
    pub pic_width: Option<u32>,
    pub pic_height: Option<u32>,
    pub pic_type: Option<String>,
    pub only_ftps: Option<bool>,
    pub support_test: Option<bool>,
    pub delay: Option<u32>,
    pub video_delay_list: Option<String>,
    pub auto_dir: Option<String>,
    pub intervals: Option<u32>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct BaichuanTaskSchedule {
    pub trigger_type: String,
    pub active_slots: usize,
    pub total_slots: usize,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct BaichuanTaskState {
    pub supported: bool,
    pub enabled: Option<bool>,
    pub schedules: Vec<BaichuanTaskSchedule>,
    pub error_status: Option<u16>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct BaichuanDeviceSettings {
    pub model: String,
    pub firmware: String,
    pub encryption: String,
    pub pir: BaichuanPirSettings,
    pub ai_people: BaichuanAiAlarmSettings,
    pub ai_vehicle: BaichuanAiAlarmSettings,
    pub battery: BaichuanBatterySettings,
    pub email: BaichuanEmailSettings,
    pub ftp: BaichuanFtpSettings,
    pub email_task: BaichuanTaskState,
    pub ftp_task: BaichuanTaskState,
    pub push_task: BaichuanTaskState,
    /// Non-sensitive element tag names returned per command ID for firmware diagnostics.
    pub raw_tag_summary: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct BaichuanMotionPatch {
    pub pir_enabled: Option<bool>,
    pub pir_sensitivity: Option<u32>,
    pub ai_people_sensitivity: Option<u32>,
    pub ai_vehicle_sensitivity: Option<u32>,
}

#[derive(Debug)]
pub struct BaichuanMotionUpdateError {
    pub applied_steps: Vec<String>,
    pub source: anyhow::Error,
}

impl fmt::Display for BaichuanMotionUpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.applied_steps.is_empty() {
            write!(f, "Baichuan motion update failed: {}", self.source)
        } else {
            write!(
                f,
                "Baichuan motion update failed after [{}]: {}",
                self.applied_steps.join(", "),
                self.source
            )
        }
    }
}

impl std::error::Error for BaichuanMotionUpdateError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

#[derive(Debug, Clone)]
pub struct BaichuanEmailPushConfig {
    pub smtp_host: String,
    pub smtp_port: u16,
    pub username: String,
    pub password: String,
    pub sender: String,
    pub recipient: String,
    pub ssl: bool,
    pub enable_email_task: bool,
    pub send_test_email: bool,
}

#[derive(Debug, Clone)]
pub struct BaichuanFtpPushConfig {
    pub ftp_host: String,
    pub ftp_port: u16,
    pub username: String,
    pub password: String,
    pub remote_dir: Option<String>,
    pub only_ftps: bool,
    pub mode: Option<String>,
    pub pic_policy: Option<String>,
    pub video_policy: Option<String>,
    pub stream_type: Option<String>,
    pub enable_ftp_task: bool,
    pub send_test_ftp: bool,
}

#[derive(Debug, Clone)]
pub struct BaichuanPushConfig {
    pub enable_pir: bool,
    pub pir_sensitivity: Option<u32>,
    pub enable_ai_people: bool,
    pub ai_people_sensitivity: Option<u32>,
    pub email: Option<BaichuanEmailPushConfig>,
    pub ftp: Option<BaichuanFtpPushConfig>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BaichuanPushApplyReport {
    pub updated_sections: Vec<String>,
    pub test_email_status: Option<u16>,
    pub test_ftp_msg_id: Option<u32>,
    pub test_ftp_status: Option<u16>,
    pub settings: BaichuanDeviceSettings,
}

struct BaichuanXmlSession {
    wire: Box<dyn BaichuanTransport>,
    session: BcSession,
    out_buf: Vec<u8>,
    recv_buf: Vec<u8>,
    deadline: Instant,
    identity: (String, String, String),
}

impl BaichuanXmlSession {
    fn connect(
        options: &ReolinkProbeOptions,
        battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
        shutdown: &Shutdown,
    ) -> anyhow::Result<Self> {
        validate_options(options)?;
        let timeout = bound_timeout(options.timeout);
        let now = Instant::now();
        let deadline = now + timeout;
        let wire = connect_wire_with_wake(options, battery_wake, shutdown)?;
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

        let mut rpc = Self {
            wire,
            session,
            out_buf: vec![0u8; SESSION_OUT_BUFFER_BYTES],
            recv_buf: vec![0u8; PROBE_READ_BUFFER_BYTES],
            deadline,
            identity: (String::new(), String::new(), String::new()),
        };
        rpc.wait_for_login(shutdown)?;
        Ok(rpc)
    }

    fn wait_for_login(&mut self, shutdown: &Shutdown) -> anyhow::Result<()> {
        let mut session_deadline =
            drain_outputs_simple(&mut self.session, self.wire.as_mut(), &mut self.out_buf)?;
        while !shutdown.is_cancelled() && Instant::now() < self.deadline {
            let receive_deadline = self.deadline.min(session_deadline);
            if let Some(read) = self.wire.receive(receive_deadline, &mut self.recv_buf)? {
                match self
                    .session
                    .handle_input(Input::TcpData(Instant::now(), &self.recv_buf[..read]))
                {
                    Ok(()) => {}
                    Err(reo_proto::BcError::XmlParse(_)) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            self.session.handle_input(Input::Timeout(Instant::now()))?;
            let (logged_in, next_deadline) = self.poll_until_logged_in()?;
            session_deadline = next_deadline;
            if logged_in {
                return Ok(());
            }
        }
        anyhow::bail!("Baichuan settings session timed out before login completed")
    }

    fn grow_out_buf(&mut self, needed: usize) -> anyhow::Result<()> {
        anyhow::ensure!(
            needed <= MAX_XML_PAYLOAD_BYTES,
            "Baichuan output buffer request {needed} exceeds {MAX_XML_PAYLOAD_BYTES} bytes"
        );
        anyhow::ensure!(
            needed > self.out_buf.len(),
            "Baichuan session requested {needed} bytes for {}-byte buffer",
            self.out_buf.len()
        );
        self.out_buf.resize(needed, 0);
        Ok(())
    }

    fn poll_until_logged_in(&mut self) -> anyhow::Result<(bool, Instant)> {
        while Instant::now() < self.deadline {
            match self.session.poll_output(&mut self.out_buf) {
                Ok(Output::TcpSend { data }) => self.wire.send(data)?,
                Ok(Output::Event(Event::LoggedIn(result))) => {
                    self.identity = (
                        result.camera_identity.model.as_str().to_owned(),
                        result.camera_identity.firmware.as_str().to_owned(),
                        format!("{:?}", result.encryption),
                    );
                    return Ok((true, Instant::now() + Duration::from_secs(1)));
                }
                Ok(Output::Event(Event::LoginFailed(status))) => fail_probe_login(status)?,
                Ok(Output::Event(Event::SessionTimeout)) => {
                    anyhow::bail!("Baichuan settings session timed out during login")
                }
                Ok(Output::Event(_)) => {}
                Ok(Output::Timeout(next)) => return Ok((false, next)),
                Err(reo_proto::BcError::BufferTooSmall { needed, .. }) => {
                    self.grow_out_buf(needed)?;
                }
                Err(reo_proto::BcError::XmlParse(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok((false, self.deadline))
    }

    fn request_raw_xml(
        &mut self,
        msg_id: u32,
        channel: Option<u8>,
        body: &[u8],
        shutdown: &Shutdown,
    ) -> anyhow::Result<Result<String, u16>> {
        self.request_raw_xml_until(msg_id, channel, body, self.deadline, shutdown)
    }

    fn request_raw_xml_until(
        &mut self,
        msg_id: u32,
        channel: Option<u8>,
        body: &[u8],
        request_deadline: Instant,
        shutdown: &Shutdown,
    ) -> anyhow::Result<Result<String, u16>> {
        let deadline = self.deadline.min(request_deadline);
        anyhow::ensure!(
            body.len() <= MAX_XML_PAYLOAD_BYTES,
            "Baichuan XML request exceeds {MAX_XML_PAYLOAD_BYTES} bytes"
        );
        self.session.handle_input(Input::Command(Command::RawXml {
            msg_id,
            channel,
            body: body.to_vec(),
        }))?;
        let mut session_deadline =
            drain_outputs_simple(&mut self.session, self.wire.as_mut(), &mut self.out_buf)?;
        while !shutdown.is_cancelled() && Instant::now() < deadline {
            let receive_deadline = deadline.min(session_deadline);
            if let Some(read) = self.wire.receive(receive_deadline, &mut self.recv_buf)? {
                match self
                    .session
                    .handle_input(Input::TcpData(Instant::now(), &self.recv_buf[..read]))
                {
                    Ok(()) => {}
                    Err(reo_proto::BcError::XmlParse(_)) => {}
                    Err(error) => return Err(error.into()),
                }
            }
            self.session.handle_input(Input::Timeout(Instant::now()))?;
            let (outcome, next_deadline) = self.poll_raw_response(msg_id, deadline)?;
            session_deadline = next_deadline;
            if let Some(result) = outcome {
                return Ok(result);
            }
        }
        anyhow::bail!("Baichuan request msg_id={msg_id} timed out")
    }

    fn poll_raw_response(
        &mut self,
        expected_msg_id: u32,
        deadline: Instant,
    ) -> anyhow::Result<(Option<Result<String, u16>>, Instant)> {
        while Instant::now() < self.deadline && Instant::now() < deadline {
            match self.session.poll_output(&mut self.out_buf) {
                Ok(Output::TcpSend { data }) => self.wire.send(data)?,
                Ok(Output::Event(Event::RawXml { msg_id, body, .. }))
                    if msg_id == expected_msg_id =>
                {
                    anyhow::ensure!(
                        body.len() <= MAX_XML_PAYLOAD_BYTES,
                        "Baichuan XML response exceeds {MAX_XML_PAYLOAD_BYTES} bytes"
                    );
                    let xml = String::from_utf8(body.to_vec()).map_err(|_| {
                        anyhow::anyhow!("Baichuan response was not valid UTF-8 XML")
                    })?;
                    return Ok((Some(Ok(xml)), Instant::now() + Duration::from_secs(1)));
                }
                Ok(Output::Event(Event::CommandFailed { msg_id, status, .. }))
                    if msg_id == expected_msg_id =>
                {
                    return Ok((Some(Err(status)), Instant::now() + Duration::from_secs(1)));
                }
                Ok(Output::Event(Event::SessionTimeout)) => {
                    anyhow::bail!("Baichuan settings session timed out")
                }
                Ok(Output::Event(_)) => {}
                Ok(Output::Timeout(next)) => return Ok((None, next)),
                Err(reo_proto::BcError::BufferTooSmall { needed, .. }) => {
                    self.grow_out_buf(needed)?;
                }
                Err(reo_proto::BcError::XmlParse(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok((None, deadline))
    }

    fn camera_identity(&self) -> (String, String, String) {
        self.identity.clone()
    }

    fn finish(mut self) {
        finish_probe_session(&mut self.session, self.wire.as_mut(), &mut self.out_buf);
    }
}

/// Reads PIR, AI alarm, battery, email, and push schedule settings over Baichuan TCP/UDP.
pub fn read_baichuan_device_settings(
    options: &ReolinkProbeOptions,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: &Shutdown,
) -> anyhow::Result<BaichuanDeviceSettings> {
    let mut rpc = BaichuanXmlSession::connect(options, battery_wake, shutdown)?;
    let result = read_settings_on_session(&mut rpc, options.channel, shutdown);
    rpc.finish();
    result
}

/// Applies PIR/AI motion changes over Baichuan using read-modify-write to preserve camera schedules.
pub fn update_baichuan_motion(
    options: &ReolinkProbeOptions,
    patch: &BaichuanMotionPatch,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: &Shutdown,
) -> anyhow::Result<BaichuanDeviceSettings> {
    let mut rpc = BaichuanXmlSession::connect(options, battery_wake, shutdown)?;
    let ch = options.channel;
    let mut applied_steps = Vec::new();
    let result = apply_motion_patches(&mut rpc, ch, patch, &mut applied_steps, shutdown)
        .and_then(|()| read_settings_on_session(&mut rpc, ch, shutdown));
    rpc.finish();
    result
}

/// Reads baseline settings, applies PIR/AI motion patches, and re-reads settings in one session.
pub fn apply_baichuan_motion_single_session(
    options: &ReolinkProbeOptions,
    patch: &BaichuanMotionPatch,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: &Shutdown,
) -> Result<(BaichuanDeviceSettings, BaichuanDeviceSettings), BaichuanMotionUpdateError> {
    let mut rpc =
        BaichuanXmlSession::connect(options, battery_wake, shutdown).map_err(|source| {
            BaichuanMotionUpdateError {
                applied_steps: Vec::new(),
                source,
            }
        })?;
    let ch = options.channel;
    let mut applied_steps = Vec::new();
    let result = (|| {
        let before = read_settings_on_session(&mut rpc, ch, shutdown)?;
        apply_motion_patches(&mut rpc, ch, patch, &mut applied_steps, shutdown)?;
        let after = read_settings_on_session(&mut rpc, ch, shutdown)?;
        Ok((before, after))
    })();
    rpc.finish();
    result.map_err(|source| BaichuanMotionUpdateError {
        applied_steps,
        source,
    })
}

fn apply_motion_patches(
    rpc: &mut BaichuanXmlSession,
    ch: u8,
    patch: &BaichuanMotionPatch,
    applied_steps: &mut Vec<String>,
    shutdown: &Shutdown,
) -> anyhow::Result<()> {
    if patch.pir_enabled.is_some() || patch.pir_sensitivity.is_some() {
        apply_pir_patch(rpc, ch, patch.pir_enabled, patch.pir_sensitivity, shutdown)?;
        applied_steps.push("pir".to_owned());
    }
    if let Some(sens) = patch.ai_people_sensitivity {
        apply_ai_patch(rpc, ch, "people", Some(sens > 0), Some(sens), shutdown)?;
        applied_steps.push("ai_people".to_owned());
    }
    if let Some(sens) = patch.ai_vehicle_sensitivity {
        apply_ai_patch(rpc, ch, "vehicle", Some(sens > 0), Some(sens), shutdown)?;
        applied_steps.push("ai_vehicle".to_owned());
    }
    Ok(())
}

/// Configures Reolink PIR, AI person detection, SMTP and/or FTP push settings, and optional test actions.
pub fn configure_baichuan_push(
    options: &ReolinkProbeOptions,
    cfg: &BaichuanPushConfig,
    battery_wake: Option<&crate::battery_wake::BatteryWakeHandle>,
    shutdown: &Shutdown,
) -> anyhow::Result<BaichuanPushApplyReport> {
    anyhow::ensure!(
        cfg.email.is_some() || cfg.ftp.is_some(),
        "at least one push transport (email or ftp) must be provided"
    );
    if let Some(email) = &cfg.email {
        anyhow::ensure!(
            !email.smtp_host.trim().is_empty(),
            "smtp_host cannot be empty"
        );
        anyhow::ensure!(email.smtp_port > 0, "smtp_port must be non-zero");
    }
    if let Some(ftp) = &cfg.ftp {
        anyhow::ensure!(!ftp.ftp_host.trim().is_empty(), "ftp_host cannot be empty");
        anyhow::ensure!(ftp.ftp_port > 0, "ftp_port must be non-zero");
    }

    let mut rpc = BaichuanXmlSession::connect(options, battery_wake, shutdown)?;
    let ch = options.channel;
    let result = (|| {
        let mut updated_sections = Vec::new();
        if cfg.enable_pir || cfg.pir_sensitivity.is_some() {
            apply_pir_patch(
                &mut rpc,
                ch,
                Some(cfg.enable_pir),
                cfg.pir_sensitivity,
                shutdown,
            )?;
            updated_sections.push("pir".to_owned());
        }
        if cfg.enable_ai_people || cfg.ai_people_sensitivity.is_some() {
            apply_ai_patch(
                &mut rpc,
                ch,
                "people",
                Some(cfg.enable_ai_people),
                cfg.ai_people_sensitivity,
                shutdown,
            )?;
            updated_sections.push("ai_people".to_owned());
        }

        let mut test_email_status = None;
        if let Some(email) = &cfg.email {
            let email_xml = apply_email_config(&mut rpc, email, shutdown)?;
            updated_sections.push("email".to_owned());
            apply_task_enable(
                &mut rpc,
                COMMAND_EMAIL_TASK_READ,
                COMMAND_EMAIL_TASK_WRITE,
                ch,
                email.enable_email_task,
                "EmailTask",
                shutdown,
            )?;
            updated_sections.push("email_task".to_owned());
            if email.send_test_email {
                test_email_status = Some(send_baichuan_test_email(
                    &mut rpc, ch, &email_xml, shutdown,
                )?);
            }
        }

        let mut test_ftp_msg_id = None;
        let mut test_ftp_status = None;
        if let Some(ftp) = &cfg.ftp {
            let ftp_xml = apply_ftp_config(&mut rpc, ftp, shutdown)?;
            updated_sections.push("ftp".to_owned());
            apply_task_enable(
                &mut rpc,
                COMMAND_FTP_TASK_READ,
                COMMAND_FTP_TASK_WRITE,
                ch,
                ftp.enable_ftp_task,
                "FtpTask",
                shutdown,
            )?;
            updated_sections.push("ftp_task".to_owned());
            if ftp.send_test_ftp {
                let (msg_id, status) = send_baichuan_test_ftp(&mut rpc, ch, &ftp_xml, shutdown)?;
                test_ftp_msg_id = msg_id;
                test_ftp_status = Some(status);
            }
        }

        let settings = read_settings_on_session(&mut rpc, ch, shutdown)?;
        Ok(BaichuanPushApplyReport {
            updated_sections,
            test_email_status,
            test_ftp_msg_id,
            test_ftp_status,
            settings,
        })
    })();
    rpc.finish();
    result
}

fn send_baichuan_test_email(
    rpc: &mut BaichuanXmlSession,
    ch: u8,
    email_xml: &str,
    shutdown: &Shutdown,
) -> anyhow::Result<u16> {
    let attempts = [
        (None, email_xml.as_bytes()),
        (Some(ch), email_xml.as_bytes()),
        (None, [].as_slice()),
        (Some(ch), [].as_slice()),
    ];
    let mut last_status = 400;
    for (channel, body) in attempts {
        match rpc.request_raw_xml(COMMAND_EMAIL_TEST, channel, body, shutdown)? {
            Ok(_) => return Ok(200),
            Err(status) => {
                last_status = status;
                if status != 400 {
                    return Ok(status);
                }
            }
        }
    }
    Ok(last_status)
}

fn send_baichuan_test_ftp(
    rpc: &mut BaichuanXmlSession,
    ch: u8,
    ftp_xml: &str,
    shutdown: &Shutdown,
) -> anyhow::Result<(Option<u32>, u16)> {
    let session_deadline = rpc.deadline;
    send_baichuan_test_ftp_with(ch, shutdown, |msg_id, channel| {
        let remaining = session_deadline.saturating_duration_since(Instant::now());
        if remaining <= Duration::from_secs(1) {
            anyhow::bail!("Baichuan test FTP budget exhausted before readback");
        }
        let probe_deadline = session_deadline.min(Instant::now() + FTP_TEST_PROBE_TIMEOUT);
        rpc.request_raw_xml_until(
            msg_id,
            channel,
            ftp_xml.as_bytes(),
            probe_deadline,
            shutdown,
        )
    })
}

fn send_baichuan_test_ftp_with<F>(
    ch: u8,
    shutdown: &Shutdown,
    mut request: F,
) -> anyhow::Result<(Option<u32>, u16)>
where
    F: FnMut(u32, Option<u8>) -> anyhow::Result<Result<String, u16>>,
{
    let mut last_status = 400;
    for &msg_id in COMMAND_FTP_TEST_CANDIDATES {
        for channel in [None, Some(ch)] {
            match request(msg_id, channel) {
                Ok(Ok(_)) => return Ok((Some(msg_id), 200)),
                Ok(Err(status)) => {
                    last_status = status;
                    if status != 400 && status != 404 && status != 405 {
                        return Ok((Some(msg_id), status));
                    }
                    if status != 400 {
                        break;
                    }
                }
                Err(error) => {
                    if shutdown.is_cancelled() {
                        return Err(error);
                    }
                    tracing::debug!(
                        msg_id,
                        ?channel,
                        %error,
                        "Baichuan test FTP probe failed; continuing after push commit"
                    );
                    if last_status == 400 {
                        last_status = 408;
                    }
                    break;
                }
            }
        }
    }
    Ok((None, last_status))
}

fn read_settings_on_session(
    rpc: &mut BaichuanXmlSession,
    ch: u8,
    shutdown: &Shutdown,
) -> anyhow::Result<BaichuanDeviceSettings> {
    let (model, firmware, encryption) = rpc.camera_identity();
    let mut raw_tag_summary = BTreeMap::new();

    let pir = match rpc.request_raw_xml(COMMAND_PIR_READ, Some(ch), &[], shutdown)? {
        Ok(xml) => {
            raw_tag_summary.insert("pir_212".to_owned(), list_xml_tag_names(&xml));
            parse_pir_xml(&xml)
        }
        Err(status) => BaichuanPirSettings {
            error_status: Some(status),
            ..Default::default()
        },
    };

    let ai_people = read_ai_alarm_state(
        rpc,
        ch,
        "people",
        "ai_people_342",
        &mut raw_tag_summary,
        shutdown,
    )?;
    let ai_vehicle = read_ai_alarm_state(
        rpc,
        ch,
        "vehicle",
        "ai_vehicle_342",
        &mut raw_tag_summary,
        shutdown,
    )?;

    let battery = read_battery_state(rpc, ch, &mut raw_tag_summary, shutdown)?;

    let email = match rpc.request_raw_xml(COMMAND_EMAIL_READ, None, &[], shutdown)? {
        Ok(xml) => {
            raw_tag_summary.insert("email_42".to_owned(), list_xml_tag_names(&xml));
            parse_email_xml(&xml)
        }
        Err(status) => BaichuanEmailSettings {
            error_status: Some(status),
            ..Default::default()
        },
    };

    let ftp = match rpc.request_raw_xml(COMMAND_FTP_READ, None, &[], shutdown)? {
        Ok(xml) => {
            raw_tag_summary.insert("ftp_68".to_owned(), list_xml_tag_names(&xml));
            parse_ftp_xml(&xml)
        }
        Err(status) => BaichuanFtpSettings {
            error_status: Some(status),
            ..Default::default()
        },
    };

    let email_task = read_task_state(
        rpc,
        COMMAND_EMAIL_TASK_READ,
        ch,
        "email_task_217",
        &mut raw_tag_summary,
        shutdown,
    )?;
    let ftp_task = read_task_state(
        rpc,
        COMMAND_FTP_TASK_READ,
        ch,
        "ftp_task_70",
        &mut raw_tag_summary,
        shutdown,
    )?;
    let push_task = read_task_state(
        rpc,
        COMMAND_PUSH_TASK_READ,
        ch,
        "push_task_219",
        &mut raw_tag_summary,
        shutdown,
    )?;

    Ok(BaichuanDeviceSettings {
        model,
        firmware,
        encryption,
        pir,
        ai_people,
        ai_vehicle,
        battery,
        email,
        ftp,
        email_task,
        ftp_task,
        push_task,
        raw_tag_summary,
    })
}

fn read_ai_alarm_state(
    rpc: &mut BaichuanXmlSession,
    ch: u8,
    ai_type: &str,
    summary_key: &str,
    raw_tag_summary: &mut BTreeMap<String, Vec<String>>,
    shutdown: &Shutdown,
) -> anyhow::Result<BaichuanAiAlarmSettings> {
    let body = build_ai_get_body(ch, ai_type);
    match rpc.request_raw_xml(COMMAND_AI_ALARM_READ, Some(ch), body.as_bytes(), shutdown)? {
        Ok(xml) => {
            raw_tag_summary.insert(summary_key.to_owned(), list_xml_tag_names(&xml));
            Ok(parse_ai_alarm_xml(ai_type, &xml))
        }
        Err(status) => Ok(BaichuanAiAlarmSettings {
            ai_type: ai_type.to_owned(),
            error_status: Some(status),
            ..Default::default()
        }),
    }
}

fn read_task_state(
    rpc: &mut BaichuanXmlSession,
    msg_id: u32,
    ch: u8,
    summary_key: &str,
    raw_tag_summary: &mut BTreeMap<String, Vec<String>>,
    shutdown: &Shutdown,
) -> anyhow::Result<BaichuanTaskState> {
    match rpc.request_raw_xml(msg_id, Some(ch), &[], shutdown)? {
        Ok(xml) => {
            raw_tag_summary.insert(summary_key.to_owned(), list_xml_tag_names(&xml));
            let enabled = extract_xml_bool_any(&xml, &["enable", "bEnable"]);
            let schedules = parse_task_schedules(&xml);
            Ok(BaichuanTaskState {
                supported: true,
                enabled,
                schedules,
                error_status: None,
            })
        }
        Err(status) => Ok(BaichuanTaskState {
            supported: false,
            enabled: None,
            schedules: Vec::new(),
            error_status: Some(status),
        }),
    }
}

const BATTERY_LIST_BODY: &str = "<body><BatteryList version=\"1.1\"></BatteryList></body>";

fn build_battery_info_body(ch: u8) -> String {
    format!("<body><BatteryInfo version=\"1.1\"><channelId>{ch}</channelId></BatteryInfo></body>")
}

fn read_battery_state(
    rpc: &mut BaichuanXmlSession,
    ch: u8,
    raw_tag_summary: &mut BTreeMap<String, Vec<String>>,
    shutdown: &Shutdown,
) -> anyhow::Result<BaichuanBatterySettings> {
    read_battery_with(ch, raw_tag_summary, |msg_id, channel, body| {
        rpc.request_raw_xml(msg_id, channel, body, shutdown)
    })
}

fn read_battery_with<F>(
    ch: u8,
    raw_tag_summary: &mut BTreeMap<String, Vec<String>>,
    mut request: F,
) -> anyhow::Result<BaichuanBatterySettings>
where
    F: FnMut(u32, Option<u8>, &[u8]) -> anyhow::Result<Result<String, u16>>,
{
    let battery_info_body = build_battery_info_body(ch);
    let attempts = [
        (
            COMMAND_BATTERY_INFO,
            Some(ch),
            battery_info_body.as_bytes(),
            "battery_253",
            false,
        ),
        (
            COMMAND_BATTERY_INFO,
            None,
            battery_info_body.as_bytes(),
            "battery_253",
            false,
        ),
        (
            COMMAND_BATTERY_INFO,
            Some(ch),
            [].as_slice(),
            "battery_253",
            false,
        ),
        (
            COMMAND_BATTERY_LIST,
            Some(ch),
            BATTERY_LIST_BODY.as_bytes(),
            "battery_252",
            true,
        ),
        (
            COMMAND_BATTERY_LIST,
            None,
            BATTERY_LIST_BODY.as_bytes(),
            "battery_252",
            true,
        ),
        (
            COMMAND_BATTERY_LIST,
            None,
            [].as_slice(),
            "battery_252",
            true,
        ),
    ];
    let mut last_error = None;
    let mut first_supported_without_telemetry = None;
    for (msg_id, channel_opt, body, summary_key, is_list) in attempts {
        match request(msg_id, channel_opt, body)? {
            Ok(xml) => {
                let tags = list_xml_tag_names(&xml);
                tracing::debug!(
                    msg_id,
                    channel = ?channel_opt,
                    tags = ?tags,
                    "Reolink Baichuan battery query succeeded"
                );
                raw_tag_summary.insert(summary_key.to_owned(), tags);
                let parsed = if is_list {
                    parse_battery_list_xml(&xml, ch)
                } else {
                    parse_battery_xml(&xml)
                };
                if parsed.percent.is_some()
                    || parsed.charge_status.is_some()
                    || parsed.voltage_mv.is_some()
                    || parsed.temperature_c.is_some()
                {
                    return Ok(parsed);
                }
                if first_supported_without_telemetry.is_none() {
                    first_supported_without_telemetry = Some(parsed);
                }
            }
            Err(status) => {
                tracing::debug!(
                    msg_id,
                    channel = ?channel_opt,
                    status,
                    "Reolink Baichuan battery query returned error status"
                );
                last_error = Some(status);
            }
        }
    }
    Ok(
        first_supported_without_telemetry.unwrap_or_else(|| BaichuanBatterySettings {
            error_status: last_error,
            ..Default::default()
        }),
    )
}

fn build_ai_get_body(ch: u8, ai_type: &str) -> String {
    format!(
        "<body><AiDetectCfg version=\"1.1\"><chn>{ch}</chn><type>{}</type></AiDetectCfg></body>",
        escape_xml_text(ai_type)
    )
}

fn apply_pir_patch(
    rpc: &mut BaichuanXmlSession,
    ch: u8,
    enabled: Option<bool>,
    sensitivity: Option<u32>,
    shutdown: &Shutdown,
) -> anyhow::Result<()> {
    let current = rpc
        .request_raw_xml(COMMAND_PIR_READ, Some(ch), &[], shutdown)?
        .map_err(|status| anyhow::anyhow!("GetPir failed with status {status}"))?;
    let mut updated = current;
    if let Some(on) = enabled {
        let val = if on { "1" } else { "0" };
        updated = set_xml_tag_text_first_existing(&updated, &["enable", "bEnable"], val)
            .ok_or_else(|| anyhow::anyhow!("PirInfo XML missing <enable> tag"))?;
    }
    if let Some(sens) = sensitivity {
        let clamped = sens.min(100).to_string();
        updated =
            set_xml_tag_text_first_existing(&updated, &["sensiValue", "sensitivity"], &clamped)
                .ok_or_else(|| anyhow::anyhow!("PirInfo XML missing sensitivity tag"))?;
    }
    rpc.request_raw_xml(COMMAND_PIR_WRITE, Some(ch), updated.as_bytes(), shutdown)?
        .map_err(|status| anyhow::anyhow!("SetPir failed with status {status}"))?;
    Ok(())
}

fn apply_ai_patch(
    rpc: &mut BaichuanXmlSession,
    ch: u8,
    ai_type: &str,
    enabled: Option<bool>,
    sensitivity: Option<u32>,
    shutdown: &Shutdown,
) -> anyhow::Result<()> {
    let req = build_ai_get_body(ch, ai_type);
    let current = rpc
        .request_raw_xml(COMMAND_AI_ALARM_READ, Some(ch), req.as_bytes(), shutdown)?
        .map_err(|status| anyhow::anyhow!("GetAiAlarm({ai_type}) failed with status {status}"))?;
    let updated = patch_ai_xml(current, ai_type, enabled, sensitivity)?;
    rpc.request_raw_xml(
        COMMAND_AI_ALARM_WRITE,
        Some(ch),
        updated.as_bytes(),
        shutdown,
    )?
    .map_err(|status| anyhow::anyhow!("SetAiAlarm({ai_type}) failed with status {status}"))?;
    Ok(())
}

fn patch_ai_xml(
    current: String,
    ai_type: &str,
    enabled: Option<bool>,
    sensitivity: Option<u32>,
) -> anyhow::Result<String> {
    let mut updated = current;
    if let Some(on) = enabled {
        let val = if on { "1" } else { "0" };
        updated = set_xml_tag_text_first_existing(&updated, &["enable", "bEnable"], val)
            .ok_or_else(|| anyhow::anyhow!("AiDetectCfg({ai_type}) XML missing <enable> tag"))?;
    }
    if let Some(sens) = sensitivity {
        let clamped = sens.min(100).to_string();
        updated =
            set_xml_tag_text_first_existing(&updated, &["sensitivity", "sensiValue"], &clamped)
                .ok_or_else(|| {
                    anyhow::anyhow!("AiDetectCfg({ai_type}) XML missing sensitivity tag")
                })?;
    }
    Ok(updated)
}

fn patch_xml_fields(
    mut xml: String,
    patches: &[(&[&str], Option<&str>, bool)],
    label: &str,
) -> anyhow::Result<String> {
    for &(candidates, value, required) in patches {
        let Some(value) = value else {
            continue;
        };
        if let Some(next) = set_xml_tag_text_first_existing(&xml, candidates, value) {
            xml = next;
        } else if required {
            anyhow::bail!("{label} XML missing expected tag among {candidates:?}");
        }
    }
    Ok(xml)
}

fn patch_email_xml(current: String, cfg: &BaichuanEmailPushConfig) -> anyhow::Result<String> {
    let port_str = cfg.smtp_port.to_string();
    let ssl_str = if cfg.ssl { "1" } else { "0" };
    patch_xml_fields(
        current,
        &[
            (&["enable", "bEnable"], Some("1"), false),
            (
                &["smtpServer", "server"],
                Some(cfg.smtp_host.as_str()),
                true,
            ),
            (&["smtpPort", "port"], Some(port_str.as_str()), true),
            (&["ssl", "sslEnable", "bSsl"], Some(ssl_str), false),
            (&["userName", "username"], Some(cfg.username.as_str()), true),
            (&["password", "pwd"], Some(cfg.password.as_str()), true),
            (&["sender", "from"], Some(cfg.sender.as_str()), false),
            (
                &["address1", "addr1", "receiver1", "recipient"],
                Some(cfg.recipient.as_str()),
                true,
            ),
        ],
        "Email",
    )
}

fn patch_ftp_xml(current: String, cfg: &BaichuanFtpPushConfig) -> anyhow::Result<String> {
    let port_str = cfg.ftp_port.to_string();
    let only_ftps_str = if cfg.only_ftps { "1" } else { "0" };
    patch_xml_fields(
        current,
        &[
            (&["server"], Some(cfg.ftp_host.as_str()), true),
            (&["port"], Some(port_str.as_str()), true),
            (&["anonymous", "nonymous"], Some("0"), false),
            (&["userName", "username"], Some(cfg.username.as_str()), true),
            (&["password", "pwd"], Some(cfg.password.as_str()), true),
            (&["onlyFtps"], Some(only_ftps_str), false),
            (&["remoteDir"], cfg.remote_dir.as_deref(), false),
            (&["mode"], cfg.mode.as_deref(), false),
            (&["picPolicy"], cfg.pic_policy.as_deref(), false),
            (&["videoPolicy"], cfg.video_policy.as_deref(), false),
            (&["streamType"], cfg.stream_type.as_deref(), false),
        ],
        "Ftp",
    )
}

fn apply_email_config(
    rpc: &mut BaichuanXmlSession,
    cfg: &BaichuanEmailPushConfig,
    shutdown: &Shutdown,
) -> anyhow::Result<String> {
    let current = rpc
        .request_raw_xml(COMMAND_EMAIL_READ, None, &[], shutdown)?
        .map_err(|status| anyhow::anyhow!("GetEmail failed with status {status}"))?;
    let updated = patch_email_xml(current, cfg)?;
    rpc.request_raw_xml(COMMAND_EMAIL_WRITE, None, updated.as_bytes(), shutdown)?
        .map_err(|status| anyhow::anyhow!("SetEmail failed with status {status}"))?;
    Ok(updated)
}

fn apply_ftp_config(
    rpc: &mut BaichuanXmlSession,
    cfg: &BaichuanFtpPushConfig,
    shutdown: &Shutdown,
) -> anyhow::Result<String> {
    let current = rpc
        .request_raw_xml(COMMAND_FTP_READ, None, &[], shutdown)?
        .map_err(|status| anyhow::anyhow!("GetFtp failed with status {status}"))?;
    let updated = patch_ftp_xml(current, cfg)?;
    rpc.request_raw_xml(COMMAND_FTP_WRITE, None, updated.as_bytes(), shutdown)?
        .map_err(|status| anyhow::anyhow!("SetFtp failed with status {status}"))?;
    Ok(updated)
}

fn apply_task_enable(
    rpc: &mut BaichuanXmlSession,
    read_id: u32,
    write_id: u32,
    ch: u8,
    enabled: bool,
    label: &str,
    shutdown: &Shutdown,
) -> anyhow::Result<()> {
    let current = rpc
        .request_raw_xml(read_id, Some(ch), &[], shutdown)?
        .map_err(|status| anyhow::anyhow!("Get{label} failed with status {status}"))?;
    let val = if enabled { "1" } else { "0" };
    let updated = set_xml_tag_text_first_existing(&current, &["enable", "bEnable"], val)
        .ok_or_else(|| anyhow::anyhow!("{label} XML missing <enable> tag"))?;
    rpc.request_raw_xml(write_id, Some(ch), updated.as_bytes(), shutdown)?
        .map_err(|status| anyhow::anyhow!("Set{label} failed with status {status}"))?;
    Ok(())
}

fn parse_task_schedules(xml: &str) -> Vec<BaichuanTaskSchedule> {
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while let Some(rel) = xml[cursor..].find("<item") {
        let start = cursor + rel;
        let Some(rel_end) = xml[start..].find("</item>") else {
            break;
        };
        let block = &xml[start..start + rel_end + "</item>".len()];
        cursor = start + rel_end + "</item>".len();
        let Some(trigger_type) = extract_xml_tag_text(block, "type") else {
            continue;
        };
        let table =
            extract_xml_text_any(block, &["valueTable", "table", "schedule"]).unwrap_or_default();
        let trimmed = table.trim();
        let active_slots = trimmed.bytes().filter(|&b| b == b'1').count();
        out.push(BaichuanTaskSchedule {
            trigger_type,
            active_slots,
            total_slots: trimmed.len(),
        });
        if out.len() >= 16 {
            break;
        }
    }
    out
}

fn extract_tagged_u32(xml: &str, candidates: &[&str]) -> (Option<u32>, Option<String>) {
    candidates
        .iter()
        .find_map(|tag| extract_xml_u32(xml, tag).map(|val| (Some(val), Some((*tag).to_owned()))))
        .unwrap_or((None, None))
}

fn parse_pir_xml(xml: &str) -> BaichuanPirSettings {
    let (sensitivity, sensitivity_tag) = extract_tagged_u32(xml, &["sensiValue", "sensitivity"]);
    BaichuanPirSettings {
        supported: true,
        enabled: extract_xml_bool_any(xml, &["enable", "bEnable"]),
        sensitivity,
        sensitivity_tag,
        reduce_false_alarm: extract_xml_bool_any(xml, &["reduceFalseAlarm"]),
        interval: extract_xml_u32(xml, "interval"),
        error_status: None,
    }
}

fn parse_ai_alarm_xml(ai_type: &str, xml: &str) -> BaichuanAiAlarmSettings {
    let (sensitivity, sensitivity_tag) = extract_tagged_u32(xml, &["sensitivity", "sensiValue"]);
    let enabled = extract_xml_bool_any(xml, &["enable", "bEnable"])
        .or_else(|| sensitivity.map(|val| val > 0));
    BaichuanAiAlarmSettings {
        ai_type: ai_type.to_owned(),
        supported: true,
        enabled,
        sensitivity,
        sensitivity_tag,
        error_status: None,
    }
}

fn parse_battery_xml(xml: &str) -> BaichuanBatterySettings {
    BaichuanBatterySettings {
        supported: true,
        percent: extract_xml_u32_any(
            xml,
            &["batteryPercent", "capacity", "percent", "electricity"],
        ),
        charge_status: extract_xml_text_any(xml, &["chargeStatus", "charging", "status"]),
        temperature_c: extract_xml_text_any(xml, &["temperature", "temp"])
            .and_then(|s| s.parse::<i32>().ok()),
        voltage_mv: extract_xml_u32_any(xml, &["voltage"]),
        current_ma: extract_xml_text_any(xml, &["current"]).and_then(|s| s.parse::<i32>().ok()),
        error_status: None,
    }
}

fn battery_settings_from_fields(fields: &BTreeMap<String, String>) -> BaichuanBatterySettings {
    let first =
        |keys: &[&str]| -> Option<String> { keys.iter().find_map(|key| fields.get(*key).cloned()) };
    BaichuanBatterySettings {
        supported: true,
        percent: first(&["batteryPercent", "capacity", "percent", "electricity"])
            .and_then(|s| s.parse::<u32>().ok()),
        charge_status: first(&["chargeStatus", "charging", "status"]),
        temperature_c: first(&["temperature", "temp"]).and_then(|s| s.parse::<i32>().ok()),
        voltage_mv: first(&["voltage"]).and_then(|s| s.parse::<u32>().ok()),
        current_ma: first(&["current"]).and_then(|s| s.parse::<i32>().ok()),
        error_status: None,
    }
}

fn entry_channel_id(fields: &BTreeMap<String, String>) -> Option<Option<u8>> {
    let raw = fields.get("channelId").or_else(|| fields.get("chn"))?;
    Some(raw.parse::<u8>().ok())
}

fn parse_battery_list_xml(xml: &str, ch: u8) -> BaichuanBatterySettings {
    let entries = collect_battery_list_entries(xml);
    if entries.is_empty() {
        return parse_battery_xml(xml);
    }
    let has_channel_tag = entries
        .iter()
        .any(|entry| entry_channel_id(entry).is_some());
    if has_channel_tag {
        entries
            .into_iter()
            .find(|entry| entry_channel_id(entry) == Some(Some(ch)))
            .map_or_else(BaichuanBatterySettings::default, |entry| {
                battery_settings_from_fields(&entry)
            })
    } else {
        entries.into_iter().next().map_or_else(
            || parse_battery_xml(xml),
            |entry| battery_settings_from_fields(&entry),
        )
    }
}

#[derive(Default)]
struct BatteryListCollector {
    path: Vec<String>,
    text: String,
    wrapped_entries: Vec<BTreeMap<String, String>>,
    current_wrapped: Option<BTreeMap<String, String>>,
    flat_entries: Vec<BTreeMap<String, String>>,
    current_flat: BTreeMap<String, String>,
}

impl BatteryListCollector {
    fn on_start(&mut self, name: String) {
        let in_list = self.path.last().is_some_and(|p| p == "BatteryList");
        if in_list
            && self.current_wrapped.is_none()
            && matches!(name.as_str(), "Battery" | "item" | "BatteryInfo")
        {
            self.current_wrapped = Some(BTreeMap::new());
        }
        self.path.push(name);
        self.text.clear();
    }

    fn on_empty(&mut self, name: String) {
        if let Some(entry) = self.current_wrapped.as_mut() {
            entry.entry(name).or_default();
        } else if self.path.last().is_some_and(|p| p == "BatteryList") {
            self.current_flat.entry(name).or_default();
        }
    }

    fn on_end(&mut self) -> bool {
        let Some(name) = self.path.pop() else {
            return false;
        };
        let value = self.text.trim().to_owned();
        self.text.clear();
        if let Some(entry) = self.current_wrapped.as_mut() {
            if matches!(name.as_str(), "Battery" | "item" | "BatteryInfo")
                && self.path.last().is_some_and(|p| p == "BatteryList")
            {
                self.wrapped_entries
                    .push(self.current_wrapped.take().unwrap_or_default());
            } else if !value.is_empty() {
                entry.entry(name).or_insert(value);
            }
        } else if self.path.last().is_some_and(|p| p == "BatteryList") {
            if matches!(name.as_str(), "channelId" | "chn")
                && (self.current_flat.contains_key("channelId")
                    || self.current_flat.contains_key("chn"))
            {
                self.flat_entries
                    .push(std::mem::take(&mut self.current_flat));
            }
            if !value.is_empty() {
                self.current_flat.insert(name, value);
            }
        }
        true
    }

    fn finish(mut self) -> Vec<BTreeMap<String, String>> {
        if !self.current_flat.is_empty() {
            self.flat_entries.push(self.current_flat);
        }
        if self.wrapped_entries.is_empty() {
            self.flat_entries
        } else {
            self.wrapped_entries
        }
    }
}

fn collect_battery_list_entries(xml: &str) -> Vec<BTreeMap<String, String>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut acc = BatteryListCollector::default();
    while let Ok(event) = reader.read_event() {
        match event {
            XmlEvent::Start(elem) => acc.on_start(elem.local_name().as_ref().to_owned()),
            XmlEvent::Empty(elem) => acc.on_empty(elem.local_name().as_ref().to_owned()),
            XmlEvent::Text(raw) => acc.text.push_str(raw.as_ref()),
            XmlEvent::GeneralRef(raw) => {
                if let Ok(Some(ch)) = raw.resolve_char_ref() {
                    acc.text.push(ch);
                } else if let Some(entity) = quick_xml::escape::resolve_xml_entity(raw.as_ref()) {
                    acc.text.push_str(entity);
                }
            }
            XmlEvent::CData(raw) => acc.text.push_str(raw.as_ref()),
            XmlEvent::End(_) if !acc.on_end() => break,
            XmlEvent::Eof => break,
            _ => {}
        }
    }
    acc.finish()
}

fn parse_email_xml(xml: &str) -> BaichuanEmailSettings {
    BaichuanEmailSettings {
        supported: true,
        enabled: extract_xml_bool_any(xml, &["enable", "bEnable"]),
        smtp_server: extract_xml_text_any(xml, &["smtpServer", "server"]),
        smtp_port: extract_xml_u32_any(xml, &["smtpPort", "port"])
            .and_then(|v| u16::try_from(v).ok()),
        ssl: extract_xml_bool_any(xml, &["ssl", "sslEnable", "bSsl"]),
        username_configured: extract_xml_text_any(xml, &["userName", "username"])
            .is_some_and(|s| !s.is_empty()),
        password_configured: extract_xml_text_any(xml, &["password", "pwd"])
            .is_some_and(|s| !s.is_empty()),
        sender_configured: extract_xml_text_any(xml, &["sender", "from"])
            .is_some_and(|s| !s.is_empty()),
        recipient_configured: extract_xml_text_any(
            xml,
            &["address1", "addr1", "receiver1", "recipient"],
        )
        .is_some_and(|s| !s.is_empty()),
        attachment: extract_xml_text_any(xml, &["attachment", "attachType"]),
        attachment_type: extract_xml_text_any(xml, &["attachmentType"]),
        email_attach_type: extract_xml_text_any(xml, &["emailAttachType"]),
        email_attach_ability: extract_xml_text_any(xml, &["emailAttachAbility"]),
        interval: extract_xml_u32(xml, "interval"),
        error_status: None,
    }
}

fn parse_ftp_xml(xml: &str) -> BaichuanFtpSettings {
    BaichuanFtpSettings {
        supported: true,
        server: extract_xml_text_any(xml, &["server"]),
        port: extract_xml_u32_any(xml, &["port"]).and_then(|v| u16::try_from(v).ok()),
        anonymous: extract_xml_bool_any(xml, &["anonymous", "nonymous"]),
        remote_dir: extract_xml_text_any(xml, &["remoteDir"]),
        username_configured: extract_xml_text_any(xml, &["userName", "username"])
            .is_some_and(|s| !s.is_empty()),
        password_configured: extract_xml_text_any(xml, &["password", "pwd"])
            .is_some_and(|s| !s.is_empty()),
        stream_type: extract_xml_text_any(xml, &["streamType"]),
        mode: extract_xml_text_any(xml, &["mode"]),
        pic_policy: extract_xml_text_any(xml, &["picPolicy"]),
        video_policy: extract_xml_text_any(xml, &["videoPolicy"]),
        pic_width: extract_xml_u32_any(xml, &["picWidth"]),
        pic_height: extract_xml_u32_any(xml, &["picHeight"]),
        pic_type: extract_xml_text_any(xml, &["picType"]),
        only_ftps: extract_xml_bool_any(xml, &["onlyFtps"]),
        support_test: extract_xml_bool_any(xml, &["supportTest"]),
        delay: extract_xml_u32_any(xml, &["delay"]),
        video_delay_list: extract_xml_text_any(xml, &["videoDelayList"]),
        auto_dir: extract_xml_text_any(xml, &["autoDir"]),
        intervals: extract_xml_u32_any(xml, &["intervals", "interval"]),
        error_status: None,
    }
}

/// Lists distinct element tag names in document order without reading any text content.
fn list_xml_tag_names(xml: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let mut pos = 0;
    while let Some(rel_lt) = xml[pos..].find('<') {
        let start = pos + rel_lt + 1;
        let rest = &xml[start..];
        let Some(rel_gt) = rest.find('>') else {
            break;
        };
        let inside = rest[..rel_gt].trim();
        if !inside.starts_with('/') && !inside.starts_with('?') && !inside.starts_with('!') {
            let name = inside
                .trim_end_matches('/')
                .split_whitespace()
                .next()
                .unwrap_or("");
            if !name.is_empty() && !tags.iter().any(|existing| existing == name) {
                tags.push(name.to_owned());
            }
        }
        pos = start + rel_gt + 1;
    }
    tags
}

fn escape_xml_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
    out
}

/// Extracts text inside `<tag ...>text</tag>` or empty string for self-closing `<tag/>`.
fn extract_xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let (start, end, _) = find_xml_element_span(xml, tag)?;
    let slice = &xml[start..end];
    if slice.ends_with("/>") {
        return Some(String::new());
    }
    let open_end = slice.find('>')?;
    let close_start = slice.rfind("</")?;
    if close_start <= open_end {
        return None;
    }
    let raw = slice[open_end + 1..close_start].trim();
    Some(
        unescape(raw)
            .map(std::borrow::Cow::into_owned)
            .unwrap_or_else(|_| raw.to_owned()),
    )
}

fn extract_xml_text_any(xml: &str, tags: &[&str]) -> Option<String> {
    tags.iter().find_map(|tag| extract_xml_tag_text(xml, tag))
}

fn extract_xml_u32(xml: &str, tag: &str) -> Option<u32> {
    extract_xml_tag_text(xml, tag)?.parse::<u32>().ok()
}

fn extract_xml_u32_any(xml: &str, tags: &[&str]) -> Option<u32> {
    tags.iter().find_map(|tag| extract_xml_u32(xml, tag))
}

fn extract_xml_bool_any(xml: &str, tags: &[&str]) -> Option<bool> {
    let text = extract_xml_text_any(xml, tags)?;
    match text.trim().to_ascii_lowercase().as_str() {
        "1" | "true" => Some(true),
        "0" | "false" => Some(false),
        _ => None,
    }
}

fn set_xml_tag_text_first_existing(xml: &str, candidates: &[&str], value: &str) -> Option<String> {
    candidates
        .iter()
        .find_map(|tag| set_xml_tag_text(xml, tag, value))
}

/// Replaces inner text of existing `<tag>...</tag>` or expands self-closing `<tag/>`,
/// preserving attributes, sibling elements, and schedules intact.
fn set_xml_tag_text(xml: &str, tag: &str, value: &str) -> Option<String> {
    let (start, end, is_self_closing) = find_xml_element_span(xml, tag)?;
    let escaped = escape_xml_text(value);
    let mut out = String::with_capacity(xml.len() + escaped.len() + tag.len() + 4);
    out.push_str(&xml[..start]);
    if is_self_closing {
        let open_part = xml[start..end].trim_end_matches("/>").trim_end();
        out.push_str(open_part);
        out.push('>');
        out.push_str(&escaped);
        out.push_str("</");
        out.push_str(tag);
        out.push('>');
    } else {
        let slice = &xml[start..end];
        let open_end = slice.find('>')?;
        let close_start = slice.rfind("</")?;
        out.push_str(&slice[..open_end + 1]);
        out.push_str(&escaped);
        out.push_str(&slice[close_start..]);
    }
    out.push_str(&xml[end..]);
    Some(out)
}

fn find_xml_element_span(xml: &str, tag: &str) -> Option<(usize, usize, bool)> {
    let mut search_from = 0;
    let needle = format!("<{tag}");
    while let Some(rel) = xml[search_from..].find(&needle) {
        let start = search_from + rel;
        let after_name = start + needle.len();
        let next_ch = xml[after_name..].chars().next();
        if !matches!(next_ch, Some('>' | ' ' | '\t' | '\r' | '\n' | '/')) {
            search_from = after_name;
            continue;
        }
        let open_gt_rel = xml[after_name..].find('>')?;
        let open_end = after_name + open_gt_rel + 1;
        if xml[start..open_end].trim_end().ends_with("/>") {
            return Some((start, open_end, true));
        }
        let close_tag = format!("</{tag}>");
        let close_rel = xml[open_end..].find(&close_tag)?;
        let end = open_end + close_rel + close_tag.len();
        return Some((start, end, false));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_xml_tag_text_updates_paired_and_self_closing_and_preserves_siblings() {
        let xml = "<body><Email version=\"1.1\"><enable>0</enable><smtpServer /><smtpPort>465</smtpPort><schedule><Mon>1111</Mon></schedule></Email></body>";
        let updated = set_xml_tag_text(xml, "enable", "1").unwrap();
        let updated = set_xml_tag_text(&updated, "smtpServer", "192.168.92.193").unwrap();
        let updated = set_xml_tag_text(&updated, "smtpPort", "2525").unwrap();

        assert!(updated.contains("<enable>1</enable>"));
        assert!(updated.contains("<smtpServer>192.168.92.193</smtpServer>"));
        assert!(updated.contains("<smtpPort>2525</smtpPort>"));
        assert!(updated.contains("<schedule><Mon>1111</Mon></schedule>"));
        assert!(updated.contains("<Email version=\"1.1\">"));
        assert_eq!(set_xml_tag_text(&updated, "en", "0"), None);
    }

    #[test]
    fn escape_xml_text_escapes_all_xml_entities() {
        assert_eq!(
            escape_xml_text("a&b<c>\"d\"'e'"),
            "a&amp;b&lt;c&gt;&quot;d&quot;&apos;e&apos;"
        );
    }

    #[test]
    fn list_xml_tag_names_never_includes_values() {
        let xml = "<body><Email version=\"1.1\"><userName>secret_user</userName><password>hunter2</password><smtpServer /></Email></body>";
        let tags = list_xml_tag_names(xml);
        assert_eq!(
            tags,
            vec!["body", "Email", "userName", "password", "smtpServer"]
        );
        let joined = tags.join(",");
        assert!(!joined.contains("secret_user"));
        assert!(!joined.contains("hunter2"));
    }

    #[test]
    fn parsers_extract_pir_ai_battery_and_email_redacted() {
        let pir_xml = "<body><PirInfo version=\"1.1\"><enable>1</enable><sensiValue>80</sensiValue><reduceFalseAlarm>1</reduceFalseAlarm><interval>15</interval></PirInfo></body>";
        let pir = parse_pir_xml(pir_xml);
        assert_eq!(pir.enabled, Some(true));
        assert_eq!(pir.sensitivity, Some(80));
        assert_eq!(pir.sensitivity_tag.as_deref(), Some("sensiValue"));
        assert_eq!(pir.reduce_false_alarm, Some(true));
        assert_eq!(pir.interval, Some(15));

        let ai_xml = "<body><AiDetectCfg version=\"1.1\"><chn>0</chn><type>people</type><enable>1</enable><sensitivity>65</sensitivity></AiDetectCfg></body>";
        let ai = parse_ai_alarm_xml("people", ai_xml);
        assert_eq!(ai.enabled, Some(true));
        assert_eq!(ai.sensitivity, Some(65));

        let bat_xml = "<body><BatteryInfo><batteryPercent>91</batteryPercent><chargeStatus>charging</chargeStatus><temperature>24</temperature></BatteryInfo></body>";
        let bat = parse_battery_xml(bat_xml);
        assert_eq!(bat.percent, Some(91));
        assert_eq!(bat.charge_status.as_deref(), Some("charging"));
        assert_eq!(bat.temperature_c, Some(24));

        let email_xml = "<body><Email><enable>1</enable><smtpServer>192.168.92.193</smtpServer><smtpPort>2525</smtpPort><ssl>0</ssl><userName>argus</userName><password>pw</password><sender>a@b</sender><address1>c@d</address1></Email></body>";
        let email = parse_email_xml(email_xml);
        assert_eq!(email.enabled, Some(true));
        assert_eq!(email.smtp_server.as_deref(), Some("192.168.92.193"));
        assert_eq!(email.smtp_port, Some(2525));
        assert_eq!(email.ssl, Some(false));
        assert!(email.username_configured);
        assert!(email.password_configured);
        assert!(email.sender_configured);
        assert!(email.recipient_configured);
    }

    #[test]
    fn ftp_xml_parser_and_patcher_handle_nonymous_only_ftps_and_schedules() {
        let ftp_xml = "<body><Ftp version=\"1.1\"><server /><port>21</port><nonymous>0</nonymous><remoteDir /><userName /><password /><supportTest>1</supportTest><streamType>0</streamType><mode>0</mode><picPolicy>0</picPolicy><videoPolicy>0</videoPolicy><onlyFtps>1</onlyFtps><delay>8</delay></Ftp></body>";
        let initial = parse_ftp_xml(ftp_xml);
        assert!(initial.supported);
        assert_eq!(initial.anonymous, Some(false));
        assert_eq!(initial.only_ftps, Some(true));
        assert_eq!(initial.support_test, Some(true));
        assert_eq!(initial.delay, Some(8));

        let patched = patch_ftp_xml(
            ftp_xml.to_owned(),
            &BaichuanFtpPushConfig {
                ftp_host: "192.168.92.193".to_owned(),
                ftp_port: 2121,
                username: "argus_push".to_owned(),
                password: "secret_value".to_owned(),
                remote_dir: Some("clips".to_owned()),
                only_ftps: false,
                mode: Some("2".to_owned()),
                pic_policy: Some("1".to_owned()),
                video_policy: Some("1".to_owned()),
                stream_type: Some("1".to_owned()),
                enable_ftp_task: true,
                send_test_ftp: false,
            },
        )
        .unwrap();
        let after = parse_ftp_xml(&patched);
        assert_eq!(after.server.as_deref(), Some("192.168.92.193"));
        assert_eq!(after.port, Some(2121));
        assert_eq!(after.only_ftps, Some(false));
        assert_eq!(after.remote_dir.as_deref(), Some("clips"));
        assert_eq!(after.mode.as_deref(), Some("2"));
        assert_eq!(after.pic_policy.as_deref(), Some("1"));
        assert_eq!(after.video_policy.as_deref(), Some("1"));
        assert_eq!(after.stream_type.as_deref(), Some("1"));
        assert!(after.username_configured);
        assert!(after.password_configured);

        let task_xml = "<body><FtpTask version=\"1.1\"><channelId>0</channelId><enable>1</enable><typeScheduleList><item><type>people</type><valueTable>1110</valueTable></item><item><type>vehicle</type><valueTable>0000</valueTable></item></typeScheduleList></FtpTask></body>";
        let schedules = parse_task_schedules(task_xml);
        assert_eq!(
            schedules,
            vec![
                BaichuanTaskSchedule {
                    trigger_type: "people".to_owned(),
                    active_slots: 3,
                    total_slots: 4,
                },
                BaichuanTaskSchedule {
                    trigger_type: "vehicle".to_owned(),
                    active_slots: 0,
                    total_slots: 4,
                },
            ]
        );
    }

    #[test]
    fn battery_request_builder_and_fallback_to_battery_list() {
        assert_eq!(
            build_battery_info_body(0),
            "<body><BatteryInfo version=\"1.1\"><channelId>0</channelId></BatteryInfo></body>"
        );
        assert_eq!(
            build_battery_info_body(2),
            "<body><BatteryInfo version=\"1.1\"><channelId>2</channelId></BatteryInfo></body>"
        );

        let mut tags = BTreeMap::new();
        let mut calls = Vec::new();
        let info = read_battery_with(0, &mut tags, |msg_id, channel, body| {
            calls.push((msg_id, channel, String::from_utf8_lossy(body).into_owned()));
            Ok(Ok(
                "<body><BatteryInfo version=\"1.1\"><channelId>0</channelId><capacity>88</capacity><temperature>22</temperature><charging>1</charging><voltage>3950</voltage><current>420</current></BatteryInfo></body>".to_owned(),
            ))
        })
        .unwrap();
        assert_eq!(
            calls,
            vec![(
                COMMAND_BATTERY_INFO,
                Some(0),
                "<body><BatteryInfo version=\"1.1\"><channelId>0</channelId></BatteryInfo></body>"
                    .to_owned(),
            )]
        );
        assert!(tags.contains_key("battery_253"));
        assert!(!tags.contains_key("battery_252"));
        assert!(info.supported);
        assert_eq!(info.percent, Some(88));
        assert_eq!(info.charge_status.as_deref(), Some("1"));
        assert_eq!(info.temperature_c, Some(22));
        assert_eq!(info.voltage_mv, Some(3950));
        assert_eq!(info.current_ma, Some(420));

        let mut fallback_tags = BTreeMap::new();
        let mut fallback_calls = Vec::new();
        let fallback = read_battery_with(1, &mut fallback_tags, |msg_id, channel, body| {
            let body_str = String::from_utf8_lossy(body).into_owned();
            fallback_calls.push((msg_id, channel, body_str.clone()));
            match (msg_id, channel, body_str.as_str()) {
                (COMMAND_BATTERY_LIST, Some(1), BATTERY_LIST_BODY) => Ok(Ok(
                    "<body><BatteryList version=\"1.1\"><channelId>0</channelId><capacity>85</capacity><temperature>25</temperature><charging>1</charging><channelId>1</channelId><capacity>42</capacity><temperature>30</temperature><charging>0</charging></BatteryList></body>".to_owned(),
                )),
                _ => Ok(Err(400)),
            }
        })
        .unwrap();
        assert_eq!(
            fallback_calls,
            vec![
                (
                    COMMAND_BATTERY_INFO,
                    Some(1),
                    "<body><BatteryInfo version=\"1.1\"><channelId>1</channelId></BatteryInfo></body>"
                        .to_owned(),
                ),
                (
                    COMMAND_BATTERY_INFO,
                    None,
                    "<body><BatteryInfo version=\"1.1\"><channelId>1</channelId></BatteryInfo></body>"
                        .to_owned(),
                ),
                (COMMAND_BATTERY_INFO, Some(1), String::new()),
                (
                    COMMAND_BATTERY_LIST,
                    Some(1),
                    BATTERY_LIST_BODY.to_owned(),
                ),
            ]
        );
        assert!(fallback_tags.contains_key("battery_252"));
        assert!(fallback.supported);
        assert_eq!(fallback.percent, Some(42));
        assert_eq!(fallback.temperature_c, Some(30));
        assert_eq!(fallback.charge_status.as_deref(), Some("0"));
        assert_eq!(fallback.error_status, None);

        let mut error_tags = BTreeMap::new();
        let err = read_battery_with(0, &mut error_tags, |msg_id, _, _| match msg_id {
            COMMAND_BATTERY_INFO => Ok(Err(400)),
            COMMAND_BATTERY_LIST => Ok(Err(404)),
            other => panic!("unexpected command {other}"),
        })
        .unwrap();
        assert!(!err.supported);
        assert_eq!(err.error_status, Some(404));
    }

    #[test]
    fn battery_list_xml_handles_missing_channel_and_single_entry() {
        let multi = "<body><BatteryList version=\"1.1\"><channelId>0</channelId><batteryPercent>77</batteryPercent><chargeStatus>discharging</chargeStatus><temp>19</temp></BatteryList></body>";
        let ch0 = parse_battery_list_xml(multi, 0);
        assert!(ch0.supported);
        assert_eq!(ch0.percent, Some(77));
        assert_eq!(ch0.charge_status.as_deref(), Some("discharging"));
        assert_eq!(ch0.temperature_c, Some(19));

        let missing = parse_battery_list_xml(multi, 3);
        assert!(!missing.supported);
        assert_eq!(missing.percent, None);
    }

    #[test]
    fn battery_list_xml_parses_element_wrappers_before_channel_id_and_unescapes_entities() {
        let wrapped = concat!(
            "<body><BatteryList version=\"1.1\">",
            "<Battery><capacity>85</capacity><temperature>25</temperature><chargeStatus>fast&amp;ok</chargeStatus><channelId>0</channelId></Battery>",
            "<item><batteryPercent>42</batteryPercent><temp>30</temp><chargeStatus>idle</chargeStatus><channelId>1</channelId></item>",
            "</BatteryList></body>",
        );
        let ch0 = parse_battery_list_xml(wrapped, 0);
        assert!(ch0.supported);
        assert_eq!(ch0.percent, Some(85));
        assert_eq!(ch0.temperature_c, Some(25));
        assert_eq!(ch0.charge_status.as_deref(), Some("fast&ok"));

        let ch1 = parse_battery_list_xml(wrapped, 1);
        assert!(ch1.supported);
        assert_eq!(ch1.percent, Some(42));
        assert_eq!(ch1.temperature_c, Some(30));
        assert_eq!(ch1.charge_status.as_deref(), Some("idle"));

        let ch2 = parse_battery_list_xml(wrapped, 2);
        assert!(!ch2.supported);
    }

    #[test]
    fn patch_ai_xml_fails_when_requested_tag_is_missing() {
        let xml = "<body><AiDetectCfg><chn>0</chn><type>people</type><enable>1</enable></AiDetectCfg></body>";
        let err = patch_ai_xml(xml.to_owned(), "people", Some(false), Some(50)).unwrap_err();
        assert!(err.to_string().contains("sensitivity"));

        let missing_enable = "<body><AiDetectCfg><chn>0</chn><type>people</type><sensitivity>40</sensitivity></AiDetectCfg></body>";
        let err = patch_ai_xml(missing_enable.to_owned(), "people", Some(true), None).unwrap_err();
        assert!(err.to_string().contains("<enable>"));
    }

    #[test]
    fn send_baichuan_test_ftp_tolerates_non_fatal_probe_timeouts_and_rejections() {
        let shutdown = Shutdown::new();
        let (msg_id, status) = send_baichuan_test_ftp_with(0, &shutdown, |id, _| {
            if id == 142 {
                Err(anyhow::anyhow!("Baichuan request msg_id=142 timed out"))
            } else {
                Ok(Err(500))
            }
        })
        .unwrap();
        assert_eq!(msg_id, Some(140));
        assert_eq!(status, 500);

        let (msg_id, status) = send_baichuan_test_ftp_with(0, &shutdown, |id, _| {
            Err(anyhow::anyhow!("Baichuan request msg_id={id} timed out"))
        })
        .unwrap();
        assert_eq!(msg_id, None);
        assert_eq!(status, 408);

        shutdown.cancel();
        assert!(
            send_baichuan_test_ftp_with(0, &shutdown, |_, _| { Err(anyhow::anyhow!("cancelled")) })
                .is_err()
        );
    }
}
