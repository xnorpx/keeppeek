use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use isapi::management::{AudioChannel, DeviceInfo, Motion, PtzCapabilities, Query};
use onvif::soap::client::{AuthType, ClientBuilder, Credentials as OnvifCredentials};
use schema::{devicemgmt, media as onvif_media};
use tapo::blocking::RequestIdempotency;
use tapo::control::{
    probe_lens_mask, probe_motion_detection, probe_motor_capability, probe_presets,
};
use tapo::model::{MotorCapability, Preset as TapoPreset};
use url::Url;

use crate::server::camera_metadata;

use super::{
    CameraEntry, ServerState, VendorControl, dahua_client, dahua_route, execute_tapo_json,
    execute_tapo_subrequest, has_tapo_control_credentials, hikvision_client, hikvision_route,
    is_tapo_camera_entry, onvif_ptz_info, proto, tapo_child_id, vendor_control,
};
use crate::cameras::tapo::{TapoControlPool, camera_account_credentials};
use crate::cameras::{
    Camera, CameraCapabilities, CameraPorts, DeviceInfo as CameraDeviceInfo, OnvifPtzInfo, PtzInfo,
    PtzPreset, clean_identity_text, validate_pinned_onvif_endpoint,
};

const HTTPS_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const ONVIF_CAP_PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const TAPO_DEFAULT_ONVIF_PORT: u16 = 2020;

/// Exposed Tapo PTZ capability flags shared across Tapo 443 and ONVIF PTZ fallback paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::server) struct TapoPtzCapabilities {
    pub continuous_move: bool,
    pub presets: bool,
    pub stop: bool,
}

#[derive(Clone, Default)]
pub(in crate::server) struct Report {
    pub ptz: Option<PtzCapabilities>,
    device: Option<DeviceInfo>,
    pub(in crate::server) audio: Option<Vec<AudioChannel>>,
    motion: Option<bool>,
    inherited_audio: bool,
}

#[derive(Clone, Default)]
pub(in crate::server) struct DahuaReport {
    pub(in crate::server) device: Option<::dahua::record::SystemInfo>,
    pub(in crate::server) encode: Option<::dahua::record::EncodeConfig>,
    pub(in crate::server) ptz: Option<::dahua::record::PtzCapabilities>,
    pub(in crate::server) audio_output: Option<::dahua::record::AudioOutputCaps>,
    pub(in crate::server) talkback: Option<::dahua::audio::TalkbackSelection>,
    pub(in crate::server) motion: Option<bool>,
    pub(in crate::server) inherited_audio: bool,
}

impl ServerState {
    pub(in crate::server) fn probe_hikvision_capabilities(&self, ip: IpAddr) {
        let Some(camera) = self.camera(&ip.to_string()) else {
            return;
        };
        let Some(route) = hikvision_route(&camera) else {
            return;
        };
        let Some((mut client, device, https_port)) = open_hikvision_client(&camera, &route) else {
            return;
        };
        if let Some(port) = https_port {
            let mut cameras = self
                .cameras
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = cameras.iter_mut().find(|entry| {
                entry.info.id == camera.info.id
                    && Arc::ptr_eq(&entry.control_revision, &camera.control_revision)
            }) {
                entry.info.ports.https.get_or_insert(port);
                entry.info.web_url =
                    crate::server::camera_web_url(entry.configuration.ip, &entry.info.ports);
            }
        }
        let report = Report {
            device: device.or_else(|| probe(&mut client, DeviceInfo::query(), ip, "device")),
            ptz: probe(
                &mut client,
                PtzCapabilities::query(route.channel),
                ip,
                "PTZ",
            ),
            audio: probe(&mut client, AudioChannel::list(), ip, "audio"),
            motion: probe(&mut client, Motion::query(route.channel), ip, "motion")
                .map(|motion| motion.enabled()),
            inherited_audio: false,
        };
        self.apply_hikvision_capabilities(&camera, route.channel, report);
    }

    pub(in crate::server) fn apply_hikvision_capabilities(
        &self,
        previous: &CameraEntry,
        channel: u32,
        mut report: Report,
    ) {
        let mut cameras = self
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(camera) = cameras
            .iter_mut()
            .find(|camera| camera.info.id == previous.info.id)
        else {
            return;
        };
        if !Arc::ptr_eq(&camera.control_revision, &previous.control_revision) {
            return;
        }
        report.inherited_audio = camera
            .hikvision
            .as_ref()
            .map_or(camera.info.capabilities.audio, |cached| {
                cached.inherited_audio
            })
            || camera
                .info
                .profiles
                .iter()
                .any(|profile| profile.audio.is_some());
        if let Some(cached) = &camera.hikvision {
            if report.ptz.is_none() {
                report.ptz.clone_from(&cached.ptz);
            }
            if report.audio.is_none() {
                report.audio.clone_from(&cached.audio);
            }
            if report.device.is_none() {
                report.device.clone_from(&cached.device);
            }
            report.motion = report.motion.or(cached.motion);
        }
        let before_speaker = camera.speaker_available();
        let before_caps = camera.info.capabilities.clone();
        let before_talkback = camera_metadata::evaluate_camera_talkback(camera);
        let mut identity_changed = false;
        if let Some(device) = &report.device {
            identity_changed = apply_isapi_device_identity(camera, device);
        }
        camera.info.capabilities.ptz = report.ptz.as_ref().is_some_and(|ptz| {
            ptz.continuous_pan_tilt() || ptz.continuous_zoom() || ptz.max_presets() > 0
        });
        camera.info.capabilities.events |= report.motion.is_some();
        camera.info.capabilities.two_way_audio = report.audio.as_ref().is_some_and(|channels| {
            crate::isapi::select_talkback_channel(channels, channel).is_some()
        });
        camera.info.capabilities.audio = report.inherited_audio
            || report.audio.as_ref().is_some_and(|channels| {
                channels
                    .iter()
                    .any(|audio| associated(audio, channel) && audio.microphone_supported())
            });
        camera.hikvision = Some(report);
        camera.talkback_probed = true;
        let after_talkback = camera_metadata::evaluate_camera_talkback(camera);
        if before_speaker && !camera.speaker_available() {
            self.talkback.retire_source(&camera.info.id, &self.webrtc);
        }
        let changed = identity_changed
            || before_caps.ptz != camera.info.capabilities.ptz
            || before_caps.events != camera.info.capabilities.events
            || before_caps.audio != camera.info.capabilities.audio
            || before_caps.two_way_audio != camera.info.capabilities.two_way_audio
            || before_talkback != after_talkback;
        drop(cameras);
        if changed {
            self.webrtc.refresh_camera_capabilities(&previous.info.id);
        }
    }

