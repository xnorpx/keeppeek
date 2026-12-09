//! Tapo test facade combining [`FakeTapo`], ONVIF, and Tapo RTSP `stream1`/`2`/`6`/`7` paths.

#[doc(inline)]
pub use test_tapo::{
    AudioCodecFixture, BatchAnomaly, Builder, CONNECTIONS_MAX, CapturedRequest, ChildDevice,
    ControlTransport, DetectionRecord, DeviceKind, DeviceProfile, FakeTapo, HUB_CHILDREN_MAX,
    LegacyHashAlg, LegacyLoginMode, MediaDigestAlg, MultipartBoundaryMode, PtzPreset, REQUESTS_MAX,
    RecordedMutation, Reply, SCRIPT_BYTES_MAX, SdRecording, TALK_BYTES_MAX, TS_PACKET_SIZE,
    TalkUpload, TlsCertInfo, VideoCodecFixture, emit_doorbell_ring, generate_mpeg_ts,
};

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::Context;
use retina::server::RtspServer;

use crate::media::VideoSource;
use crate::onvif::{CameraDescription, OnvifServer, ProfileDescription};

/// Builds a combined Tapo test camera with [`FakeTapo`], optional ONVIF, and optional RTSP streams.
#[derive(Debug, Clone)]
pub struct TapoCameraBuilder {
    fake: test_tapo::Builder,
    bind_ip: Ipv4Addr,
    main_source: Option<PathBuf>,
    sub_source: Option<PathBuf>,
    enable_onvif: bool,
    quirky_tplink_sdp: bool,
    username: String,
    password: String,
}

impl TapoCameraBuilder {
    /// Creates a Tapo facade builder from a [`DeviceProfile`] without RTSP media.
    pub fn new(profile: DeviceProfile) -> Self {
        Self {
            fake: FakeTapo::builder().profile(profile),
            bind_ip: Ipv4Addr::LOCALHOST,
            main_source: None,
            sub_source: None,
            enable_onvif: false,
            quirky_tplink_sdp: false,
            username: "test".to_owned(),
            password: "test".to_owned(),
        }
    }

    /// Creates a Tapo facade builder with RTSP (`stream1`/`2`/`6`/`7`) and ONVIF enabled.
    pub fn with_rtsp(
        profile: DeviceProfile,
        main_source: impl AsRef<Path>,
        sub_source: impl AsRef<Path>,
    ) -> Self {
        Self {
            fake: FakeTapo::builder().profile(profile),
            bind_ip: Ipv4Addr::LOCALHOST,
            main_source: Some(main_source.as_ref().to_path_buf()),
            sub_source: Some(sub_source.as_ref().to_path_buf()),
            enable_onvif: true,
            quirky_tplink_sdp: false,
            username: "test".to_owned(),
            password: "test".to_owned(),
        }
    }

    /// Sets the IPv4 loopback bind address.
    pub const fn bind_ip(mut self, bind_ip: Ipv4Addr) -> Self {
        self.bind_ip = bind_ip;
        self
    }

    /// Sets credentials on the underlying [`FakeTapo`] builder if not already configured.
    pub fn credentials(mut self, username: impl Into<String>, password: impl Into<String>) -> Self {
        let user = username.into();
        let pass = password.into();
        self.username.clone_from(&user);
        self.password.clone_from(&pass);
        self.fake = self.fake.credentials(user, pass);
        self
    }

    /// Replaces the inner [`test_tapo::Builder`] while preserving facade settings.
    pub fn fake_builder(mut self, builder: test_tapo::Builder) -> Self {
        self.fake = builder;
        self
    }

    /// Enables or disables the ONVIF service on this facade.
    pub const fn onvif(mut self, enabled: bool) -> Self {
        self.enable_onvif = enabled;
        self
    }

    /// Emits real-firmware mixed-case `"TP-Link RTSP Server"` SDP with trailing origin `1`.
    pub const fn quirky_tplink_sdp(mut self, enabled: bool) -> Self {
        self.quirky_tplink_sdp = enabled;
        self
    }

