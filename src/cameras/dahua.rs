//! Dahua and EmpireTech camera discovery matching and read-only CGI enrichment.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::AtomicBool;

use ::dahua::blocking::Client;
use ::dahua::record::{
    AudioOutputCaps, ChannelEncodeCaps, ChannelEncodeConfig, ChannelVideoColor, EncodeCaps,
    EncodeConfig, PtzCapabilities, StreamFormat, SystemInfo, VideoColorConfig,
};
use ::dahua::{Channel, Credentials, parse_rtsp_channel};

use super::{
    AudioConfig, AudioEncoding, Camera, CameraBackend, CameraBrand, CameraConfig, DiscoveredCamera,
    ImagingSettings, MediaProfile, ProfileStream, PtzInfo, PtzPreset, VideoConfig, VideoEncoding,
    profile_stream, record_endpoint_port,
};

/// Dahua HTTP CGI brand matcher.
pub struct Dahua;

impl CameraBrand for Dahua {
    fn name(&self) -> &'static str {
        "dahua"
    }

    fn claims_device(&self, name: &str, hardware: &str) -> bool {
        is_dahua_identity(name) || is_dahua_identity(hardware)
    }

    fn discover_extra(
        &self,
        _already_claimed: &[IpAddr],
        _networks: &[super::network::LocalNetwork],
        _cancelled: &AtomicBool,
    ) -> anyhow::Result<Vec<DiscoveredCamera>> {
        Ok(Vec::new())
    }
}

/// Reports whether a manufacturer or model string identifies a Dahua or EmpireTech device.
pub fn is_dahua_identity(value: &str) -> bool {
    let lower = value.trim().to_ascii_lowercase();
    !lower.is_empty()
        && (lower.contains("dahua") || lower.contains("empiretech") || lower.contains("ipc-t54ir"))
}

pub(crate) fn is_explicit_dahua_config(config: &CameraConfig) -> bool {
    if config.backend == CameraBackend::ReoProto || config.username.is_empty() {
        return false;
    }
    if config
        .manufacturer_override()
        .is_some_and(is_dahua_identity)
    {
        return true;
    }
    [
        config.main_rtsp_url.as_deref(),
        config.sub_rtsp_url.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|uri| parse_rtsp_channel(uri).is_some())
}

pub(crate) fn should_enrich(camera: &Camera) -> bool {
    if camera.is_reolink
        || camera.config.backend == CameraBackend::ReoProto
        || camera.config.username.is_empty()
    {
        return false;
    }
    if camera
        .config
        .manufacturer_override()
        .is_some_and(is_dahua_identity)
    {
        return true;
    }
    let name = camera.device.manufacturer.as_deref().unwrap_or("");
    let hardware = camera.device.model.as_deref().unwrap_or("");
    if Dahua.claims_device(name, hardware) {
        return true;
    }
    camera
        .config
        .main_rtsp_url
        .as_deref()
        .into_iter()
        .chain(camera.config.sub_rtsp_url.as_deref())
        .chain(
            camera
                .profiles
                .iter()
                .filter_map(|profile| profile.stream_uri.as_deref()),
        )
        .any(|uri| parse_rtsp_channel(uri).is_some())
}

/// Enriches a camera in memory using read-only Dahua HTTP CGI queries.
///
/// Query failures are non-fatal and preserve existing ONVIF metadata and manual URLs.
pub fn enrich_camera(camera: &mut Camera) {
    let _ = enrich_camera_checked(camera);
}

pub(crate) fn enrich_camera_checked(camera: &mut Camera) -> bool {
    if camera.is_reolink
        || camera.config.backend == CameraBackend::ReoProto
        || camera.config.username.is_empty()
    {
        return false;
    }
    let Some(channel) = resolve_channel(camera) else {
        return false;
    };
    let port = camera.config.http_port.or(camera.ports.http).unwrap_or(80);
    let origin = format!("http://{}", SocketAddr::new(camera.config.ip, port));
    let creds = Credentials::new(
        camera.config.username.clone(),
        camera.config.password.clone(),
    );
    let Ok(mut client) = Client::new(&origin, creds) else {
        return false;
    };
    let probe = query_probe(&mut client, camera.config.ip, channel);
    if !probe.any_ok() {
        return false;
    }
    apply_probe(camera, channel, port, &probe);
    true
}