    pub(in crate::server) fn probe_dahua_capabilities(&self, ip: IpAddr) {
        let Some(camera) = self.camera(&ip.to_string()) else {
            return;
        };
        let Some(route) = dahua_route(&camera) else {
            return;
        };
        let mut client = match dahua_client(&camera, &route) {
            Ok(client) => client,
            Err(error) => {
                tracing::debug!(%ip, %error, "Dahua CGI capability client is unavailable");
                return;
            }
        };
        let device = probe_dahua(
            &mut client,
            ip,
            "device",
            ::dahua::blocking::Client::system_info,
        );
        let encode = probe_dahua(
            &mut client,
            ip,
            "encode",
            ::dahua::blocking::Client::encode_config,
        );
        let ptz = probe_dahua(&mut client, ip, "PTZ", |c| {
            c.ptz_capabilities(route.channel)
        });
        let audio_output = probe_dahua(
            &mut client,
            ip,
            "audio_output",
            ::dahua::blocking::Client::audio_output_caps,
        );
        let motion = probe_dahua(
            &mut client,
            ip,
            "motion",
            ::dahua::blocking::Client::motion_detect_config,
        )
        .and_then(|config| config.channel(route.channel).map(|ch| ch.enabled));
        let imaging = probe_dahua(
            &mut client,
            ip,
            "video_color",
            ::dahua::blocking::Client::video_color_config,
        )
        .is_some();
        let report = DahuaReport {
            device,
            encode,
            ptz,
            audio_output,
            talkback: None,
            motion,
            inherited_audio: false,
        };
        self.apply_dahua_capabilities(&camera, route.channel, report, imaging);
    }

    pub(in crate::server) fn apply_dahua_capabilities(
        &self,
        previous: &CameraEntry,
        channel: ::dahua::Channel,
        mut report: DahuaReport,
        imaging_verified: bool,
    ) {
        let mut cameras = self
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(camera) = cameras
            .iter_mut()
            .find(|camera| camera.info.id == previous.info.id)
        else {
            return;
        };
        if !Arc::ptr_eq(&camera.control_revision, &previous.control_revision) {
            return;
        }
        let before_speaker = camera.speaker_available();
        let before_caps = camera.info.capabilities.clone();
        let before_talkback = camera_metadata::evaluate_camera_talkback(camera);
        let before_model = camera.info.model.clone();
        merge_cached_dahua_report(camera, &mut report);
        report.talkback = report.audio_output.as_ref().and_then(|caps| {
            crate::dahua::select_talkback_8k(caps, report.encode.as_ref(), channel)
        });
        apply_dahua_device_info(&mut camera.info, report.device.as_ref());
        apply_dahua_capability_flags(
            &mut camera.info.capabilities,
            &report,
            channel,
            imaging_verified,
        );
        camera.dahua = Some(report);
        camera.talkback_probed = true;
        let after_talkback = camera_metadata::evaluate_camera_talkback(camera);
        if before_speaker && !camera.speaker_available() {
            self.talkback.retire_source(&camera.info.id, &self.webrtc);
        }
        let changed = before_caps.ptz != camera.info.capabilities.ptz
            || before_caps.events != camera.info.capabilities.events
            || before_caps.audio != camera.info.capabilities.audio
            || before_caps.two_way_audio != camera.info.capabilities.two_way_audio
            || before_caps.imaging != camera.info.capabilities.imaging
            || before_model != camera.info.model
            || before_talkback != after_talkback;
        drop(cameras);
        if changed {
            self.webrtc.refresh_camera_capabilities(&previous.info.id);
        }
    }

    pub(in crate::server) fn probe_tapo_capabilities(&self, ip: IpAddr) {
        let Some(camera) = self.camera(&ip.to_string()) else {
            return;
        };
        if camera.info.is_reolink
            || hikvision_route(&camera).is_some()
            || dahua_route(&camera).is_some()
        {
            return;
        }
        if has_tapo_control_credentials(&camera.configuration) {
            let probe = probe_tapo_443_capabilities(&camera);
            self.apply_tapo_capabilities(&camera, probe);
            if tapo_child_id(&camera).is_none()
                && onvif_ptz_info(&camera).is_none()
                && let Some(updated) = self.camera(&ip.to_string())
                && updated.info.capabilities.ptz
                && onvif_ptz_info(&updated).is_none()
            {
                let port = updated
                    .configuration
                    .onvif_port
                    .or(updated.info.ports.onvif)
                    .filter(|port| *port != 0)
                    .unwrap_or(TAPO_DEFAULT_ONVIF_PORT);
                if let Some(ptz_info) = probe_onvif_ptz_info(&updated, port) {
                    self.apply_onvif_ptz_info(&updated, ptz_info);
                }
            }
            return;
        }
        if !is_tapo_camera_entry(&camera) || onvif_ptz_info(&camera).is_some() {
            return;
        }
        let port = camera
            .configuration
            .onvif_port
            .or(camera.info.ports.onvif)
            .filter(|port| *port != 0)
            .unwrap_or(TAPO_DEFAULT_ONVIF_PORT);
        if let Some(ptz_info) = probe_onvif_ptz_info(&camera, port) {
            self.apply_onvif_ptz_info(&camera, ptz_info);
        }
    }

