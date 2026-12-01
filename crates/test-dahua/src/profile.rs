use std::collections::BTreeMap;

/// Maximum channel count supported by the fake NVR profile.
pub const NVR_CHANNELS_MAX: u32 = 64;

/// A synthetic PTZ preset exposed by `/cgi-bin/ptz.cgi?action=getPresets`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PtzPreset {
    /// One-based preset index.
    pub index: u32,
    /// Human-readable preset label.
    pub name: String,
}

/// Hardware identity and capability profile for [`crate::FakeDahua`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceProfile {
    kind: ProfileKind,
    manufacturer: String,
    model: String,
    firmware: String,
    serial: String,
    hardware_version: String,
    processor: String,
    update_serial: String,
    channels: u32,
    main_codec: String,
    main_width: u32,
    main_height: u32,
    main_fps: u32,
    main_bitrate: u32,
    sub_codec: String,
    sub_width: u32,
    sub_height: u32,
    sub_fps: u32,
    sub_bitrate: u32,
    audio_input: bool,
    audio_output: bool,
    ptz: bool,
    vto: bool,
    presets: Vec<PtzPreset>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileKind {
    IpcT54irZeS3,
    Ipc,
    Ptz,
    Nvr,
    Vto,
}

impl DeviceProfile {
    /// EmpireTech IPC-T54IR-ZE-S3 profile matching observed physical hardware.
    pub fn ipc_t54ir_ze_s3() -> Self {
        Self {
            kind: ProfileKind::IpcT54irZeS3,
            manufacturer: "General".to_owned(),
            model: "IPC-T54IR-ZE-S3".to_owned(),
            firmware: "3.142.15OG001.0.R".to_owned(),
            serial: "9J08E34PAZ00001".to_owned(),
            hardware_version: "1.00".to_owned(),
            processor: "S3LM".to_owned(),
            update_serial: "IPC-HX5XXX-Taurus_MultiLang_NP_Stream3".to_owned(),
            channels: 1,
            main_codec: "H.265".to_owned(),
            main_width: 2688,
            main_height: 1520,
            main_fps: 30,
            main_bitrate: 4096,
            sub_codec: "H.265".to_owned(),
            sub_width: 704,
            sub_height: 480,
            sub_fps: 30,
            sub_bitrate: 512,
            audio_input: true,
            audio_output: false,
            ptz: false,
            vto: false,
            presets: Vec::new(),
        }
    }

    /// Standard Dahua H.264/H.265 IPC profile with microphone and speaker support.
    pub fn ipc() -> Self {
        Self {
            kind: ProfileKind::Ipc,
            manufacturer: "Dahua".to_owned(),
            model: "IPC-HDW5442T-ASE".to_owned(),
            firmware: "2.840.0000000.25.R".to_owned(),
            serial: "8K01A22PAZ00042".to_owned(),
            hardware_version: "1.00".to_owned(),
            processor: "S5L".to_owned(),
            update_serial: "IPC-HX5XXX-Volt_MultiLang_NP_Stream3".to_owned(),
            channels: 1,
            main_codec: "H.264".to_owned(),
            main_width: 2688,
            main_height: 1520,
            main_fps: 30,
            main_bitrate: 4096,
            sub_codec: "H.265".to_owned(),
            sub_width: 704,
            sub_height: 480,
            sub_fps: 15,
            sub_bitrate: 512,
            audio_input: true,
            audio_output: true,
            ptz: false,
            vto: false,
            presets: Vec::new(),
        }
    }

    /// Dahua PTZ dome profile with continuous move/zoom and preset support.
    pub fn ptz() -> Self {
        Self {
            kind: ProfileKind::Ptz,
            manufacturer: "Dahua".to_owned(),
            model: "SD49225XA-HNR".to_owned(),
            firmware: "2.812.0000000.10.R".to_owned(),
            serial: "7L04B19PAZ00099".to_owned(),
            hardware_version: "1.00".to_owned(),
            processor: "HI3516DV300".to_owned(),
            update_serial: "SD-Zi-Themis_MultiLang_PN_Stream3".to_owned(),
            channels: 1,
            main_codec: "H.264".to_owned(),
            main_width: 1920,
            main_height: 1080,
            main_fps: 30,
            main_bitrate: 4096,
            sub_codec: "H.264".to_owned(),
            sub_width: 704,
            sub_height: 480,
            sub_fps: 15,
            sub_bitrate: 512,
            audio_input: true,
            audio_output: false,
            ptz: true,
            vto: false,
            presets: vec![
                PtzPreset {
                    index: 1,
                    name: "Home".to_owned(),
                },
                PtzPreset {
                    index: 2,
                    name: "Driveway".to_owned(),
                },
            ],
        }
    }