struct ProbeResult {
    system_info: Option<SystemInfo>,
    encode_config: Option<EncodeConfig>,
    encode_caps: Option<EncodeCaps>,
    audio_output: Option<AudioOutputCaps>,
    video_color: Option<VideoColorConfig>,
    ptz_caps: Option<PtzCapabilities>,
}

impl ProbeResult {
    const fn any_ok(&self) -> bool {
        self.system_info.is_some()
            || self.encode_config.is_some()
            || self.encode_caps.is_some()
            || self.audio_output.is_some()
            || self.video_color.is_some()
            || matches!(&self.ptz_caps, Some(ptz) if ptz.supported)
    }
}

fn query_probe(client: &mut Client, ip: IpAddr, channel: Channel) -> ProbeResult {
    let mut abort_remaining = false;
    let system_info = match client.system_info() {
        Ok(info) => Some(info),
        Err(error) => {
            tracing::debug!(%ip, %error, "Dahua system_info probe failed");
            abort_remaining = error.is_authentication()
                || error.is_rate_limited()
                || error.is_timeout()
                || error.is_transport();
            None
        }
    };
    if abort_remaining {
        return ProbeResult {
            system_info: None,
            encode_config: None,
            encode_caps: None,
            audio_output: None,
            video_color: None,
            ptz_caps: None,
        };
    }
    let encode_config = client.encode_config().ok();
    let encode_caps = client.encode_caps(Some(channel)).ok();
    let audio_output = client.audio_output_caps().ok();
    let video_color = client.video_color_config().ok();
    let ptz_caps = client.ptz_capabilities(channel).ok();
    ProbeResult {
        system_info,
        encode_config,
        encode_caps,
        audio_output,
        video_color,
        ptz_caps,
    }
}

fn apply_probe(camera: &mut Camera, channel: Channel, http_port: u16, probe: &ProbeResult) {
    camera.ports.http.get_or_insert(http_port);
    if let Some(sys) = &probe.system_info {
        merge_device_info(camera, sys);
    }
    let ch_encode = probe
        .encode_config
        .as_ref()
        .and_then(|cfg| cfg.channel(channel));
    let ch_caps = probe
        .encode_caps
        .as_ref()
        .and_then(|caps| caps.channel(channel));
    let synthesize_allowed =
        probe.system_info.is_some() || ch_encode.is_some() || ch_caps.is_some();
    merge_profiles(camera, channel, ch_encode, synthesize_allowed);
    if probe.system_info.is_some() || ch_encode.is_some() {
        camera.capabilities.events = true;
    }
    if has_audio_support(ch_encode, ch_caps, probe.audio_output.as_ref()) {
        camera.capabilities.audio = true;
    }
    if let Some(audio_out) = &probe.audio_output {
        camera.capabilities.two_way_audio =
            crate::dahua::select_talkback_8k(audio_out, probe.encode_config.as_ref(), channel)
                .is_some();
    }
    if let Some(ptz_caps) = &probe.ptz_caps
        && ptz_caps.supported
    {
        camera.capabilities.ptz = true;
        camera.ptz = Some(build_ptz_info(ptz_caps));
    }
    if let Some(color_cfg) = &probe.video_color
        && let Some(ch_color) = color_cfg.channel(channel)
    {
        camera.capabilities.imaging = true;
        merge_imaging_settings(&mut camera.imaging, ch_color);
    }
}