    fn apply_tapo_capabilities(&self, previous: &CameraEntry, probe: TapoCapProbe) {
        let mut cameras = self
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(camera) = cameras
            .iter_mut()
            .find(|entry| entry.info.id == previous.info.id)
        else {
            return;
        };
        if !Arc::ptr_eq(&camera.control_revision, &previous.control_revision) {
            return;
        }
        let before_caps = camera.info.capabilities.clone();
        if let Some(ptz) = probe.ptz {
            camera.info.capabilities.ptz = ptz;
        }
        camera.info.capabilities.events |= probe.events;
        camera.info.capabilities.imaging |= probe.imaging;
        if let Some(port) = probe.https_port {
            camera.info.ports.https.get_or_insert(port);
        }
        if let Some(port) = probe.http_port {
            camera.info.ports.http.get_or_insert(port);
        }
        if !probe.presets.is_empty() {
            update_runtime_ptz_presets(camera, probe.presets);
        }
        let changed = before_caps.ptz != camera.info.capabilities.ptz
            || before_caps.events != camera.info.capabilities.events
            || before_caps.imaging != camera.info.capabilities.imaging;
        drop(cameras);
        if changed {
            self.webrtc.refresh_camera_capabilities(&previous.info.id);
        }
    }

    fn apply_onvif_ptz_info(&self, previous: &CameraEntry, ptz_info: PtzInfo) {
        let mut cameras = self
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(camera) = cameras
            .iter_mut()
            .find(|entry| entry.info.id == previous.info.id)
        else {
            return;
        };
        if !Arc::ptr_eq(&camera.control_revision, &previous.control_revision) {
            return;
        }
        let before_ptz = camera.info.capabilities.ptz;
        camera.info.capabilities.ptz = true;
        if let Some(runtime) = &mut camera.runtime_camera {
            runtime.capabilities.ptz = true;
            runtime.ptz = Some(ptz_info);
        } else {
            camera.runtime_camera = Some(minimal_runtime_camera(camera, ptz_info));
        }
        drop(cameras);
        if !before_ptz {
            self.webrtc.refresh_camera_capabilities(&previous.info.id);
        }
    }
}

#[derive(Default)]
struct TapoCapProbe {
    ptz: Option<bool>,
    events: bool,
    imaging: bool,
    https_port: Option<u16>,
    http_port: Option<u16>,
    presets: Vec<PtzPreset>,
}

fn probe_tapo_443_capabilities(camera: &CameraEntry) -> TapoCapProbe {
    let mut out = TapoCapProbe::default();
    let Ok((key, is_klap, client)) =
        TapoControlPool::global().get_or_create_for_camera(&camera.configuration)
    else {
        return out;
    };
    if is_klap {
        out.http_port = Some(key.control_port);
    } else {
        out.https_port = Some(key.control_port);
    }
    let child_id = tapo_child_id(camera);
    if let Ok(motor_val) = execute_tapo_json(
        &client,
        child_id,
        probe_motor_capability(),
        RequestIdempotency::IdempotentRead,
    ) && let Ok(motor) = MotorCapability::from_json(&motor_val)
    {
        out.ptz = Some(
            motor.step_supported
                || motor.continuous_supported
                || motor.pan_range.is_some()
                || motor.tilt_range.is_some(),
        );
    }
    if !is_klap
        && let Ok(val) = execute_tapo_subrequest(
            &client,
            child_id,
            probe_presets(),
            RequestIdempotency::IdempotentRead,
        )
        && let Ok(list) = TapoPreset::list_from_json(&val)
    {
        if !list.is_empty() {
            out.ptz = Some(true);
        }
        out.presets = list
            .into_iter()
            .map(|p| PtzPreset {
                token: p.id,
                name: clean_identity_text(&p.name),
            })
            .collect();
    }
    if execute_tapo_subrequest(
        &client,
        child_id,
        probe_motion_detection(None),
        RequestIdempotency::IdempotentRead,
    )
    .is_ok()
    {
        out.events = true;
    }
    if execute_tapo_subrequest(
        &client,
        child_id,
        probe_lens_mask(),
        RequestIdempotency::IdempotentRead,
    )
    .is_ok()
    {
        out.imaging = true;
    }
    out
}

fn update_runtime_ptz_presets(camera: &mut CameraEntry, presets: Vec<PtzPreset>) {
    if let Some(runtime) = &mut camera.runtime_camera {
        runtime.capabilities.ptz = true;
        if let Some(ptz) = &mut runtime.ptz {
            if ptz.presets.is_empty() {
                ptz.presets = presets;
            }
        } else {
            runtime.ptz = Some(PtzInfo {
                continuous_move: true,
                presets,
                ..PtzInfo::default()
            });
        }
    }
}

