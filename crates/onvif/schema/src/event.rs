//! ONVIF Events service operations (`http://www.onvif.org/ver10/events/wsdl`).

use crate::{
    b_2 as wsnt,
    transport::{self, Transport, XmlDeserialize, XmlSerialize},
    ws_addr as wsa,
    xml::{Node, XmlWriter, parse_root},
};

const TEV_NS: &str = "http://www.onvif.org/ver10/events/wsdl";

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetServiceCapabilities {}

impl XmlSerialize for GetServiceCapabilities {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.empty("tev:GetServiceCapabilities", &[("xmlns:tev", TEV_NS)])?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct Capabilities {
    pub ws_subscription_policy_support: Option<bool>,
    pub ws_pull_point_support: Option<bool>,
    pub ws_pausable_subscription_manager_interface_support: Option<bool>,
    pub max_notification_producers: Option<i32>,
    pub max_pull_points: Option<i32>,
    pub persistent_notification_storage: Option<bool>,
}

impl Capabilities {
    fn from_node(node: &Node) -> Result<Self, String> {
        Ok(Self {
            ws_subscription_policy_support: node.attr_bool("WSSubscriptionPolicySupport")?,
            ws_pull_point_support: node.attr_bool("WSPullPointSupport")?,
            ws_pausable_subscription_manager_interface_support: node
                .attr_bool("WSPausableSubscriptionManagerInterfaceSupport")?,
            max_notification_producers: node.attr_parse("MaxNotificationProducers")?,
            max_pull_points: node.attr_parse("MaxPullPoints")?,
            persistent_notification_storage: node.attr_bool("PersistentNotificationStorage")?,
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetServiceCapabilitiesResponse {
    pub capabilities: Capabilities,
}

impl XmlDeserialize for GetServiceCapabilitiesResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let capabilities = root
            .child("Capabilities")
            .map(Capabilities::from_node)
            .transpose()?
            .unwrap_or_default();
        Ok(Self { capabilities })
    }
}

pub mod create_pull_point_subscription {
    #[derive(Default, Clone, PartialEq, Eq, Debug)]
    pub struct SubscriptionPolicyType {}
}

#[derive(Default, Clone, PartialEq, Debug)]
pub struct CreatePullPointSubscription {
    pub filter: Option<wsnt::FilterType>,
    pub initial_termination_time: Option<wsnt::AbsoluteOrRelativeTimeType>,
    pub subscription_policy: Option<create_pull_point_subscription::SubscriptionPolicyType>,
}

impl XmlSerialize for CreatePullPointSubscription {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.start(
            "tev:CreatePullPointSubscription",
            &[("xmlns:tev", TEV_NS), ("xmlns:wsnt", wsnt::WSNT_NS)],
        )?;
        if let Some(ref filter) = self.filter {
            filter.write_elem(&mut w, "tev:Filter")?;
        }
        if let Some(ref itt) = self.initial_termination_time {
            w.text_elem("tev:InitialTerminationTime", &itt.format_wire())?;
        }
        if self.subscription_policy.is_some() {
            w.empty("tev:SubscriptionPolicy", &[])?;
        }
        w.end("tev:CreatePullPointSubscription")?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct CreatePullPointSubscriptionResponse {
    pub subscription_reference: wsa::EndpointReferenceType,
    pub current_time: wsnt::CurrentTime,
    pub termination_time: wsnt::TerminationTime,
}

impl XmlDeserialize for CreatePullPointSubscriptionResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let subscription_reference = root
            .child("SubscriptionReference")
            .map_or_else(wsa::EndpointReferenceType::default, |node| {
                wsa::EndpointReferenceType::from_node(node)
            });
        let current_time = root.child_parse_or_default("CurrentTime")?;
        let termination_time = root.child_parse("TerminationTime")?.ok_or_else(|| {
            "CreatePullPointSubscriptionResponse missing TerminationTime".to_owned()
        })?;
        Ok(Self {
            subscription_reference,
            current_time,
            termination_time,
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetEventProperties {}

impl XmlSerialize for GetEventProperties {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.empty("tev:GetEventProperties", &[("xmlns:tev", TEV_NS)])?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct GetEventPropertiesResponse {
    pub topic_namespace_location: Vec<String>,
    pub message_content_filter_dialect: Vec<String>,
    pub producer_properties_filter_dialect: Vec<String>,
    pub message_content_schema_location: Vec<String>,
}

impl XmlDeserialize for GetEventPropertiesResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let root = parse_root(xml)?;
        let collect_strings = |tag: &str| -> Vec<String> {
            root.children_named(tag)
                .map(|n| n.text.trim().to_owned())
                .collect()
        };
        Ok(Self {
            topic_namespace_location: collect_strings("TopicNamespaceLocation"),
            message_content_filter_dialect: collect_strings("MessageContentFilterDialect"),
            producer_properties_filter_dialect: collect_strings("ProducerPropertiesFilterDialect"),
            message_content_schema_location: collect_strings("MessageContentSchemaLocation"),
        })
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct SetSynchronizationPoint {}

impl XmlSerialize for SetSynchronizationPoint {
    fn to_xml(&self) -> Result<String, String> {
        let mut w = XmlWriter::new();
        w.empty("tev:SetSynchronizationPoint", &[("xmlns:tev", TEV_NS)])?;
        w.finish()
    }
}

#[derive(Default, Clone, PartialEq, Eq, Debug)]
pub struct SetSynchronizationPointResponse {}

impl XmlDeserialize for SetSynchronizationPointResponse {
    fn from_xml(xml: &str) -> Result<Self, String> {
        let _ = parse_root(xml)?;
        Ok(Self {})
    }
}

pub fn get_service_capabilities<T: Transport>(
    transport: &T,
    request: &GetServiceCapabilities,
) -> Result<GetServiceCapabilitiesResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn create_pull_point_subscription<T: Transport>(
    transport: &T,
    request: &CreatePullPointSubscription,
) -> Result<CreatePullPointSubscriptionResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn get_event_properties<T: Transport>(
    transport: &T,
    request: &GetEventProperties,
) -> Result<GetEventPropertiesResponse, transport::Error> {
    transport::request(transport, request)
}

pub fn set_synchronization_point<T: Transport>(
    transport: &T,
    request: &SetSynchronizationPoint,
) -> Result<SetSynchronizationPointResponse, transport::Error> {
    transport::request(transport, request)
}
