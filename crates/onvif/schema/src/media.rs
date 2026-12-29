//! ONVIF Media 1.0 service operations (`http://www.onvif.org/ver10/media/wsdl`).

use crate::{
    onvif as tt,
    transport::{self, Transport, XmlDeserialize, XmlSerialize},
    xml::{XmlWriter, format_xsd_bool, parse_root},
};

const TRT_NS: &str = "http://www.onvif.org/ver10/media/wsdl";

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetProfiles {}

impl XmlSerialize for GetProfiles {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.empty("trt:GetProfiles", &[("xmlns:trt", TRT_NS)])?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct GetProfilesResponse {
    pub profiles: Vec<tt::Profile>,
}

impl XmlDeserialize for GetProfilesResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let profiles = root
            .children_named("Profiles")
            .map(tt::Profile::from_node)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { profiles })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetStreamUri {
    pub stream_setup: tt::StreamSetup,
    pub profile_token: tt::ReferenceToken,
}

impl XmlSerialize for GetStreamUri {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start(
            "trt:GetStreamUri",
            &[("xmlns:trt", TRT_NS), ("xmlns:tt", tt::TT_NS)],
        )?;
        self.stream_setup.write_elem(&mut w, "trt:StreamSetup")?;
        w.text_elem("trt:ProfileToken", &self.profile_token.0)?;
        w.end("trt:GetStreamUri")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct GetStreamUriResponse {
    pub media_uri: tt::MediaUri,
}

impl XmlDeserialize for GetStreamUriResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let media_uri = root
            .child("MediaUri")
            .map(tt::MediaUri::from_node)
            .transpose()?
            .unwrap_or_default();
        Ok(Self { media_uri })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetSnapshotUri {
    pub profile_token: tt::ReferenceToken,
}

impl XmlSerialize for GetSnapshotUri {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start("trt:GetSnapshotUri", &[("xmlns:trt", TRT_NS)])?;
        w.text_elem("trt:ProfileToken", &self.profile_token.0)?;
        w.end("trt:GetSnapshotUri")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct GetSnapshotUriResponse {
    pub media_uri: tt::MediaUri,
}

impl XmlDeserialize for GetSnapshotUriResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let media_uri = root
            .child("MediaUri")
            .map(tt::MediaUri::from_node)
            .transpose()?
            .unwrap_or_default();
        Ok(Self { media_uri })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetVideoEncoderConfigurations {}

impl XmlSerialize for GetVideoEncoderConfigurations {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.empty(
            "trt:GetVideoEncoderConfigurations",
            &[("xmlns:trt", TRT_NS)],
        )?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct GetVideoEncoderConfigurationsResponse {
    pub configurations: Vec<tt::VideoEncoderConfiguration>,
}

impl XmlDeserialize for GetVideoEncoderConfigurationsResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let configurations = root
            .children_named("Configurations")
            .map(tt::VideoEncoderConfiguration::from_node)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { configurations })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetVideoEncoderConfigurationOptions {
    pub configuration_token: Option<tt::ReferenceToken>,
    pub profile_token: Option<tt::ReferenceToken>,
}

impl XmlSerialize for GetVideoEncoderConfigurationOptions {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start(
            "trt:GetVideoEncoderConfigurationOptions",
            &[("xmlns:trt", TRT_NS)],
        )?;
        if let Some(ref cfg_tok) = self.configuration_token {
            w.text_elem("trt:ConfigurationToken", &cfg_tok.0)?;
        }
        if let Some(ref prof_tok) = self.profile_token {
            w.text_elem("trt:ProfileToken", &prof_tok.0)?;
        }
        w.end("trt:GetVideoEncoderConfigurationOptions")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetVideoEncoderConfigurationOptionsResponse {
    pub options: tt::VideoEncoderConfigurationOptions,
}

impl XmlDeserialize for GetVideoEncoderConfigurationOptionsResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let options = root
            .child("Options")
            .map(tt::VideoEncoderConfigurationOptions::from_node)
            .transpose()?
            .unwrap_or_default();
        Ok(Self { options })
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct SetVideoEncoderConfiguration {
    pub configuration: tt::VideoEncoderConfiguration,
    pub force_persistence: bool,
}

impl XmlSerialize for SetVideoEncoderConfiguration {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start(
            "trt:SetVideoEncoderConfiguration",
            &[("xmlns:trt", TRT_NS), ("xmlns:tt", tt::TT_NS)],
        )?;
        self.configuration.write_elem(&mut w, "trt:Configuration")?;
        w.text_elem(
            "trt:ForcePersistence",
            format_xsd_bool(self.force_persistence),
        )?;
        w.end("trt:SetVideoEncoderConfiguration")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct SetVideoEncoderConfigurationResponse {}

impl XmlDeserialize for SetVideoEncoderConfigurationResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let _ = parse_root(xml)?;
        Ok(Self {})
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetOSDs {
    pub configuration_token: tt::ReferenceToken,
}

impl XmlSerialize for GetOSDs {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        if self.configuration_token.0.is_empty() {
            w.empty("trt:GetOSDs", &[("xmlns:trt", TRT_NS)])?;
        } else {
            w.start("trt:GetOSDs", &[("xmlns:trt", TRT_NS)])?;
            w.text_elem("trt:ConfigurationToken", &self.configuration_token.0)?;
            w.end("trt:GetOSDs")?;
        }
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct GetOSDsResponse {
    pub os_ds: Vec<tt::Osdconfiguration>,
}

impl XmlDeserialize for GetOSDsResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let os_ds = root
            .children_named("OSDs")
            .map(tt::Osdconfiguration::from_node)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { os_ds })
    }
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct SetOSD {
    pub osd: tt::Osdconfiguration,
}

impl XmlSerialize for SetOSD {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start(
            "trt:SetOSD",
            &[("xmlns:trt", TRT_NS), ("xmlns:tt", tt::TT_NS)],
        )?;
        self.osd.write_elem(&mut w, "trt:OSD")?;
        w.end("trt:SetOSD")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct SetOSDResponse {}

impl XmlDeserialize for SetOSDResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let _ = parse_root(xml)?;
        Ok(Self {})
    }
}

pub fn get_profiles<T: Transport>(
    transport: &T,
    request: &GetProfiles,
) -> Result<GetProfilesResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_stream_uri<T: Transport>(
    transport: &T,
    request: &GetStreamUri,
) -> Result<GetStreamUriResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_snapshot_uri<T: Transport>(
    transport: &T,
    request: &GetSnapshotUri,
) -> Result<GetSnapshotUriResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_video_encoder_configurations<T: Transport>(
    transport: &T,
    request: &GetVideoEncoderConfigurations,
) -> Result<GetVideoEncoderConfigurationsResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_video_encoder_configuration_options<T: Transport>(
    transport: &T,
    request: &GetVideoEncoderConfigurationOptions,
) -> Result<GetVideoEncoderConfigurationOptionsResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn set_video_encoder_configuration<T: Transport>(
    transport: &T,
    request: &SetVideoEncoderConfiguration,
) -> Result<SetVideoEncoderConfigurationResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_os_ds<T: Transport>(
    transport: &T,
    request: &GetOSDs,
) -> Result<GetOSDsResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn set_osd<T: Transport>(
    transport: &T,
    request: &SetOSD,
) -> Result<SetOSDResponse, transport::Error> {
    transport::request(transport, request)
}