fn resolve_channel(camera: &Camera) -> Option<Channel> {
    let manual = [
        camera.config.main_rtsp_url.as_deref(),
        camera.config.sub_rtsp_url.as_deref(),
    ];
    let mut manual_found: Option<Channel> = None;
    for uri in manual.into_iter().flatten() {
        if let Some(channel) = parse_rtsp_channel(uri) {
            if manual_found.is_some_and(|existing| existing != channel) {
                return None;
            }
            manual_found = Some(channel);
        }
    }
    if manual_found.is_some() {
        return manual_found;
    }
    let profile_urls = camera
        .profiles
        .iter()
        .filter_map(|profile| profile.stream_uri.as_deref());
    let mut profile_found: Option<Channel> = None;
    for uri in profile_urls {
        if let Some(channel) = parse_rtsp_channel(uri) {
            if profile_found.is_some_and(|existing| existing != channel) {
                return None;
            }
            profile_found = Some(channel);
        }
    }
    Some(profile_found.unwrap_or_else(|| Channel::new(1).expect("channel 1 is nonzero")))
}

fn merge_device_info(camera: &mut Camera, sys: &SystemInfo) {
    if is_missing_or_generic(camera.device.manufacturer.as_deref())
        && let Some(manufacturer) = &sys.manufacturer
    {
        camera.device.manufacturer = Some(manufacturer.clone());
    }
    if is_missing_or_empty(camera.device.model.as_deref()) {
        camera.device.model.clone_from(&sys.device_type);
    }
    if is_missing_or_empty(camera.device.firmware_version.as_deref()) {
        camera
            .device
            .firmware_version
            .clone_from(&sys.software_version);
    }
    if is_missing_or_empty(camera.device.serial_number.as_deref()) {
        camera.device.serial_number.clone_from(&sys.serial_number);
    }
    if is_missing_or_empty(camera.device.hardware_id.as_deref()) {
        camera.device.hardware_id.clone_from(&sys.hardware_version);
    }
}

fn is_missing_or_empty(value: Option<&str>) -> bool {
    value.is_none_or(|text| text.trim().is_empty())
}

fn is_missing_or_generic(value: Option<&str>) -> bool {
    value.is_none_or(|text| {
        let trimmed = text.trim();
        trimmed.is_empty() || trimmed.eq_ignore_ascii_case("general")
    })
}

fn has_audio_support(
    ch_encode: Option<&ChannelEncodeConfig>,
    ch_caps: Option<&ChannelEncodeCaps>,
    audio_out: Option<&AudioOutputCaps>,
) -> bool {
    let encode_audio = ch_encode.is_some_and(|cfg| {
        cfg.main_formats
            .values()
            .chain(cfg.extra_formats.values())
            .any(|stream| {
                stream.audio.enabled == Some(true)
                    || (stream.audio.enabled != Some(false) && stream.audio.compression.is_some())
            })
    });
    let caps_audio = ch_caps.is_some_and(|caps| !caps.audio_compressions.is_empty());
    let output_audio = audio_out.is_some_and(|caps| caps.supported);
    encode_audio || caps_audio || output_audio
}

struct ProfileSlot<'a> {
    kind: ProfileStream,
    default_name: &'static str,
    subtype: u32,
    manual_url: Option<String>,
    format: Option<&'a StreamFormat>,
    channel: Channel,
    rtsp_port: u16,
    synthesize_allowed: bool,
}

fn rtsp_url_port(uri: &str) -> Option<u16> {
    let parsed = url::Url::parse(uri.trim()).ok()?;
    match parsed.scheme() {
        "rtsp" => Some(parsed.port().unwrap_or(554)),
        "rtsps" => Some(parsed.port().unwrap_or(322)),
        _ => None,
    }
}