pub(in crate::server) fn minimal_runtime_camera(camera: &CameraEntry, ptz_info: PtzInfo) -> Camera {
    Camera {
        config: camera.configuration.clone(),
        reported_manufacturer: camera.reported_manufacturer.clone(),
        device: CameraDeviceInfo {
            manufacturer: camera.info.manufacturer.clone(),
            model: camera.info.model.clone(),
            firmware_version: camera.info.firmware_version.clone(),
            serial_number: camera.info.serial_number.clone(),
            hardware_id: camera.info.hardware_id.clone(),
            p2p_uid: camera.battery_uid.clone(),
        },
        hostname: camera.info.hostname.clone(),
        mac_address: camera.info.mac_address.clone(),
        ports: CameraPorts {
            http: camera.info.ports.http,
            https: camera.info.ports.https,
            rtsp: camera.info.ports.rtsp,
            onvif: camera.info.ports.onvif,
            media: camera.info.ports.media,
        },
        capabilities: CameraCapabilities {
            ptz: true,
            ..CameraCapabilities::default()
        },
        event_service: None,
        profiles: Vec::new(),
        is_reolink: false,
        ptz: Some(ptz_info),
        imaging: None,
    }
}

fn probe_onvif_ptz_info(camera: &CameraEntry, port: u16) -> Option<PtzInfo> {
    let ip = camera.configuration.ip;
    let addr = SocketAddr::new(ip, port);
    let device_url = Url::parse(&format!("http://{addr}/onvif/device_service")).ok()?;
    let account = camera_account_credentials(&camera.configuration).ok();
    let creds = account.map(|c| OnvifCredentials {
        username: c.username().to_owned(),
        password: c.password().to_owned(),
    });
    let dev_client = ClientBuilder::new(&device_url)
        .credentials(creds.clone())
        .auth_type(AuthType::Any)
        .timeout(ONVIF_CAP_PROBE_TIMEOUT)
        .follow_redirects(false)
        .build();
    let services = devicemgmt::get_services(
        &dev_client,
        &devicemgmt::GetServices {
            include_capability: false,
        },
    )
    .ok()?
    .service;
    let ptz_svc = services.iter().find(|s| s.namespace.contains("ptz/wsdl"))?;
    let ptz_url = validate_pinned_onvif_endpoint(&ptz_svc.x_addr, ip).ok()?;
    let media_svc = services
        .iter()
        .find(|s| s.namespace.contains("media/wsdl"))?;
    let media_url = validate_pinned_onvif_endpoint(&media_svc.x_addr, ip).ok()?;
    let media_client = ClientBuilder::new(&media_url)
        .credentials(creds)
        .auth_type(AuthType::Any)
        .timeout(ONVIF_CAP_PROBE_TIMEOUT)
        .follow_redirects(false)
        .build();
    let profiles = onvif_media::get_profiles(&media_client, &onvif_media::GetProfiles {})
        .ok()?
        .profiles;
    let profile = profiles
        .iter()
        .find(|p| p.ptz_configuration.is_some())
        .or_else(|| profiles.first())?;
    let profile_token = clean_identity_text(&profile.token.0)?;
    let cfg = profile.ptz_configuration.as_ref();
    let node_token = cfg.and_then(|c| clean_identity_text(&c.node_token.0));
    let continuous_move = cfg.is_none_or(|c| {
        c.default_continuous_pan_tilt_velocity_space.is_some()
            || c.default_continuous_zoom_velocity_space.is_some()
            || (c.default_absolute_pant_tilt_position_space.is_none()
                && c.default_relative_pan_tilt_translation_space.is_none())
    });
    Some(PtzInfo {
        continuous_move,
        onvif: Some(OnvifPtzInfo {
            service_url: ptz_url.into(),
            profile_token,
            node_token,
        }),
        ..PtzInfo::default()
    })
}

fn merge_cached_dahua_report(camera: &CameraEntry, report: &mut DahuaReport) {
    report.inherited_audio = camera
        .dahua
        .as_ref()
        .map_or(camera.info.capabilities.audio, |cached| {
            cached.inherited_audio
        })
        || camera
            .info
            .profiles
            .iter()
            .any(|profile| profile.audio.is_some());
    if let Some(cached) = &camera.dahua {
        if report.device.is_none() {
            report.device.clone_from(&cached.device);
        }
        if report.encode.is_none() {
            report.encode.clone_from(&cached.encode);
        }
        if report.ptz.is_none() {
            report.ptz.clone_from(&cached.ptz);
        }
        if report.audio_output.is_none() {
            report.audio_output.clone_from(&cached.audio_output);
        }
        report.motion = report.motion.or(cached.motion);
    }
}

fn apply_dahua_device_info(
    info: &mut crate::api::CameraInfo,
    device: Option<&::dahua::record::SystemInfo>,
) {
    let Some(device) = device else {
        return;
    };
    if let Some(model) = device
        .device_type
        .as_deref()
        .and_then(crate::cameras::clean_identity_text)
        && info
            .model
            .as_deref()
            .is_none_or(|existing| !existing.contains(&model))
    {
        info.model = Some(model);
    }
    fill_if_missing(&mut info.serial_number, device.serial_number.as_deref());
    fill_if_missing(
        &mut info.firmware_version,
        device.software_version.as_deref(),
    );
    fill_if_missing(&mut info.hardware_id, device.hardware_version.as_deref());
}

fn apply_dahua_capability_flags(
    capabilities: &mut crate::cameras::CameraCapabilities,
    report: &DahuaReport,
    channel: ::dahua::Channel,
    imaging_verified: bool,
) {
    capabilities.ptz = report.ptz.as_ref().is_some_and(|ptz| {
        ptz.supported
            && (ptz.supports_pan_tilt
                || ptz.supports_zoom
                || ptz.supports_presets
                || !ptz.presets.is_empty())
    });
    capabilities.events |= report.motion.is_some();
    capabilities.two_way_audio = report.talkback.is_some();
    capabilities.audio =
        report.inherited_audio || dahua_encode_has_audio(report.encode.as_ref(), channel);
    capabilities.imaging |= imaging_verified;
}