    /// Multi-channel Dahua NVR profile (`channels` clamped to `2..=64` on start).
    ///
    /// # Panics
    /// Panics if `channels < 2` or `channels > 64`.
    pub fn nvr(channels: u32) -> Self {
        assert!(
            (2..=NVR_CHANNELS_MAX).contains(&channels),
            "NVR channel count must be in 2..={NVR_CHANNELS_MAX}, got {channels}"
        );
        Self {
            kind: ProfileKind::Nvr,
            manufacturer: "Dahua".to_owned(),
            model: "NVR4208-8P-4KS2".to_owned(),
            firmware: "4.002.0000000.6.R".to_owned(),
            serial: "6M09C11PAZ00008".to_owned(),
            hardware_version: "2.00".to_owned(),
            processor: "NT98323".to_owned(),
            update_serial: "NVR4XXX-4KS2_MultiLang_V4.002".to_owned(),
            channels,
            main_codec: "H.265".to_owned(),
            main_width: 1920,
            main_height: 1080,
            main_fps: 30,
            main_bitrate: 2048,
            sub_codec: "H.264".to_owned(),
            sub_width: 704,
            sub_height: 480,
            sub_fps: 15,
            sub_bitrate: 384,
            audio_input: false,
            audio_output: false,
            ptz: false,
            vto: false,
            presets: Vec::new(),
        }
    }

    /// Dahua VTO door-station intercom profile with talkback and door unlock.
    pub fn vto() -> Self {
        Self {
            kind: ProfileKind::Vto,
            manufacturer: "Dahua".to_owned(),
            model: "VTO2202F-P".to_owned(),
            firmware: "4.510.0000000.0.R".to_owned(),
            serial: "5V02D77PAZ00022".to_owned(),
            hardware_version: "1.00".to_owned(),
            processor: "MSC316DM".to_owned(),
            update_serial: "VTO2202F_MultiLang_SIP_P".to_owned(),
            channels: 1,
            main_codec: "H.264".to_owned(),
            main_width: 1920,
            main_height: 1080,
            main_fps: 25,
            main_bitrate: 2048,
            sub_codec: "H.264".to_owned(),
            sub_width: 704,
            sub_height: 576,
            sub_fps: 25,
            sub_bitrate: 512,
            audio_input: true,
            audio_output: true,
            ptz: false,
            vto: true,
            presets: Vec::new(),
        }
    }

    /// Returns the advertised ONVIF and hardware manufacturer string.
    pub fn manufacturer(&self) -> &str {
        &self.manufacturer
    }

    /// Returns the advertised model name.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Returns the firmware version string.
    pub fn firmware(&self) -> &str {
        &self.firmware
    }

    /// Returns the serial number string.
    pub fn serial(&self) -> &str {
        &self.serial
    }

    /// Returns the number of logical channels exposed by this profile.
    pub const fn channels(&self) -> u32 {
        self.channels
    }

    /// Reports whether PTZ CGI commands are enabled on this profile.
    pub const fn ptz_supported(&self) -> bool {
        self.ptz
    }

    /// Reports whether two-way audio output is enabled on this profile.
    pub const fn audio_output_supported(&self) -> bool {
        self.audio_output
    }

    /// Reports whether VTO access-control commands are enabled on this profile.
    pub const fn vto_supported(&self) -> bool {
        self.vto
    }

    pub(crate) const fn kind(&self) -> ProfileKind {
        self.kind
    }

    pub(crate) const fn presets(&self) -> &[PtzPreset] {
        self.presets.as_slice()
    }

    pub(crate) fn system_info_body(&self) -> String {
        format!(
            "appAutoStart=true\r\ndeviceType={}\r\nhardwareVersion={}\r\nprocessor={}\r\nserialNumber={}\r\nupdateSerial={}\r\n",
            self.model, self.hardware_version, self.processor, self.serial, self.update_serial
        )
    }

    pub(crate) fn software_version_body(&self) -> String {
        format!("version={},build:2024-05-15\r\n", self.firmware)
    }