fn merge_profiles(
    camera: &mut Camera,
    channel: Channel,
    ch_encode: Option<&ChannelEncodeConfig>,
    synthesize_allowed: bool,
) {
    // Manual RTSP URLs take precedence over inferred ONVIF ports when selecting a fallback port.
    let manual_port = camera
        .config
        .main_rtsp_url
        .as_deref()
        .and_then(rtsp_url_port)
        .or_else(|| {
            camera
                .config
                .sub_rtsp_url
                .as_deref()
                .and_then(rtsp_url_port)
        });
    if let Some(port) = manual_port {
        camera.ports.rtsp = Some(port);
    }
    let rtsp_port = manual_port.or(camera.ports.rtsp).unwrap_or(554);
    let slots = [
        ProfileSlot {
            kind: ProfileStream::Main,
            default_name: "mainStream",
            subtype: 0,
            manual_url: camera.config.main_rtsp_url.clone(),
            format: ch_encode.and_then(ChannelEncodeConfig::main),
            channel,
            rtsp_port,
            synthesize_allowed,
        },
        ProfileSlot {
            kind: ProfileStream::Sub,
            default_name: "subStream",
            subtype: 1,
            manual_url: camera.config.sub_rtsp_url.clone(),
            format: ch_encode.and_then(ChannelEncodeConfig::sub),
            channel,
            rtsp_port,
            synthesize_allowed,
        },
    ];
    for slot in slots {
        merge_single_profile(camera, &slot);
    }
}

fn merge_single_profile(camera: &mut Camera, slot: &ProfileSlot<'_>) {
    let manual_non_empty = slot
        .manual_url
        .as_deref()
        .map(str::trim)
        .filter(|uri| !uri.is_empty())
        .map(str::to_owned);
    let fallback_uri = (manual_non_empty.is_none()
        && slot.synthesize_allowed
        && (slot.subtype == 0 || slot.format.is_some()))
    .then(|| synthesized_rtsp_uri(camera.config.ip, slot.rtsp_port, slot.channel, slot.subtype));

    if let Some(idx) = find_profile_index(&camera.profiles, slot.kind) {
        let profile = &mut camera.profiles[idx];
        if let Some(manual) = manual_non_empty {
            profile.stream_uri = Some(manual);
        } else if is_missing_or_empty(profile.stream_uri.as_deref())
            && let Some(uri) = fallback_uri
        {
            profile.stream_uri = Some(uri);
        }
        if let Some(fmt) = slot.format {
            apply_stream_format(profile, fmt);
        }
        if let Some(uri) = &profile.stream_uri {
            record_endpoint_port(&mut camera.ports, uri);
        }
        return;
    }
    if manual_non_empty.is_none() && fallback_uri.is_none() && slot.format.is_none() {
        return;
    }
    let stream_uri = manual_non_empty.or(fallback_uri);
    if let Some(uri) = &stream_uri {
        record_endpoint_port(&mut camera.ports, uri);
    }
    let mut profile = MediaProfile {
        token: slot.default_name.to_owned(),
        name: slot.default_name.to_owned(),
        stream_uri,
        snapshot_uri: None,
        video: None,
        audio: None,
    };
    if let Some(fmt) = slot.format {
        apply_stream_format(&mut profile, fmt);
    }
    camera.profiles.push(profile);
}

fn find_profile_index(profiles: &[MediaProfile], kind: ProfileStream) -> Option<usize> {
    profiles
        .iter()
        .position(|profile| profile_stream(profile) == Some(kind))
        .or_else(|| match kind {
            ProfileStream::Main => (!profiles.is_empty()).then_some(0),
            ProfileStream::Sub => (profiles.len() > 1).then_some(1),
        })
}

fn synthesized_rtsp_uri(ip: IpAddr, rtsp_port: u16, channel: Channel, subtype: u32) -> String {
    let host = match ip {
        IpAddr::V4(v4) => v4.to_string(),
        IpAddr::V6(v6) => format!("[{v6}]"),
    };
    let path = format!(
        "/cam/realmonitor?channel={}&subtype={subtype}",
        channel.one_based()
    );
    if rtsp_port == 554 {
        format!("rtsp://{host}{path}")
    } else {
        format!("rtsp://{host}:{rtsp_port}{path}")
    }
}