    /// Starts the Tapo facade servers.
    ///
    /// # Errors
    /// Returns an error if MP4 sources are invalid or any loopback port fails to bind.
    pub fn start(mut self) -> anyhow::Result<TapoCamera> {
        self.fake = self.fake.bind_ip(self.bind_ip);
        if !self.fake.has_explicit_credentials() {
            self.fake = self.fake.credentials(&self.username, &self.password);
        }
        let fake = self.fake.start()?;
        let profile = fake.profile();
        let rtsp = start_tapo_rtsp(
            self.bind_ip,
            &profile,
            self.main_source.as_deref(),
            self.sub_source.as_deref(),
            self.quirky_tplink_sdp,
        )?;
        let onvif = start_tapo_onvif(
            self.bind_ip,
            self.enable_onvif,
            &profile,
            self.main_source.as_deref(),
            self.sub_source.as_deref(),
            rtsp.as_ref(),
        )?;
        Ok(TapoCamera { fake, rtsp, onvif })
    }
}

fn start_tapo_rtsp(
    bind_ip: Ipv4Addr,
    profile: &DeviceProfile,
    main_source: Option<&Path>,
    sub_source: Option<&Path>,
    quirky_tplink_sdp: bool,
) -> anyhow::Result<Option<RtspServer>> {
    let paths = profile.rtsp_paths();
    if paths.is_empty() {
        return Ok(None);
    }
    let (Some(main), Some(sub)) = (main_source, sub_source) else {
        return Ok(None);
    };
    let entries: Vec<(&str, &Path)> = paths
        .iter()
        .map(|path| {
            let src = if path == "stream2" || path == "stream7" {
                sub
            } else {
                main
            };
            (path.as_str(), src)
        })
        .collect();
    let server = RtspServer::from_named_mp4_streams_with_tplink_sdp(
        SocketAddr::new(IpAddr::V4(bind_ip), 0),
        entries,
        quirky_tplink_sdp,
    )
    .context("unable to start Tapo RTSP streams")?;
    Ok(Some(server))
}

fn start_tapo_onvif(
    bind_ip: Ipv4Addr,
    enable_onvif: bool,
    profile: &DeviceProfile,
    main_source: Option<&Path>,
    sub_source: Option<&Path>,
    rtsp: Option<&RtspServer>,
) -> anyhow::Result<Option<OnvifServer>> {
    if !enable_onvif {
        return Ok(None);
    }
    let (Some(main_path), Some(sub_path), Some(rtsp_server)) = (main_source, sub_source, rtsp)
    else {
        return Ok(None);
    };
    let main = VideoSource::from_mp4(main_path)?;
    let sub = VideoSource::from_mp4(sub_path)?;
    let main_url = rtsp_server
        .stream_url("stream1")
        .map_or_else(|| rtsp_server.url().to_string(), |u| u.to_string());
    let sub_url = rtsp_server
        .stream_url("stream2")
        .map_or_else(|| rtsp_server.url().to_string(), |u| u.to_string());
    let onvif = OnvifServer::start(
        SocketAddr::new(IpAddr::V4(bind_ip), 0),
        CameraDescription {
            manufacturer: profile.manufacturer().to_owned(),
            model: profile.model().to_owned(),
            firmware: profile.firmware().to_owned(),
            serial: profile.device_id().to_owned(),
            main: ProfileDescription::from_source("main", "Main", main, main_url),
            sub: ProfileDescription::from_source("sub", "Sub", sub, sub_url),
        },
    )?;
    Ok(Some(onvif))
}

/// Running Tapo facade combining [`FakeTapo`], ONVIF, and RTSP `stream1`/`2`/`6`/`7` streams.
pub struct TapoCamera {
    fake: FakeTapo,
    rtsp: Option<RtspServer>,
    onvif: Option<OnvifServer>,
}

impl TapoCamera {
    /// Creates a facade builder for a profile without RTSP media.
    pub fn builder(profile: DeviceProfile) -> TapoCameraBuilder {
        TapoCameraBuilder::new(profile)
    }

    /// Creates a facade builder with RTSP streams and ONVIF enabled.
    pub fn with_rtsp(
        profile: DeviceProfile,
        main_source: impl AsRef<Path>,
        sub_source: impl AsRef<Path>,
    ) -> TapoCameraBuilder {
        TapoCameraBuilder::with_rtsp(profile, main_source, sub_source)
    }

    /// Returns the underlying [`FakeTapo`] protocol server.
    pub const fn fake(&self) -> &FakeTapo {
        &self.fake
    }

    /// Returns the ONVIF service port, if enabled.
    pub fn onvif_port(&self) -> Option<u16> {
        self.onvif.as_ref().map(|s| s.address().port())
    }

    /// Returns the RTSP URL for a configured path (`stream1`, `stream2`, `stream6`, `stream7`).
    pub fn rtsp_url(&self, path: &str) -> Option<String> {
        self.rtsp
            .as_ref()
            .and_then(|s| s.stream_url(path))
            .map(|u| u.to_string())
    }
}
