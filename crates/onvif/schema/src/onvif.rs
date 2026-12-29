//! Core ONVIF XSD types (`http://www.onvif.org/ver10/schema`).

use crate::{
    xml::{Node, XmlWriter, format_xsd_bool},
    xsd::{DateTime as XsdDateTime, Duration},
};

pub const TT_NS: &str = "http://www.onvif.org/ver10/schema";

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct ReferenceToken(pub String);

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Name(pub String);

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct HwAddress(pub String);

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Ipv4Address(pub String);

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Ipv6Address(pub String);

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Osdreference(pub String);

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct OnvifVersion {
    pub major: i32,
    pub minor: i32,
}

impl OnvifVersion {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            major: node.child_parse_or_default("Major")?,
            minor: node.child_parse_or_default("Minor")?,
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct IntRange {
    pub min: i32,
    pub max: i32,
}

impl IntRange {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            min: node.child_parse_or_default("Min")?,
            max: node.child_parse_or_default("Max")?,
        })
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Vector2D {
    pub x: f64,
    pub y: f64,
    pub space: Option<String>,
}

impl Vector2D {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            x: node.attr_parse("x")?.unwrap_or(0.0),
            y: node.attr_parse("y")?.unwrap_or(0.0),
            space: node.attr("space").map(str::to_owned),
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        let x = self.x.to_string();
        let y = self.y.to_string();
        match &self.space {
            Some(space) => w.empty(tag, &[("x", &x), ("y", &y), ("space", space)]),
            None => w.empty(tag, &[("x", &x), ("y", &y)]),
        }
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Vector1D {
    pub x: f64,
    pub space: Option<String>,
}

impl Vector1D {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            x: node.attr_parse("x")?.unwrap_or(0.0),
            space: node.attr("space").map(str::to_owned),
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        let x = self.x.to_string();
        match &self.space {
            Some(space) => w.empty(tag, &[("x", &x), ("space", space)]),
            None => w.empty(tag, &[("x", &x)]),
        }
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Vector {
    pub x: Option<f64>,
    pub y: Option<f64>,
}

impl Vector {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            x: node.attr_parse("x")?,
            y: node.attr_parse("y")?,
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        let x = self.x.map(|v| v.to_string());
        let y = self.y.map(|v| v.to_string());
        let mut attrs = Vec::with_capacity(2);
        if let Some(ref xv) = x {
            attrs.push(("x", xv.as_str()));
        }
        if let Some(ref yv) = y {
            attrs.push(("y", yv.as_str()));
        }
        w.empty(tag, &attrs)
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Ptzvector {
    pub pan_tilt: Option<Vector2D>,
    pub zoom: Option<Vector1D>,
}

impl Ptzvector {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            pan_tilt: node.child("PanTilt").map(Vector2D::from_node).transpose()?,
            zoom: node.child("Zoom").map(Vector1D::from_node).transpose()?,
        })
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Ptzspeed {
    pub pan_tilt: Option<Vector2D>,
    pub zoom: Option<Vector1D>,
}

impl Ptzspeed {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            pan_tilt: node.child("PanTilt").map(Vector2D::from_node).transpose()?,
            zoom: node.child("Zoom").map(Vector1D::from_node).transpose()?,
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[])?;
        if let Some(ref pt) = self.pan_tilt {
            pt.write_elem(w, "tt:PanTilt")?;
        }
        if let Some(ref z) = self.zoom {
            z.write_elem(w, "tt:Zoom")?;
        }
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub enum MoveStatus {
    Idle,
    Moving,
    #[default]
    Unknown,
    __Unknown__(String),
}

impl MoveStatus {
    pub(crate) fn from_wire(s: &str) -> Self {
        match s {
            "IDLE" => Self::Idle,
            "MOVING" => Self::Moving,
            "UNKNOWN" => Self::Unknown,
            other => Self::__Unknown__(other.to_owned()),
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct PtzmoveStatus {
    pub pan_tilt: Option<MoveStatus>,
    pub zoom: Option<MoveStatus>,
}

impl PtzmoveStatus {
    pub(crate) fn from_node(node: &Node) -> Self {
        Self {
            pan_tilt: node.child_text("PanTilt").map(MoveStatus::from_wire),
            zoom: node.child_text("Zoom").map(MoveStatus::from_wire),
        }
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Ptzstatus {
    pub position: Option<Ptzvector>,
    pub move_status: Option<PtzmoveStatus>,
    pub error: Option<String>,
    pub utc_time: XsdDateTime,
}

impl Ptzstatus {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            position: node
                .child("Position")
                .map(Ptzvector::from_node)
                .transpose()?,
            move_status: node.child("MoveStatus").map(PtzmoveStatus::from_node),
            error: node.opt_child_string("Error"),
            utc_time: node.child_parse_or_default("UtcTime")?,
        })
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Ptzpreset {
    pub name: Option<Name>,
    pub ptz_position: Option<Ptzvector>,
    pub token: Option<ReferenceToken>,
}

impl Ptzpreset {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            name: node.opt_child_string("Name").map(Name),
            ptz_position: node
                .child("PTZPosition")
                .map(Ptzvector::from_node)
                .transpose()?,
            token: node.attr("token").map(|t| ReferenceToken(t.to_owned())),
        })
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Ptzconfiguration {
    pub node_token: ReferenceToken,
    pub default_absolute_pant_tilt_position_space: Option<String>,
    pub default_absolute_zoom_position_space: Option<String>,
    pub default_relative_pan_tilt_translation_space: Option<String>,
    pub default_relative_zoom_translation_space: Option<String>,
    pub default_continuous_pan_tilt_velocity_space: Option<String>,
    pub default_continuous_zoom_velocity_space: Option<String>,
    pub default_ptz_speed: Option<Ptzspeed>,
    pub default_ptz_timeout: Option<Duration>,
    pub move_ramp: Option<i32>,
    pub preset_ramp: Option<i32>,
    pub preset_tour_ramp: Option<i32>,
    pub name: Name,
    pub use_count: i32,
    pub token: ReferenceToken,
}

impl Ptzconfiguration {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            node_token: ReferenceToken(node.child_string("NodeToken")),
            default_absolute_pant_tilt_position_space: node
                .opt_child_string("DefaultAbsolutePantTiltPositionSpace"),
            default_absolute_zoom_position_space: node
                .opt_child_string("DefaultAbsoluteZoomPositionSpace"),
            default_relative_pan_tilt_translation_space: node
                .opt_child_string("DefaultRelativePanTiltTranslationSpace"),
            default_relative_zoom_translation_space: node
                .opt_child_string("DefaultRelativeZoomTranslationSpace"),
            default_continuous_pan_tilt_velocity_space: node
                .opt_child_string("DefaultContinuousPanTiltVelocitySpace"),
            default_continuous_zoom_velocity_space: node
                .opt_child_string("DefaultContinuousZoomVelocitySpace"),
            default_ptz_speed: node
                .child("DefaultPTZSpeed")
                .map(Ptzspeed::from_node)
                .transpose()?,
            default_ptz_timeout: node.child_parse("DefaultPTZTimeout")?,
            move_ramp: node.attr_parse("MoveRamp")?,
            preset_ramp: node.attr_parse("PresetRamp")?,
            preset_tour_ramp: node.attr_parse("PresetTourRamp")?,
            name: Name(node.child_string("Name")),
            use_count: node.child_parse_or_default("UseCount")?,
            token: ReferenceToken(node.attr("token").unwrap_or_default().to_owned()),
        })
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum VideoEncoding {
    Jpeg,
    Mpeg4,
    H264,
    __Unknown__(String),
}

impl Default for VideoEncoding {
    fn default() -> Self {
        Self::__Unknown__(String::new())
    }
}

impl VideoEncoding {
    pub(crate) fn from_wire(s: &str) -> Self {
        match s {
            "JPEG" => Self::Jpeg,
            "MPEG4" => Self::Mpeg4,
            "H264" => Self::H264,
            other => Self::__Unknown__(other.to_owned()),
        }
    }

    pub(crate) const fn as_wire(&self) -> &str {
        match self {
            Self::Jpeg => "JPEG",
            Self::Mpeg4 => "MPEG4",
            Self::H264 => "H264",
            Self::__Unknown__(s) => s.as_str(),
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct VideoResolution {
    pub width: i32,
    pub height: i32,
}

impl VideoResolution {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            width: node.child_parse_or_default("Width")?,
            height: node.child_parse_or_default("Height")?,
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[])?;
        w.text_elem("tt:Width", &self.width.to_string())?;
        w.text_elem("tt:Height", &self.height.to_string())?;
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct VideoRateControl {
    pub frame_rate_limit: i32,
    pub encoding_interval: i32,
    pub bitrate_limit: i32,
}

impl VideoRateControl {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            frame_rate_limit: node.child_parse_or_default("FrameRateLimit")?,
            encoding_interval: node.child_parse_or_default("EncodingInterval")?,
            bitrate_limit: node.child_parse_or_default("BitrateLimit")?,
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[])?;
        w.text_elem("tt:FrameRateLimit", &self.frame_rate_limit.to_string())?;
        w.text_elem("tt:EncodingInterval", &self.encoding_interval.to_string())?;
        w.text_elem("tt:BitrateLimit", &self.bitrate_limit.to_string())?;
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub enum H264Profile {
    #[default]
    Baseline,
    Main,
    Extended,
    High,
    __Unknown__(String),
}

impl H264Profile {
    pub(crate) fn from_wire(s: &str) -> Self {
        match s {
            "Baseline" => Self::Baseline,
            "Main" => Self::Main,
            "Extended" => Self::Extended,
            "High" => Self::High,
            other => Self::__Unknown__(other.to_owned()),
        }
    }

    pub(crate) const fn as_wire(&self) -> &str {
        match self {
            Self::Baseline => "Baseline",
            Self::Main => "Main",
            Self::Extended => "Extended",
            Self::High => "High",
            Self::__Unknown__(s) => s.as_str(),
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct H264Configuration {
    pub gov_length: i32,
    pub h264_profile: H264Profile,
}

impl H264Configuration {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            gov_length: node.child_parse_or_default("GovLength")?,
            h264_profile: node
                .child_text("H264Profile")
                .map_or_else(H264Profile::default, H264Profile::from_wire),
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[])?;
        w.text_elem("tt:GovLength", &self.gov_length.to_string())?;
        w.text_elem("tt:H264Profile", self.h264_profile.as_wire())?;
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub enum Mpeg4Profile {
    #[default]
    Sp,
    Asp,
    __Unknown__(String),
}

impl Mpeg4Profile {
    pub(crate) fn from_wire(s: &str) -> Self {
        match s {
            "SP" => Self::Sp,
            "ASP" => Self::Asp,
            other => Self::__Unknown__(other.to_owned()),
        }
    }

    pub(crate) const fn as_wire(&self) -> &str {
        match self {
            Self::Sp => "SP",
            Self::Asp => "ASP",
            Self::__Unknown__(s) => s.as_str(),
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Mpeg4Configuration {
    pub gov_length: i32,
    pub mpeg_4_profile: Mpeg4Profile,
}

impl Mpeg4Configuration {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            gov_length: node.child_parse_or_default("GovLength")?,
            mpeg_4_profile: node
                .child_text("Mpeg4Profile")
                .map_or_else(Mpeg4Profile::default, Mpeg4Profile::from_wire),
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[])?;
        w.text_elem("tt:GovLength", &self.gov_length.to_string())?;
        w.text_elem("tt:Mpeg4Profile", self.mpeg_4_profile.as_wire())?;
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub enum Iptype {
    #[default]
    Ipv4,
    Ipv6,
    __Unknown__(String),
}

impl Iptype {
    pub(crate) fn from_wire(s: &str) -> Self {
        match s {
            "IPv4" => Self::Ipv4,
            "IPv6" => Self::Ipv6,
            other => Self::__Unknown__(other.to_owned()),
        }
    }

    pub(crate) const fn as_wire(&self) -> &str {
        match self {
            Self::Ipv4 => "IPv4",
            Self::Ipv6 => "IPv6",
            Self::__Unknown__(s) => s.as_str(),
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Ipaddress {
    pub _type: Iptype,
    pub i_pv_4_address: Option<Ipv4Address>,
    pub i_pv_6_address: Option<Ipv6Address>,
}

impl Ipaddress {
    pub(crate) fn from_node(node: &Node) -> Self {
        Self {
            _type: node
                .child_text("Type")
                .map_or_else(Iptype::default, Iptype::from_wire),
            i_pv_4_address: node.opt_child_string("IPv4Address").map(Ipv4Address),
            i_pv_6_address: node.opt_child_string("IPv6Address").map(Ipv6Address),
        }
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[])?;
        w.text_elem("tt:Type", self._type.as_wire())?;
        if let Some(ref v4) = self.i_pv_4_address {
            w.text_elem("tt:IPv4Address", &v4.0)?;
        }
        if let Some(ref v6) = self.i_pv_6_address {
            w.text_elem("tt:IPv6Address", &v6.0)?;
        }
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct MulticastConfiguration {
    pub address: Ipaddress,
    pub port: i32,
    pub ttl: i32,
    pub auto_start: bool,
}

impl MulticastConfiguration {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            address: node
                .child("Address")
                .map_or_else(Ipaddress::default, Ipaddress::from_node),
            port: node.child_parse_or_default("Port")?,
            ttl: node.child_parse_or_default("TTL")?,
            auto_start: node.child_bool_or_default("AutoStart")?,
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[])?;
        self.address.write_elem(w, "tt:Address")?;
        w.text_elem("tt:Port", &self.port.to_string())?;
        w.text_elem("tt:TTL", &self.ttl.to_string())?;
        w.text_elem("tt:AutoStart", format_xsd_bool(self.auto_start))?;
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct VideoEncoderConfiguration {
    pub encoding: VideoEncoding,
    pub resolution: VideoResolution,
    pub quality: f64,
    pub rate_control: Option<VideoRateControl>,
    pub mpeg4: Option<Mpeg4Configuration>,
    pub h264: Option<H264Configuration>,
    pub multicast: MulticastConfiguration,
    pub session_timeout: Duration,
    pub guaranteed_frame_rate: Option<bool>,
    pub name: Name,
    pub use_count: i32,
    pub token: ReferenceToken,
}

impl VideoEncoderConfiguration {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            encoding: node
                .child_text("Encoding")
                .map_or_else(VideoEncoding::default, VideoEncoding::from_wire),
            resolution: node
                .child("Resolution")
                .map(VideoResolution::from_node)
                .transpose()?
                .unwrap_or_default(),
            quality: node.child_parse_or_default("Quality")?,
            rate_control: node
                .child("RateControl")
                .map(VideoRateControl::from_node)
                .transpose()?,
            mpeg4: node
                .child("MPEG4")
                .map(Mpeg4Configuration::from_node)
                .transpose()?,
            h264: node
                .child("H264")
                .map(H264Configuration::from_node)
                .transpose()?,
            multicast: node
                .child("Multicast")
                .map(MulticastConfiguration::from_node)
                .transpose()?
                .unwrap_or_default(),
            session_timeout: node.child_parse_or_default("SessionTimeout")?,
            guaranteed_frame_rate: node.attr_bool("GuaranteedFrameRate")?,
            name: Name(node.child_string("Name")),
            use_count: node.child_parse_or_default("UseCount")?,
            token: ReferenceToken(node.attr("token").unwrap_or_default().to_owned()),
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        let mut attrs = vec![("token", self.token.0.as_str())];
        if let Some(gfr) = self.guaranteed_frame_rate {
            attrs.push(("GuaranteedFrameRate", format_xsd_bool(gfr)));
        }
        w.start(tag, &attrs)?;
        w.text_elem("tt:Name", &self.name.0)?;
        w.text_elem("tt:UseCount", &self.use_count.to_string())?;
        w.text_elem("tt:Encoding", self.encoding.as_wire())?;
        self.resolution.write_elem(w, "tt:Resolution")?;
        w.text_elem("tt:Quality", &self.quality.to_string())?;
        if let Some(ref rc) = self.rate_control {
            rc.write_elem(w, "tt:RateControl")?;
        }
        if let Some(ref m4) = self.mpeg4 {
            m4.write_elem(w, "tt:MPEG4")?;
        }
        if let Some(ref h264) = self.h264 {
            h264.write_elem(w, "tt:H264")?;
        }
        self.multicast.write_elem(w, "tt:Multicast")?;
        w.text_elem("tt:SessionTimeout", &self.session_timeout.to_string())?;
        w.end(tag)
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum AudioEncoding {
    G711,
    G726,
    Aac,
    __Unknown__(String),
}

impl Default for AudioEncoding {
    fn default() -> Self {
        Self::__Unknown__(String::new())
    }
}

impl AudioEncoding {
    pub(crate) fn from_wire(s: &str) -> Self {
        match s {
            "G711" => Self::G711,
            "G726" => Self::G726,
            "AAC" => Self::Aac,
            other => Self::__Unknown__(other.to_owned()),
        }
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct AudioEncoderConfiguration {
    pub encoding: AudioEncoding,
    pub bitrate: i32,
    pub sample_rate: i32,
    pub multicast: MulticastConfiguration,
    pub session_timeout: Duration,
    pub name: Name,
    pub use_count: i32,
    pub token: ReferenceToken,
}

impl AudioEncoderConfiguration {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            encoding: node
                .child_text("Encoding")
                .map_or_else(AudioEncoding::default, AudioEncoding::from_wire),
            bitrate: node.child_parse_or_default("Bitrate")?,
            sample_rate: node.child_parse_or_default("SampleRate")?,
            multicast: node
                .child("Multicast")
                .map(MulticastConfiguration::from_node)
                .transpose()?
                .unwrap_or_default(),
            session_timeout: node.child_parse_or_default("SessionTimeout")?,
            name: Name(node.child_string("Name")),
            use_count: node.child_parse_or_default("UseCount")?,
            token: ReferenceToken(node.attr("token").unwrap_or_default().to_owned()),
        })
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Profile {
    pub name: Name,
    pub video_encoder_configuration: Option<VideoEncoderConfiguration>,
    pub audio_encoder_configuration: Option<AudioEncoderConfiguration>,
    pub ptz_configuration: Option<Ptzconfiguration>,
    pub token: ReferenceToken,
    pub fixed: Option<bool>,
}

impl Profile {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            name: Name(node.child_string("Name")),
            video_encoder_configuration: node
                .child("VideoEncoderConfiguration")
                .map(VideoEncoderConfiguration::from_node)
                .transpose()?,
            audio_encoder_configuration: node
                .child("AudioEncoderConfiguration")
                .map(AudioEncoderConfiguration::from_node)
                .transpose()?,
            ptz_configuration: node
                .child("PTZConfiguration")
                .map(Ptzconfiguration::from_node)
                .transpose()?,
            token: ReferenceToken(node.attr("token").unwrap_or_default().to_owned()),
            fixed: node.attr_bool("fixed")?,
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct H264Options {
    pub resolutions_available: Vec<VideoResolution>,
    pub gov_length_range: IntRange,
    pub frame_rate_range: IntRange,
    pub encoding_interval_range: IntRange,
    pub h264_profiles_supported: Vec<H264Profile>,
}

impl H264Options {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        let resolutions_available = node
            .children_named("ResolutionsAvailable")
            .map(VideoResolution::from_node)
            .collect::<Result<Vec<_>, _>>()?;
        let h264_profiles_supported = node
            .children_named("H264ProfilesSupported")
            .map(|n| H264Profile::from_wire(n.text.trim()))
            .collect();
        Ok(Self {
            resolutions_available,
            gov_length_range: node
                .child("GovLengthRange")
                .map(IntRange::from_node)
                .transpose()?
                .unwrap_or_default(),
            frame_rate_range: node
                .child("FrameRateRange")
                .map(IntRange::from_node)
                .transpose()?
                .unwrap_or_default(),
            encoding_interval_range: node
                .child("EncodingIntervalRange")
                .map(IntRange::from_node)
                .transpose()?
                .unwrap_or_default(),
            h264_profiles_supported,
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct JpegOptions {
    pub resolutions_available: Vec<VideoResolution>,
    pub frame_rate_range: IntRange,
    pub encoding_interval_range: IntRange,
}

impl JpegOptions {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        let resolutions_available = node
            .children_named("ResolutionsAvailable")
            .map(VideoResolution::from_node)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            resolutions_available,
            frame_rate_range: node
                .child("FrameRateRange")
                .map(IntRange::from_node)
                .transpose()?
                .unwrap_or_default(),
            encoding_interval_range: node
                .child("EncodingIntervalRange")
                .map(IntRange::from_node)
                .transpose()?
                .unwrap_or_default(),
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Mpeg4Options {
    pub resolutions_available: Vec<VideoResolution>,
    pub gov_length_range: IntRange,
    pub frame_rate_range: IntRange,
    pub encoding_interval_range: IntRange,
    pub mpeg_4_profiles_supported: Vec<Mpeg4Profile>,
}

impl Mpeg4Options {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        let resolutions_available = node
            .children_named("ResolutionsAvailable")
            .map(VideoResolution::from_node)
            .collect::<Result<Vec<_>, _>>()?;
        let mpeg_4_profiles_supported = node
            .children_named("Mpeg4ProfilesSupported")
            .map(|n| Mpeg4Profile::from_wire(n.text.trim()))
            .collect();
        Ok(Self {
            resolutions_available,
            gov_length_range: node
                .child("GovLengthRange")
                .map(IntRange::from_node)
                .transpose()?
                .unwrap_or_default(),
            frame_rate_range: node
                .child("FrameRateRange")
                .map(IntRange::from_node)
                .transpose()?
                .unwrap_or_default(),
            encoding_interval_range: node
                .child("EncodingIntervalRange")
                .map(IntRange::from_node)
                .transpose()?
                .unwrap_or_default(),
            mpeg_4_profiles_supported,
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct VideoEncoderConfigurationOptions {
    pub quality_range: IntRange,
    pub jpeg: Option<JpegOptions>,
    pub mpeg4: Option<Mpeg4Options>,
    pub h264: Option<H264Options>,
    pub guaranteed_frame_rate_supported: Option<bool>,
}

impl VideoEncoderConfigurationOptions {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            quality_range: node
                .child("QualityRange")
                .map(IntRange::from_node)
                .transpose()?
                .unwrap_or_default(),
            jpeg: node.child("JPEG").map(JpegOptions::from_node).transpose()?,
            mpeg4: node
                .child("MPEG4")
                .map(Mpeg4Options::from_node)
                .transpose()?,
            h264: node.child("H264").map(H264Options::from_node).transpose()?,
            guaranteed_frame_rate_supported: node.attr_bool("GuaranteedFrameRateSupported")?,
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub enum Osdtype {
    #[default]
    Text,
    Image,
    Extended,
    __Unknown__(String),
}

impl Osdtype {
    pub(crate) fn from_wire(s: &str) -> Self {
        match s {
            "Text" => Self::Text,
            "Image" => Self::Image,
            "Extended" => Self::Extended,
            other => Self::__Unknown__(other.to_owned()),
        }
    }

    pub(crate) const fn as_wire(&self) -> &str {
        match self {
            Self::Text => "Text",
            Self::Image => "Image",
            Self::Extended => "Extended",
            Self::__Unknown__(s) => s.as_str(),
        }
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Color {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub colorspace: Option<String>,
}

impl Color {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            x: node.attr_parse("X")?.unwrap_or(0.0),
            y: node.attr_parse("Y")?.unwrap_or(0.0),
            z: node.attr_parse("Z")?.unwrap_or(0.0),
            colorspace: node.attr("Colorspace").map(str::to_owned),
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        let x = self.x.to_string();
        let y = self.y.to_string();
        let z = self.z.to_string();
        match &self.colorspace {
            Some(cs) => w.empty(
                tag,
                &[("X", &x), ("Y", &y), ("Z", &z), ("Colorspace", cs.as_str())],
            ),
            None => w.empty(tag, &[("X", &x), ("Y", &y), ("Z", &z)]),
        }
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Osdcolor {
    pub color: Color,
    pub transparent: Option<i32>,
}

impl Osdcolor {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            color: node
                .child("Color")
                .map(Color::from_node)
                .transpose()?
                .unwrap_or_default(),
            transparent: node.attr_parse("Transparent")?,
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        let tr = self.transparent.map(|v| v.to_string());
        match &tr {
            Some(val) => w.start(tag, &[("Transparent", val.as_str())])?,
            None => w.start(tag, &[])?,
        }
        self.color.write_elem(w, "tt:Color")?;
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct OsdtextConfiguration {
    pub _type: String,
    pub date_format: Option<String>,
    pub time_format: Option<String>,
    pub font_size: Option<i32>,
    pub font_color: Option<Osdcolor>,
    pub background_color: Option<Osdcolor>,
    pub plain_text: Option<String>,
    pub is_persistent_text: Option<bool>,
}

impl OsdtextConfiguration {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            _type: node.child_string("Type"),
            date_format: node.opt_child_string("DateFormat"),
            time_format: node.opt_child_string("TimeFormat"),
            font_size: node.child_parse("FontSize")?,
            font_color: node
                .child("FontColor")
                .map(Osdcolor::from_node)
                .transpose()?,
            background_color: node
                .child("BackgroundColor")
                .map(Osdcolor::from_node)
                .transpose()?,
            plain_text: node.opt_child_string("PlainText"),
            is_persistent_text: node.attr_bool("IsPersistentText")?,
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        match self.is_persistent_text {
            Some(p) => w.start(tag, &[("IsPersistentText", format_xsd_bool(p))])?,
            None => w.start(tag, &[])?,
        }
        w.text_elem("tt:Type", &self._type)?;
        if let Some(ref df) = self.date_format {
            w.text_elem("tt:DateFormat", df)?;
        }
        if let Some(ref tf) = self.time_format {
            w.text_elem("tt:TimeFormat", tf)?;
        }
        if let Some(fs) = self.font_size {
            w.text_elem("tt:FontSize", &fs.to_string())?;
        }
        if let Some(ref fc) = self.font_color {
            fc.write_elem(w, "tt:FontColor")?;
        }
        if let Some(ref bc) = self.background_color {
            bc.write_elem(w, "tt:BackgroundColor")?;
        }
        if let Some(ref pt) = self.plain_text {
            w.text_elem("tt:PlainText", pt)?;
        }
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct OsdposConfiguration {
    pub _type: String,
    pub pos: Option<Vector>,
}

impl OsdposConfiguration {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            _type: node.child_string("Type"),
            pos: node.child("Pos").map(Vector::from_node).transpose()?,
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[])?;
        w.text_elem("tt:Type", &self._type)?;
        if let Some(ref pos) = self.pos {
            pos.write_elem(w, "tt:Pos")?;
        }
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct OsdimgConfiguration {
    pub img_path: String,
}

impl OsdimgConfiguration {
    pub(crate) fn from_node(node: &Node) -> Self {
        Self {
            img_path: node.child_string("ImgPath"),
        }
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[])?;
        w.text_elem("tt:ImgPath", &self.img_path)?;
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct Osdconfiguration {
    pub video_source_configuration_token: Osdreference,
    pub _type: Osdtype,
    pub position: OsdposConfiguration,
    pub text_string: Option<OsdtextConfiguration>,
    pub image: Option<OsdimgConfiguration>,
    pub token: ReferenceToken,
}

impl Osdconfiguration {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            video_source_configuration_token: Osdreference(
                node.child_string("VideoSourceConfigurationToken"),
            ),
            _type: node
                .child_text("Type")
                .map_or_else(Osdtype::default, Osdtype::from_wire),
            position: node
                .child("Position")
                .map(OsdposConfiguration::from_node)
                .transpose()?
                .unwrap_or_default(),
            text_string: node
                .child("TextString")
                .map(OsdtextConfiguration::from_node)
                .transpose()?,
            image: node.child("Image").map(OsdimgConfiguration::from_node),
            token: ReferenceToken(node.attr("token").unwrap_or_default().to_owned()),
        })
    }

    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[("token", self.token.0.as_str())])?;
        w.text_elem(
            "tt:VideoSourceConfigurationToken",
            &self.video_source_configuration_token.0,
        )?;
        w.text_elem("tt:Type", self._type.as_wire())?;
        self.position.write_elem(w, "tt:Position")?;
        if let Some(ref ts) = self.text_string {
            ts.write_elem(w, "tt:TextString")?;
        }
        if let Some(ref img) = self.image {
            img.write_elem(w, "tt:Image")?;
        }
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub enum StreamType {
    #[default]
    RtpUnicast,
    RtpMulticast,
    __Unknown__(String),
}

impl StreamType {
    pub(crate) const fn as_wire(&self) -> &str {
        match self {
            Self::RtpUnicast => "RTP-Unicast",
            Self::RtpMulticast => "RTP-Multicast",
            Self::__Unknown__(s) => s.as_str(),
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub enum TransportProtocol {
    Udp,
    Tcp,
    #[default]
    Rtsp,
    Http,
    __Unknown__(String),
}

impl TransportProtocol {
    pub(crate) const fn as_wire(&self) -> &str {
        match self {
            Self::Udp => "UDP",
            Self::Tcp => "TCP",
            Self::Rtsp => "RTSP",
            Self::Http => "HTTP",
            Self::__Unknown__(s) => s.as_str(),
        }
    }
}

const TRANSPORT_TUNNEL_DEPTH_MAX: usize = 8;

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Transport {
    pub protocol: TransportProtocol,
    pub tunnel: Vec<Self>,
}

impl Transport {
    pub(crate) fn write_elem(
        &self,
        w: &mut XmlWriter,
        tag: &str,
        depth: usize,
    ) -> Result<(), String> {
        if depth > TRANSPORT_TUNNEL_DEPTH_MAX {
            return Err("Transport tunnel nesting exceeds limit".to_owned());
        }
        w.start(tag, &[])?;
        w.text_elem("tt:Protocol", self.protocol.as_wire())?;
        for inner in &self.tunnel {
            inner.write_elem(w, "tt:Tunnel", depth + 1)?;
        }
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct StreamSetup {
    pub stream: StreamType,
    pub transport: Transport,
}

impl StreamSetup {
    pub(crate) fn write_elem(&self, w: &mut XmlWriter, tag: &str) -> Result<(), String> {
        w.start(tag, &[])?;
        w.text_elem("tt:Stream", self.stream.as_wire())?;
        self.transport.write_elem(w, "tt:Transport", 0)?;
        w.end(tag)
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct MediaUri {
    pub uri: String,
    pub invalid_after_connect: bool,
    pub invalid_after_reboot: bool,
    pub timeout: Duration,
}

impl MediaUri {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            uri: node.child_string("Uri"),
            invalid_after_connect: node.child_bool_or_default("InvalidAfterConnect")?,
            invalid_after_reboot: node.child_bool_or_default("InvalidAfterReboot")?,
            timeout: node.child_parse_or_default("Timeout")?,
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct NetworkInterfaceInfo {
    pub name: Option<String>,
    pub hw_address: HwAddress,
    pub mtu: Option<i32>,
}

impl NetworkInterfaceInfo {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            name: node.opt_child_string("Name"),
            hw_address: HwAddress(node.child_string("HwAddress")),
            mtu: node.child_parse("MTU")?,
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct NetworkInterface {
    pub enabled: bool,
    pub info: Option<NetworkInterfaceInfo>,
    pub token: ReferenceToken,
}

impl NetworkInterface {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            enabled: node.child_bool_or_default("Enabled")?,
            info: node
                .child("Info")
                .map(NetworkInterfaceInfo::from_node)
                .transpose()?,
            token: ReferenceToken(node.attr("token").unwrap_or_default().to_owned()),
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct HostnameInformation {
    pub from_dhcp: bool,
    pub name: Option<String>,
}

impl HostnameInformation {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            from_dhcp: node.child_bool_or_default("FromDHCP")?,
            name: node.opt_child_string("Name"),
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub enum ScopeDefinition {
    #[default]
    Fixed,
    Configurable,
    __Unknown__(String),
}

impl ScopeDefinition {
    pub(crate) fn from_wire(s: &str) -> Self {
        match s {
            "Fixed" => Self::Fixed,
            "Configurable" => Self::Configurable,
            other => Self::__Unknown__(other.to_owned()),
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Scope {
    pub scope_def: ScopeDefinition,
    pub scope_item: String,
}

impl Scope {
    pub(crate) fn from_node(node: &Node) -> Self {
        Self {
            scope_def: node
                .child_text("ScopeDef")
                .map_or_else(ScopeDefinition::default, ScopeDefinition::from_wire),
            scope_item: node.child_string("ScopeItem"),
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub enum SetDateTimeType {
    #[default]
    Manual,
    Ntp,
    __Unknown__(String),
}

impl SetDateTimeType {
    pub(crate) fn from_wire(s: &str) -> Self {
        match s {
            "Manual" => Self::Manual,
            "NTP" => Self::Ntp,
            other => Self::__Unknown__(other.to_owned()),
        }
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct TimeZone {
    pub tz: String,
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Time {
    pub hour: i32,
    pub minute: i32,
    pub second: i32,
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Date {
    pub year: i32,
    pub month: i32,
    pub day: i32,
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct DateTime {
    pub time: Time,
    pub date: Date,
}

impl DateTime {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        let time = match node.child("Time") {
            Some(t) => Time {
                hour: t.child_parse_or_default("Hour")?,
                minute: t.child_parse_or_default("Minute")?,
                second: t.child_parse_or_default("Second")?,
            },
            None => Time::default(),
        };
        let date = match node.child("Date") {
            Some(d) => Date {
                year: d.child_parse_or_default("Year")?,
                month: d.child_parse_or_default("Month")?,
                day: d.child_parse_or_default("Day")?,
            },
            None => Date::default(),
        };
        Ok(Self { time, date })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct SystemDateTime {
    pub date_time_type: SetDateTimeType,
    pub daylight_savings: bool,
    pub time_zone: Option<TimeZone>,
    pub utc_date_time: Option<DateTime>,
    pub local_date_time: Option<DateTime>,
}

impl SystemDateTime {
    pub(crate) fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            date_time_type: node
                .child_text("DateTimeType")
                .map_or_else(SetDateTimeType::default, SetDateTimeType::from_wire),
            daylight_savings: node.child_bool_or_default("DaylightSavings")?,
            time_zone: node.child("TimeZone").map(|tz| TimeZone {
                tz: tz.child_string("TZ"),
            }),
            utc_date_time: node
                .child("UTCDateTime")
                .map(DateTime::from_node)
                .transpose()?,
            local_date_time: node
                .child("LocalDateTime")
                .map(DateTime::from_node)
                .transpose()?,
        })
    }
}