fn apply_stream_format(profile: &mut MediaProfile, format: &StreamFormat) {
    if let Some(video) = build_video_config(&format.video) {
        if let Some(existing) = &mut profile.video {
            if matches!(existing.encoding, VideoEncoding::Unknown(_)) {
                existing.encoding = video.encoding;
            }
            if existing.width == 0 {
                existing.width = video.width;
            }
            if existing.height == 0 {
                existing.height = video.height;
            }
            if existing.framerate <= 0.0 {
                existing.framerate = video.framerate;
            }
            if existing.bitrate_kbps.is_none() {
                existing.bitrate_kbps = video.bitrate_kbps;
            }
            if existing.gov_length.is_none() {
                existing.gov_length = video.gov_length;
            }
        } else {
            profile.video = Some(video);
        }
    }
    if profile.audio.is_none()
        && let Some(audio) = build_audio_config(&format.audio)
    {
        profile.audio = Some(audio);
    }
}

fn build_video_config(video: &::dahua::record::VideoFormat) -> Option<VideoConfig> {
    if video.enabled == Some(false) {
        return None;
    }
    if video.compression.is_none() && video.width.is_none() && video.height.is_none() {
        return None;
    }
    let encoding = video
        .compression
        .as_deref()
        .map_or_else(|| VideoEncoding::Unknown(String::new()), map_video_encoding);
    Some(VideoConfig {
        encoding,
        width: video.width.unwrap_or(0),
        height: video.height.unwrap_or(0),
        framerate: video.fps.map_or(0.0, f64::from),
        bitrate_kbps: video.bitrate_kbps,
        quality: None,
        gov_length: video.gop,
        h264_profile: None,
    })
}

fn map_video_encoding(raw: &str) -> VideoEncoding {
    match raw.trim().to_ascii_lowercase().as_str() {
        "h.264" | "h264" => VideoEncoding::H264,
        "h.265" | "h265" | "hevc" => VideoEncoding::H265,
        "mjpeg" | "jpeg" => VideoEncoding::JPEG,
        "mpeg4" => VideoEncoding::MPEG4,
        other => VideoEncoding::Unknown(other.to_owned()),
    }
}

fn build_audio_config(audio: &::dahua::record::AudioStreamFormat) -> Option<AudioConfig> {
    if audio.enabled == Some(false) {
        return None;
    }
    let compression = audio.compression.as_deref()?;
    Some(AudioConfig {
        encoding: map_audio_encoding(compression),
        sample_rate: audio.sample_rate_hz,
        bitrate_kbps: audio.bitrate_kbps,
    })
}

fn map_audio_encoding(raw: &str) -> AudioEncoding {
    match raw.trim().to_ascii_lowercase().as_str() {
        "g.711a" | "g.711mu" | "g.711u" | "g711a" | "g711mu" | "g711u" | "pcma" | "pcmu"
        | "g.711" | "g711" => AudioEncoding::G711,
        "g.726" | "g726" => AudioEncoding::G726,
        "aac" => AudioEncoding::AAC,
        other => AudioEncoding::Unknown(other.to_owned()),
    }
}

fn build_ptz_info(ptz_caps: &PtzCapabilities) -> PtzInfo {
    let presets = ptz_caps
        .presets
        .iter()
        .map(|preset| PtzPreset {
            token: preset.index.to_string(),
            name: (!preset.name.is_empty()).then(|| preset.name.clone()),
        })
        .collect();
    PtzInfo {
        continuous_move: ptz_caps.supports_pan_tilt || ptz_caps.supports_zoom,
        absolute_move: false,
        relative_move: false,
        home_support: false,
        e_flip: false,
        reverse: false,
        presets,
        preset_tours: false,
        onvif: None,
    }
}

fn merge_imaging_settings(slot: &mut Option<ImagingSettings>, ch_color: &ChannelVideoColor) {
    let target = slot.get_or_insert(ImagingSettings {
        brightness: None,
        contrast: None,
        saturation: None,
        sharpness: None,
        ir_cut_filter: None,
        backlight_compensation: None,
        wide_dynamic_range: None,
        image_stabilization: None,
    });
    if target.brightness.is_none() {
        target.brightness = ch_color.brightness.map(f64::from);
    }
    if target.contrast.is_none() {
        target.contrast = ch_color.contrast.map(f64::from);
    }
    if target.saturation.is_none() {
        target.saturation = ch_color.saturation.map(f64::from);
    }
}