    pub(crate) fn encode_caps_body(&self, channel_zero: u32) -> String {
        let mut out = format!(
            "caps[{channel_zero}].MainFormat[0].Video.CompressionTypes[0]=H.264\r\n\
             caps[{channel_zero}].MainFormat[0].Video.CompressionTypes[1]=H.265\r\n\
             caps[{channel_zero}].MainFormat[0].Video.ResolutionTypes[0]={}x{}\r\n\
             caps[{channel_zero}].MainFormat[0].Video.ResolutionTypes[1]=1920x1080\r\n\
             caps[{channel_zero}].MainFormat[0].Video.FPSMax={}\r\n\
             caps[{channel_zero}].MainFormat[0].Video.BitRateOptions[0]=32\r\n\
             caps[{channel_zero}].MainFormat[0].Video.BitRateOptions[1]=8192\r\n\
             caps[{channel_zero}].ExtraFormat[0].Video.CompressionTypes[0]=H.264\r\n\
             caps[{channel_zero}].ExtraFormat[0].Video.CompressionTypes[1]=H.265\r\n\
             caps[{channel_zero}].ExtraFormat[0].Video.ResolutionTypes[0]={}x{}\r\n\
             caps[{channel_zero}].ExtraFormat[0].Video.FPSMax={}\r\n",
            self.main_width,
            self.main_height,
            self.main_fps,
            self.sub_width,
            self.sub_height,
            self.sub_fps,
        );
        if self.audio_input {
            out.push_str(&format!(
                "caps[{channel_zero}].MainFormat[0].Audio.CompressionTypes[0]=G.711A\r\n\
                 caps[{channel_zero}].MainFormat[0].Audio.CompressionTypes[1]=G.711Mu\r\n\
                 caps[{channel_zero}].MainFormat[0].Audio.CompressionTypes[2]=AAC\r\n"
            ));
        }
        out
    }

    pub(crate) fn initial_configs(&self) -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for ch in 0..self.channels {
            self.insert_encode_format(
                ch,
                "MainFormat",
                self.main_codec.as_str(),
                (
                    self.main_width,
                    self.main_height,
                    self.main_fps,
                    self.main_bitrate,
                ),
                self.audio_input,
                &mut map,
            );
            self.insert_encode_format(
                ch,
                "ExtraFormat",
                self.sub_codec.as_str(),
                (
                    self.sub_width,
                    self.sub_height,
                    self.sub_fps,
                    self.sub_bitrate,
                ),
                false,
                &mut map,
            );
            insert_motion_and_color(ch, &mut map);
        }
        map.insert(
            "table.Network.eth0.PhysicalAddress".to_owned(),
            "3c:ef:8c:11:22:33".to_owned(),
        );
        map.insert(
            "table.Network.Hostname".to_owned(),
            self.model.clone(),
        );
        map
    }

    fn insert_encode_format(
        &self,
        ch: u32,
        slot: &str,
        codec: &str,
        video: (u32, u32, u32, u32),
        audio_enable: bool,
        map: &mut BTreeMap<String, String>,
    ) {
        let (width, height, fps, bitrate) = video;
        let prefix = format!("table.Encode[{ch}].{slot}[0]");
        map.extend([
            (format!("{prefix}.Audio.Bitrate"), "64".to_owned()),
            (format!("{prefix}.Audio.Compression"), "G.711A".to_owned()),
            (format!("{prefix}.Audio.Frequency"), "8000".to_owned()),
            (format!("{prefix}.AudioEnable"), audio_enable.to_string()),
            (format!("{prefix}.Video.BitRate"), bitrate.to_string()),
            (format!("{prefix}.Video.BitRateControl"), "CBR".to_owned()),
            (format!("{prefix}.Video.Compression"), codec.to_owned()),
            (format!("{prefix}.Video.FPS"), fps.to_string()),
            (format!("{prefix}.Video.GOP"), (fps * 2).to_string()),
            (format!("{prefix}.Video.Height"), height.to_string()),
            (
                format!("{prefix}.Video.Resolution"),
                format!("{width}x{height}"),
            ),
            (format!("{prefix}.Video.Width"), width.to_string()),
            (format!("{prefix}.VideoEnable"), "true".to_owned()),
        ]);
    }
}

fn insert_motion_and_color(ch: u32, map: &mut BTreeMap<String, String>) {
    map.extend([
        (
            format!("table.MotionDetect[{ch}].Enable"),
            "true".to_owned(),
        ),
        (
            format!("table.MotionDetect[{ch}].DetectVersion"),
            "V3.0".to_owned(),
        ),
        (
            format!("table.MotionDetect[{ch}].MotionDetectWindow[0].Name"),
            "Region1".to_owned(),
        ),
        (
            format!("table.MotionDetect[{ch}].MotionDetectWindow[0].Sensitive"),
            "60".to_owned(),
        ),
        (
            format!("table.MotionDetect[{ch}].MotionDetectWindow[0].Threshold"),
            "10".to_owned(),
        ),
        (
            format!("table.VideoColor[{ch}][0].Brightness"),
            "50".to_owned(),
        ),
        (
            format!("table.VideoColor[{ch}][0].Contrast"),
            "50".to_owned(),
        ),
        (format!("table.VideoColor[{ch}][0].Hue"), "50".to_owned()),
        (
            format!("table.VideoColor[{ch}][0].Saturation"),
            "50".to_owned(),
        ),
    ]);
}