fn dahua_encode_has_audio(
    encode: Option<&::dahua::record::EncodeConfig>,
    channel: ::dahua::Channel,
) -> bool {
    let Some(ch) = encode.and_then(|cfg| cfg.channel(channel)) else {
        return false;
    };
    ch.main_formats
        .values()
        .chain(ch.extra_formats.values())
        .any(|stream| stream.audio.enabled == Some(true))
}

fn probe_dahua<Output>(
    client: &mut ::dahua::blocking::Client,
    ip: IpAddr,
    resource: &str,
    query: impl FnOnce(&mut ::dahua::blocking::Client) -> Result<Output, ::dahua::Error>,
) -> Option<Output> {
    match query(client) {
        Ok(value) => Some(value),
        Err(error) => {
            tracing::debug!(%ip, %error, resource, "Dahua CGI capability is not verified");
            None
        }
    }
}

fn apply_isapi_device_identity(camera: &mut CameraEntry, device: &DeviceInfo) -> bool {
    let mut changed = false;
    if camera
        .info
        .model
        .as_deref()
        .is_none_or(|existing| !existing.contains(device.model()))
    {
        camera.info.model = Some(device.model().to_owned());
        changed = true;
    }
    changed |= fill_if_missing(&mut camera.info.serial_number, device.serial());
    changed |= fill_if_missing(&mut camera.info.firmware_version, device.firmware());
    changed |= fill_if_missing(&mut camera.info.hardware_id, device.hardware_version());
    changed |= fill_if_missing(&mut camera.info.mac_address, device.mac_address());
    changed |= fill_if_missing(&mut camera.info.hostname, device.name());
    changed
}

fn fill_if_missing(slot: &mut Option<String>, value: Option<&str>) -> bool {
    let Some(clean) = value.and_then(crate::cameras::clean_identity_text) else {
        return false;
    };
    if slot.is_some() {
        return false;
    }
    *slot = Some(clean);
    true
}

fn open_hikvision_client(
    camera: &CameraEntry,
    route: &crate::isapi::Route,
) -> Option<(::isapi::blocking::Client, Option<DeviceInfo>, Option<u16>)> {
    let discovered = camera.info.ports.https.filter(|port| *port != 0);
    let (https_port, allow_fallback) = match camera.configuration.http_port {
        Some(443) => (Some(443), false),
        None | Some(80) => (Some(discovered.unwrap_or(443)), true),
        Some(_) => (discovered, true),
    };
    if let Some(port) = https_port {
        let origin = format!("https://{}", SocketAddr::new(camera.configuration.ip, port));
        if let Ok(mut client) = ::isapi::blocking::Client::builder(
            &origin,
            ::isapi::Credentials::new(
                camera.configuration.username.clone(),
                camera.configuration.password.clone(),
            ),
        )
        .allow_self_signed_tls(true)
        .build()
        {
            let deadline = Instant::now() + HTTPS_PROBE_TIMEOUT;
            match DeviceInfo::query().and_then(|query| client.query_until(&query, deadline)) {
                Ok(info) => return Some((client, Some(info), Some(port))),
                Err(error) if error.is_transport() && allow_fallback => {}
                Err(error) if error.is_authentication() || error.is_not_activated() => return None,
                Err(_) if !allow_fallback => return None,
                Err(_) => {}
            }
        }
    }
    let client = hikvision_client(camera, route)
        .inspect_err(|error| {
            tracing::debug!(ip = %camera.configuration.ip, %error, "ISAPI capability client is unavailable");
        })
        .ok()?;
    Some((client, None, None))
}

fn associated(audio: &AudioChannel, channel: u32) -> bool {
    if audio.video_inputs().is_empty() {
        audio.id() == channel
    } else {
        audio.video_inputs().contains(&channel)
    }
}

fn probe<Output>(
    client: &mut ::isapi::blocking::Client,
    query: Result<Query<Output>, ::isapi::Error>,
    ip: IpAddr,
    resource: &str,
) -> Option<Output> {
    match query.and_then(|query| client.query(&query)) {
        Ok(value) => Some(value),
        Err(error) if error.is_not_activated() => {
            tracing::warn!(
                %ip,
                resource,
                "ISAPI camera requires device activation before capabilities can be queried"
            );
            None
        }
        Err(error) => {
            tracing::debug!(%ip, %error, resource, "ISAPI capability is not verified");
            None
        }
    }
}

/// Computes `continuous_move`, `presets`, and `stop` capabilities for Tapo 443 and ONVIF PTZ.
pub(in crate::server) fn tapo_ptz_capabilities(camera: &CameraEntry) -> TapoPtzCapabilities {
    match vendor_control(camera) {
        Some(VendorControl::Tapo) => {
            let ptz_supported = camera.info.capabilities.ptz
                || camera
                    .runtime_camera
                    .as_ref()
                    .is_some_and(|runtime| runtime.ptz.is_some());
            TapoPtzCapabilities {
                continuous_move: ptz_supported,
                presets: ptz_supported,
                stop: ptz_supported,
            }
        }
        Some(VendorControl::OnvifPtz(_)) => {
            let continuous = camera
                .runtime_camera
                .as_ref()
                .and_then(|runtime| runtime.ptz.as_ref())
                .is_none_or(|ptz| ptz.continuous_move);
            TapoPtzCapabilities {
                continuous_move: continuous,
                presets: true,
                stop: true,
            }
        }
        _ => TapoPtzCapabilities::default(),
    }
}

