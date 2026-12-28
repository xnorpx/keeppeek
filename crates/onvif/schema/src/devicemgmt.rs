//! ONVIF Device Management service operations (`http://www.onvif.org/ver10/device/wsdl`).

use crate::{
    onvif as tt,
    transport::{self, Transport, XmlDeserialize, XmlSerialize},
    xml::{Node, XmlWriter, format_xsd_bool, parse_root},
};

const TDS_NS: &str = "http://www.onvif.org/ver10/device/wsdl";

pub mod service {
    #[derive(Default, Clone, PartialEq, Eq, Debug)]
    pub struct CapabilitiesType {}
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetServices {
    pub include_capability: bool,
}

impl XmlSerialize for GetServices {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start("tds:GetServices", &[("xmlns:tds", TDS_NS)])?;
        w.text_elem(
            "tds:IncludeCapability",
            format_xsd_bool(self.include_capability),
        )?;
        w.end("tds:GetServices")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Service {
    pub namespace: String,
    pub x_addr: String,
    pub capabilities: Option<service::CapabilitiesType>,
    pub version: tt::OnvifVersion,
}

impl Service {
    fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            namespace: node.child_string("Namespace"),
            x_addr: node.child_string("XAddr"),
            capabilities: node
                .child("Capabilities")
                .map(|_| service::CapabilitiesType {}),
            version: node
                .child("Version")
                .map(tt::OnvifVersion::from_node)
                .transpose()?
                .unwrap_or_default(),
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetServicesResponse {
    pub service: Vec<Service>,
}

impl XmlDeserialize for GetServicesResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let service = root
            .children_named("Service")
            .map(Service::from_node)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { service })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetDeviceInformation {}

impl XmlSerialize for GetDeviceInformation {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.empty("tds:GetDeviceInformation", &[("xmlns:tds", TDS_NS)])?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetDeviceInformationResponse {
    pub manufacturer: String,
    pub model: String,
    pub firmware_version: String,
    pub serial_number: String,
    pub hardware_id: String,
}

impl XmlDeserialize for GetDeviceInformationResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        Ok(Self {
            manufacturer: root.child_string("Manufacturer"),
            model: root.child_string("Model"),
            firmware_version: root.child_string("FirmwareVersion"),
            serial_number: root.child_string("SerialNumber"),
            hardware_id: root.child_string("HardwareId"),
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetNetworkInterfaces {}

impl XmlSerialize for GetNetworkInterfaces {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.empty("tds:GetNetworkInterfaces", &[("xmlns:tds", TDS_NS)])?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetNetworkInterfacesResponse {
    pub network_interfaces: Vec<tt::NetworkInterface>,
}

impl XmlDeserialize for GetNetworkInterfacesResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let network_interfaces = root
            .children_named("NetworkInterfaces")
            .map(tt::NetworkInterface::from_node)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self { network_interfaces })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetHostname {}

impl XmlSerialize for GetHostname {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.empty("tds:GetHostname", &[("xmlns:tds", TDS_NS)])?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetHostnameResponse {
    pub hostname_information: tt::HostnameInformation,
}

impl XmlDeserialize for GetHostnameResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let hostname_information = root
            .child("HostnameInformation")
            .map(tt::HostnameInformation::from_node)
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            hostname_information,
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct SetHostname {
    pub name: String,
}

impl XmlSerialize for SetHostname {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start("tds:SetHostname", &[("xmlns:tds", TDS_NS)])?;
        w.text_elem("tds:Name", &self.name)?;
        w.end("tds:SetHostname")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct SetHostnameResponse {}

impl XmlDeserialize for SetHostnameResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let _ = parse_root(xml)?;
        Ok(Self {})
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetScopes {}

impl XmlSerialize for GetScopes {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.empty("tds:GetScopes", &[("xmlns:tds", TDS_NS)])?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetScopesResponse {
    pub scopes: Vec<tt::Scope>,
}

impl XmlDeserialize for GetScopesResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let scopes = root
            .children_named("Scopes")
            .map(tt::Scope::from_node)
            .collect();
        Ok(Self { scopes })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetSystemDateAndTime {}

impl XmlSerialize for GetSystemDateAndTime {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.empty("tds:GetSystemDateAndTime", &[("xmlns:tds", TDS_NS)])?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetSystemDateAndTimeResponse {
    pub system_date_and_time: tt::SystemDateTime,
}

impl XmlDeserialize for GetSystemDateAndTimeResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let system_date_and_time = root
            .child("SystemDateAndTime")
            .map(tt::SystemDateTime::from_node)
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            system_date_and_time,
        })
    }
}

pub fn get_services<T: Transport>(
    transport: &T,
    request: &GetServices,
) -> Result<GetServicesResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_device_information<T: Transport>(
    transport: &T,
    request: &GetDeviceInformation,
) -> Result<GetDeviceInformationResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_network_interfaces<T: Transport>(
    transport: &T,
    request: &GetNetworkInterfaces,
) -> Result<GetNetworkInterfacesResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_hostname<T: Transport>(
    transport: &T,
    request: &GetHostname,
) -> Result<GetHostnameResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn set_hostname<T: Transport>(
    transport: &T,
    request: &SetHostname,
) -> Result<SetHostnameResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_scopes<T: Transport>(
    transport: &T,
    request: &GetScopes,
) -> Result<GetScopesResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_system_date_and_time<T: Transport>(
    transport: &T,
    request: &GetSystemDateAndTime,
) -> Result<GetSystemDateAndTimeResponse, transport::Error> {
    transport::request(transport, request)
}
