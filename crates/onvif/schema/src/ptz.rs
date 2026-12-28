//! ONVIF PTZ 2.0 service operations (`http://www.onvif.org/ver20/ptz/wsdl`).

use crate::{
    onvif as tt,
    transport::{self, Transport, XmlDeserialize, XmlSerialize},
    xml::{XmlWriter, format_xsd_bool, parse_root},
    xsd::Duration,
};

const TPTZ_NS: &str = "http://www.onvif.org/ver20/ptz/wsdl";

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetPresets {
    pub profile_token: tt::ReferenceToken,
}

impl XmlSerialize for GetPresets {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start("tptz:GetPresets", &[("xmlns:tptz", TPTZ_NS)])?;
        w.text_elem("tptz:ProfileToken", &self.profile_token.0)?;
        w.end("tptz:GetPresets")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct GetPresetsResponse {
    pub preset: Vec<tt::Ptzpreset>,
}

impl XmlDeserialize for GetPresetsResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let preset = root
            .children_named("Preset")
            .map(tt::Ptzpreset::from_node)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { preset })
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct GotoPreset {
    pub profile_token: tt::ReferenceToken,
    pub preset_token: tt::ReferenceToken,
    pub speed: Option<tt::Ptzspeed>,
}

impl XmlSerialize for GotoPreset {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start(
            "tptz:GotoPreset",
            &[("xmlns:tptz", TPTZ_NS), ("xmlns:tt", tt::TT_NS)],
        )?;
        w.text_elem("tptz:ProfileToken", &self.profile_token.0)?;
        w.text_elem("tptz:PresetToken", &self.preset_token.0)?;
        if let Some(ref speed) = self.speed {
            speed.write_elem(&mut w, "tptz:Speed")?;
        }
        w.end("tptz:GotoPreset")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GotoPresetResponse {}

impl XmlDeserialize for GotoPresetResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let _ = parse_root(xml)?;
        Ok(Self {})
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetStatus {
    pub profile_token: tt::ReferenceToken,
}

impl XmlSerialize for GetStatus {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start("tptz:GetStatus", &[("xmlns:tptz", TPTZ_NS)])?;
        w.text_elem("tptz:ProfileToken", &self.profile_token.0)?;
        w.end("tptz:GetStatus")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct GetStatusResponse {
    pub ptz_status: tt::Ptzstatus,
}

impl XmlDeserialize for GetStatusResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let ptz_status = root
            .child("PTZStatus")
            .map(tt::Ptzstatus::from_node)
            .transpose()?
            .unwrap_or_default();
        Ok(Self { ptz_status })
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct ContinuousMove {
    pub profile_token: tt::ReferenceToken,
    pub velocity: tt::Ptzspeed,
    pub timeout: Option<Duration>,
}

impl XmlSerialize for ContinuousMove {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start(
            "tptz:ContinuousMove",
            &[("xmlns:tptz", TPTZ_NS), ("xmlns:tt", tt::TT_NS)],
        )?;
        w.text_elem("tptz:ProfileToken", &self.profile_token.0)?;
        self.velocity.write_elem(&mut w, "tptz:Velocity")?;
        if let Some(ref timeout) = self.timeout {
            w.text_elem("tptz:Timeout", &timeout.to_string())?;
        }
        w.end("tptz:ContinuousMove")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct ContinuousMoveResponse {}

impl XmlDeserialize for ContinuousMoveResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let _ = parse_root(xml)?;
        Ok(Self {})
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Stop {
    pub profile_token: tt::ReferenceToken,
    pub pan_tilt: Option<bool>,
    pub zoom: Option<bool>,
}

impl XmlSerialize for Stop {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start("tptz:Stop", &[("xmlns:tptz", TPTZ_NS)])?;
        w.text_elem("tptz:ProfileToken", &self.profile_token.0)?;
        if let Some(pt) = self.pan_tilt {
            w.text_elem("tptz:PanTilt", format_xsd_bool(pt))?;
        }
        if let Some(z) = self.zoom {
            w.text_elem("tptz:Zoom", format_xsd_bool(z))?;
        }
        w.end("tptz:Stop")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct StopResponse {}

impl XmlDeserialize for StopResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let _ = parse_root(xml)?;
        Ok(Self {})
    }
}

pub fn get_presets<T: Transport>(
    transport: &T,
    request: &GetPresets,
) -> Result<GetPresetsResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn goto_preset<T: Transport>(
    transport: &T,
    request: &GotoPreset,
) -> Result<GotoPresetResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_status<T: Transport>(
    transport: &T,
    request: &GetStatus,
) -> Result<GetStatusResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn continuous_move<T: Transport>(
    transport: &T,
    request: &ContinuousMove,
) -> Result<ContinuousMoveResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn stop<T: Transport>(transport: &T, request: &Stop) -> Result<StopResponse, transport::Error> {
    transport::request(transport, request)
}