pub(in crate::server) fn ptz_capability(camera: &CameraEntry) -> proto::PtzCapability {
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(_)) => {
            let Some(ptz) = camera
                .hikvision
                .as_ref()
                .and_then(|report| report.ptz.as_ref())
            else {
                return proto::PtzCapability::default();
            };
            let continuous = ptz.continuous_pan_tilt() || ptz.continuous_zoom();
            let presets = ptz.max_presets() > 0;
            proto::PtzCapability {
                supported: continuous || presets,
                continuous,
                zoom: ptz.continuous_zoom(),
                presets,
                relative: false,
            }
        }
        Some(VendorControl::Dahua(_)) => {
            let Some(ptz) = camera
                .dahua
                .as_ref()
                .and_then(|report| report.ptz.as_ref())
                .filter(|ptz| ptz.supported)
            else {
                return proto::PtzCapability::default();
            };
            let continuous = ptz.supports_pan_tilt || ptz.supports_zoom;
            let presets = ptz.supports_presets || !ptz.presets.is_empty();
            proto::PtzCapability {
                supported: continuous || presets,
                continuous,
                zoom: ptz.supports_zoom,
                presets,
                relative: false,
            }
        }
        Some(VendorControl::Tapo) | Some(VendorControl::OnvifPtz(_)) => {
            let caps = tapo_ptz_capabilities(camera);
            let zoom = matches!(vendor_control(camera), Some(VendorControl::OnvifPtz(_)))
                && !is_tapo_camera_entry(camera)
                && caps.continuous_move;
            proto::PtzCapability {
                supported: caps.continuous_move || caps.presets,
                continuous: caps.continuous_move,
                zoom,
                presets: caps.presets,
                relative: false,
            }
        }
        Some(VendorControl::Reolink) | None => {
            let supported = camera.info.capabilities.ptz && camera.control.is_some();
            proto::PtzCapability {
                supported,
                continuous: supported,
                zoom: supported,
                presets: supported,
                relative: false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cameras::CameraConfig;
    use crate::server::camera_control::{close_session, handle_ptz, set_motion, status};

    #[test]
    fn two_way_audio_requires_enabled_openable_speaker_on_matching_channel() {
        for (xml, expected) in [
            (
                "<TwoWayAudioChannel><id>1</id><enabled>false</enabled><audioCompressionType>G.711ulaw</audioCompressionType></TwoWayAudioChannel>",
                false,
            ),
            (
                "<TwoWayAudioChannel><id>1</id><enabled>true</enabled><audioCompressionType>G.726</audioCompressionType></TwoWayAudioChannel>",
                false,
            ),
            (
                "<TwoWayAudioChannel><id>2</id><enabled>true</enabled><audioCompressionType>G.711ulaw</audioCompressionType><associateVideoInputs><enabled>true</enabled><videoInputChannelList><videoInputChannelID>1</videoInputChannelID></videoInputChannelList></associateVideoInputs></TwoWayAudioChannel>",
                true,
            ),
            (
                "<TwoWayAudioChannel><id>2</id><enabled>true</enabled><audioCompressionType>G.711ulaw</audioCompressionType></TwoWayAudioChannel>",
                false,
            ),
            (
                "<TwoWayAudioChannel><id>1</id><enabled>true</enabled><audioCompressionType>G.711alaw</audioCompressionType></TwoWayAudioChannel>",
                true,
            ),
        ] {
            let fake = test_hikvision::FakeHikvision::builder().start().unwrap();
            fake.set_resource("/ISAPI/System/TwoWayAudio/channels/1", xml)
                .unwrap();
            let config: CameraConfig = toml::from_str(&format!(
                "ip='127.0.0.1'\nmanufacturer='Annke'\nusername='test'\npassword='test'\nhttp_port={}\n",
                fake.address().port()
            ))
            .unwrap();
            let state = ServerState::empty();
            state.upsert_camera(crate::server::camera_entry(&config, None));
            state.probe_hikvision_capabilities(config.ip);
            assert_eq!(
                state
                    .camera("127.0.0.1")
                    .unwrap()
                    .info
                    .capabilities
                    .two_way_audio,
                expected,
                "{xml}"
            );
        }
    }

    #[test]
    fn not_activated_probe_leaves_capabilities_unverified_without_panicking() {
        let body = concat!(
            r#"<ResponseStatus version="2.0" xmlns="http://www.std-cgi.com/ver20/XMLSchema">"#,
            r#"<requestURL>/ISAPI/System/deviceInfo</requestURL>"#,
            r#"<statusCode>4</statusCode><statusString>Invalid Operation</statusString>"#,
            r#"<subStatusCode>notActivated</subStatusCode></ResponseStatus>"#,
        );
        let fake = test_hikvision::FakeHikvision::builder()
            .digest(false)
            .replies([
                test_hikvision::Reply::http(403, "application/xml", body),
                test_hikvision::Reply::http(403, "application/xml", body),
                test_hikvision::Reply::http(403, "application/xml", body),
                test_hikvision::Reply::http(403, "application/xml", body),
            ])
            .start()
            .unwrap();
        let config: CameraConfig = toml::from_str(&format!(
            "ip='127.0.0.1'\nmanufacturer='Hikvision'\nusername='test'\npassword='test'\nhttp_port={}\n",
            fake.address().port()
        ))
        .unwrap();
        let state = ServerState::empty();
        state.upsert_camera(crate::server::camera_entry(&config, None));
        state.probe_hikvision_capabilities(config.ip);
        let camera = state.camera("127.0.0.1").unwrap();
        assert!(!camera.info.capabilities.ptz);
        assert!(!camera.info.capabilities.two_way_audio);
        assert!(camera.info.model.is_none());
    }

    fn dahua_test_config(port: u16, manufacturer: Option<&str>) -> CameraConfig {
        let mfg_line = manufacturer
            .map(|value| format!("manufacturer='{value}'\n"))
            .unwrap_or_default();
        toml::from_str(&format!(
            "ip='127.0.0.1'\n{mfg_line}username='test'\npassword='test'\nhttp_port={port}\n",
        ))
        .unwrap()
    }

    #[test]
    fn dahua_probe_populates_device_info_and_gates_two_way_audio() {
        let ipc_fake = test_dahua::FakeDahua::builder()
            .profile(test_dahua::DeviceProfile::ipc())
            .credentials("test", "test")
            .start()
            .unwrap();
        let ipc_port = url::Url::parse(&ipc_fake.origin()).unwrap().port().unwrap();
        let state = ServerState::empty();
        let ipc_cfg = dahua_test_config(ipc_port, Some("Dahua"));
        state.upsert_camera(crate::server::camera_entry(&ipc_cfg, None));
        state.probe_dahua_capabilities(ipc_cfg.ip);

        let camera = state.camera("127.0.0.1").unwrap();
        assert_eq!(camera.info.model.as_deref(), Some("IPC-HDW5442T-ASE"));
        assert_eq!(
            camera.info.serial_number.as_deref(),
            Some("8K01A22PAZ00042")
        );
        assert_eq!(
            camera.info.firmware_version.as_deref(),
            Some("2.840.0000000.25.R")
        );
        assert_eq!(camera.info.hardware_id.as_deref(), Some("1.00"));
        assert!(camera.info.capabilities.events);
        assert!(camera.info.capabilities.audio);
        assert!(camera.info.capabilities.two_way_audio);
        assert!(camera.info.capabilities.imaging);
        assert!(!camera.info.capabilities.ptz);

        let no_speaker_fake = test_dahua::FakeDahua::builder()
            .profile(test_dahua::DeviceProfile::ipc_t54ir_ze_s3())
            .credentials("test", "test")
            .start()
            .unwrap();
        let no_speaker_port = url::Url::parse(&no_speaker_fake.origin())
            .unwrap()
            .port()
            .unwrap();
        let state2 = ServerState::empty();
        let cfg2 = dahua_test_config(no_speaker_port, Some("Dahua"));
        state2.upsert_camera(crate::server::camera_entry(&cfg2, None));
        state2.probe_dahua_capabilities(cfg2.ip);

        let camera2 = state2.camera("127.0.0.1").unwrap();
        assert_eq!(camera2.info.model.as_deref(), Some("IPC-T54IR-ZE-S3"));
        assert!(camera2.info.capabilities.audio);
        assert!(!camera2.info.capabilities.two_way_audio);

        // Non-8 kHz talkback-only camera must not advertise two_way_audio when runtime supports 8 kHz only.
        let fake_16k = test_dahua::FakeDahua::builder()
            .profile(test_dahua::DeviceProfile::ipc())
            .credentials("test", "test")
            .endpoint_reply(
                "/cgi-bin/devAudioOutput.cgi",
                test_dahua::Reply::http(
                    200,
                    "text/plain",
                    "collect=1\r\ntable.AudioOutput[0].Support=true\r\ntable.AudioOutput[0].Compression=G.711A\r\ntable.AudioOutput[0].Frequency=16000\r\n",
                ),
            )
            .endpoint_reply(
                "/cgi-bin/configManager.cgi",
                test_dahua::Reply::http(
                    200,
                    "text/plain",
                    "table.Encode[0].MainFormat[0].AudioEnable=true\r\ntable.Encode[0].MainFormat[0].Audio.Compression=G.711A\r\ntable.Encode[0].MainFormat[0].Audio.Frequency=16000\r\n",
                ),
            )
            .start()
            .unwrap();
        let port_16k = url::Url::parse(&fake_16k.origin()).unwrap().port().unwrap();
        let state3 = ServerState::empty();
        let cfg3 = dahua_test_config(port_16k, Some("Dahua"));
        state3.upsert_camera(crate::server::camera_entry(&cfg3, None));
        state3.probe_dahua_capabilities(cfg3.ip);
        assert!(
            !state3
                .camera("127.0.0.1")
                .unwrap()
                .info
                .capabilities
                .two_way_audio
        );
        assert!(!camera2.info.capabilities.ptz);
    }

    #[test]
    fn dahua_ptz_move_presets_stop_and_motion_controls() {
        let fake = test_dahua::FakeDahua::builder()
            .profile(test_dahua::DeviceProfile::ptz())
            .credentials("test", "test")
            .start()
            .unwrap();
        let port = url::Url::parse(&fake.origin()).unwrap().port().unwrap();
        let state = ServerState::empty();
        let cfg = dahua_test_config(port, Some("Dahua"));
        state.upsert_camera(crate::server::camera_entry(&cfg, None));
        state.probe_dahua_capabilities(cfg.ip);

        let cap = ptz_capability(&state.camera("127.0.0.1").unwrap());
        assert!(cap.supported && cap.continuous && cap.zoom && cap.presets);

        let owner_a = crate::server::SessionId::from_u64(10);
        let owner_b = crate::server::SessionId::from_u64(20);
        {
            let mut sessions = state.api_session_owners.lock().unwrap();
            sessions.insert(owner_a, crate::server::tests::local_test_session());
            sessions.insert(owner_b, crate::server::tests::local_test_session());
        }
        let move_ok = handle_ptz(
            &state,
            owner_a,
            proto::PtzCommand {
                source_id: "127.0.0.1".to_owned(),
                action: Some(proto::ptz_command::Action::Continuous(
                    proto::PtzContinuous {
                        pan: 1.0,
                        tilt: 0.5,
                        zoom: 0.0,
                    },
                )),
            },
        );
        assert!(move_ok.is_ok());

        let stolen = handle_ptz(
            &state,
            owner_b,
            proto::PtzCommand {
                source_id: "127.0.0.1".to_owned(),
                action: Some(proto::ptz_command::Action::Continuous(
                    proto::PtzContinuous {
                        pan: -0.5,
                        tilt: 0.0,
                        zoom: 0.0,
                    },
                )),
            },
        )
        .unwrap_err();
        assert_eq!(stolen._http_status, 409);

        let presets = handle_ptz(
            &state,
            owner_b,
            proto::PtzCommand {
                source_id: "127.0.0.1".to_owned(),
                action: Some(proto::ptz_command::Action::ListPresets(
                    proto::PtzPresetList {},
                )),
            },
        )
        .unwrap();
        let crate::server::control_ok::Result::PtzResult(ptz_result) = presets else {
            panic!("expected PtzResult");
        };
        assert_eq!(ptz_result.presets.len(), 2);
        assert_eq!(ptz_result.presets[0].name, "Home");

        close_session(&state, owner_a);

        handle_ptz(
            &state,
            owner_b,
            proto::PtzCommand {
                source_id: "127.0.0.1".to_owned(),
                action: Some(proto::ptz_command::Action::GotoPreset(
                    proto::PtzPresetGoto { preset_id: 2 },
                )),
            },
        )
        .unwrap();

        let cmds = fake.ptz_commands();
        assert_eq!(cmds[0].action, "start");
        assert_eq!(cmds[0].code, "RightUp");
        assert_eq!(cmds[0].arg1, 4);
        assert_eq!(cmds[0].arg2, 8);
        assert_eq!(cmds[1].action, "stop");
        assert_eq!(cmds[1].code, "RightUp");
        assert_eq!(cmds[2].action, "start");
        assert_eq!(cmds[2].code, "GotoPreset");
        assert_eq!(cmds[2].arg2, 2);

        let initial_motion = status(&state.camera("127.0.0.1").unwrap(), &[]);
        assert!(initial_motion.controllable);
        assert_eq!(initial_motion.enabled, Some(true));
        let toggled = set_motion(&state, "127.0.0.1", false, None).unwrap();
        assert_eq!(toggled.enabled, Some(false));

        let non_ptz_fake = test_dahua::FakeDahua::builder()
            .profile(test_dahua::DeviceProfile::ipc())
            .credentials("test", "test")
            .start()
            .unwrap();
        let non_ptz_port = url::Url::parse(&non_ptz_fake.origin())
            .unwrap()
            .port()
            .unwrap();
        let state_no_ptz = ServerState::empty();
        state_no_ptz
            .api_session_owners
            .lock()
            .unwrap()
            .insert(owner_a, crate::server::tests::local_test_session());
        let cfg_no_ptz = dahua_test_config(non_ptz_port, Some("Dahua"));
        state_no_ptz.upsert_camera(crate::server::camera_entry(&cfg_no_ptz, None));
        state_no_ptz.probe_dahua_capabilities(cfg_no_ptz.ip);
        let unsupported = handle_ptz(
            &state_no_ptz,
            owner_a,
            proto::PtzCommand {
                source_id: "127.0.0.1".to_owned(),
                action: Some(proto::ptz_command::Action::Continuous(
                    proto::PtzContinuous {
                        pan: 0.5,
                        tilt: 0.0,
                        zoom: 0.0,
                    },
                )),
            },
        )
        .unwrap_err();
        assert_eq!(unsupported._http_status, 501);
    }

    #[test]
    fn tapo_ptz_capabilities_cover_tapo443_onvif_fallback_and_fixed() {
        let tapo_ptz_cfg: CameraConfig = toml::from_str(
            "ip='127.0.0.1'\nmanufacturer='TP-Link'\nmodel='Tapo C225'\nusername='Admin1'\npassword='pw'\n[tapo]\ncloud_email='user@example.invalid'\ncloud_password='secret'\n",
        )
        .unwrap();
        let mut tapo_ptz = crate::server::camera_entry(&tapo_ptz_cfg, None);
        tapo_ptz.info.capabilities.ptz = true;
        assert_eq!(
            tapo_ptz_capabilities(&tapo_ptz),
            TapoPtzCapabilities {
                continuous_move: true,
                presets: true,
                stop: true,
            }
        );

        let mut tapo_fixed = tapo_ptz;
        tapo_fixed.info.capabilities.ptz = false;
        assert_eq!(
            tapo_ptz_capabilities(&tapo_fixed),
            TapoPtzCapabilities {
                continuous_move: false,
                presets: false,
                stop: false,
            }
        );

        let onvif_only_cfg: CameraConfig = toml::from_str(
            "ip='127.0.0.1'\nmanufacturer='TP-Link'\nmodel='Tapo C200'\nusername='Admin1'\npassword='pw'\n",
        )
        .unwrap();
        let runtime = crate::cameras::Camera {
            config: onvif_only_cfg.clone(),
            device: Default::default(),
            reported_manufacturer: None,
            hostname: None,
            mac_address: None,
            ports: Default::default(),
            capabilities: Default::default(),
            event_service: None,
            profiles: Vec::new(),
            is_reolink: false,
            ptz: Some(crate::cameras::PtzInfo {
                continuous_move: true,
                absolute_move: false,
                relative_move: false,
                home_support: false,
                e_flip: false,
                reverse: false,
                presets: Vec::new(),
                preset_tours: false,
                onvif: Some(crate::cameras::OnvifPtzInfo {
                    service_url: "http://127.0.0.1:2020/onvif/ptz_service".to_owned(),
                    profile_token: "profile_1".to_owned(),
                    node_token: Some("node_1".to_owned()),
                }),
            }),
            imaging: None,
        };
        let onvif_entry = crate::server::camera_entry(&onvif_only_cfg, Some(&runtime));
        assert_eq!(
            tapo_ptz_capabilities(&onvif_entry),
            TapoPtzCapabilities {
                continuous_move: true,
                presets: true,
                stop: true,
            }
        );
    }
}
