use xml::name::OwnedName;
use xml::reader::{ParserConfig, XmlEvent};

use super::{
    CapturedRequest, OnvifDeviceMedia, OnvifMediaProfile, Shared, subscriptions,
    wire::BODY_BYTES_MAX,
};
use crate::Reply;

pub(super) const SOAP: &str = "http://www.w3.org/2003/05/soap-envelope";
pub(super) const DEVICE: &str = "http://www.onvif.org/ver10/device/wsdl";
pub(super) const MEDIA: &str = "http://www.onvif.org/ver10/media/wsdl";
pub(super) const EVENTS: &str = "http://www.onvif.org/ver10/events/wsdl";
pub(super) const WSNT: &str = "http://docs.oasis-open.org/wsn/b-2";
pub(super) const VENDOR: &str = "urn:test-hikvision:onvif";

pub(super) struct Element {
    name: OwnedName,
    pub(super) text: String,
    pub(super) children: Vec<Self>,
}

impl Element {
    pub(super) fn parse(bytes: &[u8]) -> anyhow::Result<Self> {
        anyhow::ensure!(
            bytes.len() <= BODY_BYTES_MAX,
            "fake ONVIF XML byte limit exceeded"
        );
        let parser = ParserConfig::new()
            .max_name_length(256)
            .max_attributes(32)
            .max_attribute_length(4096)
            .max_data_length(BODY_BYTES_MAX)
            .max_entity_expansion_length(0)
            .max_entity_expansion_depth(0)
            .allow_multiple_root_elements(false)
            .create_reader(bytes);
        let mut stack: Vec<Self> = Vec::with_capacity(16);
        let mut root = None;
        let mut nodes = 0;
        for (count, event) in parser.into_iter().enumerate() {
            anyhow::ensure!(count < 16_384, "fake ONVIF XML event limit exceeded");
            match event? {
                XmlEvent::StartElement { name, .. } => {
                    anyhow::ensure!(
                        stack.len() < 16 && nodes < 4096,
                        "fake ONVIF XML tree limit exceeded"
                    );
                    nodes += 1;
                    stack.push(Self {
                        name,
                        text: String::new(),
                        children: Vec::new(),
                    });
                }
                XmlEvent::Characters(text) | XmlEvent::CData(text) | XmlEvent::Whitespace(text) => {
                    if let Some(node) = stack.last_mut() {
                        node.text.push_str(&text);
                    }
                }
                XmlEvent::EndElement { .. } => {
                    let node = stack.pop().expect("XML parser pairs element boundaries");
                    if let Some(parent) = stack.last_mut() {
                        parent.children.push(node);
                    } else {
                        anyhow::ensure!(
                            root.replace(node).is_none(),
                            "multiple fake ONVIF XML roots"
                        );
                    }
                }
                _ => {}
            }
        }
        root.ok_or_else(|| anyhow::anyhow!("missing fake ONVIF XML root"))
    }

    pub(super) fn is(&self, namespace: &str, local_name: &str) -> bool {
        self.name.namespace.as_deref() == Some(namespace) && self.name.local_name == local_name
    }

    pub(super) fn child(&self, namespace: &str, local_name: &str) -> anyhow::Result<&Self> {
        let mut children = self
            .children
            .iter()
            .filter(|child| child.is(namespace, local_name));
        let child = children
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing fake ONVIF XML field"))?;
        anyhow::ensure!(children.next().is_none(), "duplicate fake ONVIF XML field");
        Ok(child)
    }

    pub(super) fn operation(&self) -> anyhow::Result<&Self> {
        anyhow::ensure!(self.is(SOAP, "Envelope"), "invalid SOAP envelope namespace");
        let body = self.child(SOAP, "Body")?;
        anyhow::ensure!(
            body.children.len() == 1 && body.text.trim().is_empty(),
            "invalid SOAP body"
        );
        anyhow::ensure!(
            self.children
                .iter()
                .filter(|child| child.is(SOAP, "Header"))
                .count()
                <= 1,
            "duplicate SOAP header"
        );
        Ok(&body.children[0])
    }
}

pub(super) fn route(request: &CapturedRequest, shared: &Shared) -> Reply {
    let Ok(document) = Element::parse(&request.body) else {
        return fault("ter:InvalidArgVal", "Invalid SOAP request", "");
    };
    let Ok(operation) = document.operation() else {
        return fault("ter:InvalidArgVal", "Invalid SOAP request", "");
    };
    if request.target == "/onvif/device_service" {
        if operation.is(DEVICE, "GetServices") {
            return services(shared);
        }
        if let Some(media) = &shared.config.device_media {
            if operation.is(DEVICE, "GetDeviceInformation") {
                return device_information(media);
            }
            if operation.is(DEVICE, "GetHostname") {
                return reply(
                    "<tds:GetHostnameResponse><tds:HostnameInformation><tt:FromDHCP>false</tt:FromDHCP><tt:Name>fake-camera</tt:Name></tds:HostnameInformation></tds:GetHostnameResponse>",
                );
            }
            if operation.is(DEVICE, "GetScopes") {
                return reply(
                    "<tds:GetScopesResponse><tds:Scopes><tt:ScopeDef>Fixed</tt:ScopeDef><tt:ScopeItem>onvif://www.onvif.org/name/fake-camera</tt:ScopeItem></tds:Scopes></tds:GetScopesResponse>",
                );
            }
        }
    }
    if request.target == "/onvif/media_service"
        && let Some(media) = &shared.config.device_media
    {
        if operation.is(MEDIA, "GetProfiles") {
            return profiles(media);
        }
        if operation.is(MEDIA, "GetStreamUri") {
            return stream_uri(media, &request.body);
        }
        if operation.is(MEDIA, "GetSnapshotUri") {
            return snapshot_uri(shared);
        }
    }
    if request.target == "/onvif/events_service" {
        if operation.is(EVENTS, "GetServiceCapabilities") {
            return capabilities();
        }
        if operation.is(EVENTS, "GetEventProperties") {
            return properties(shared.config.tapo_smart_events);
        }
        if operation.is(EVENTS, "CreatePullPointSubscription") {
            return subscriptions::create(operation, shared);
        }
    }
    if request.target.starts_with("/onvif/subscription?") {
        return subscriptions::route(&document, operation, &request.target, shared);
    }
    fault(
        "ter:ActionNotSupported",
        "Unsupported fixture operation",
        "",
    )
}

pub(super) fn envelope(body: &str) -> String {
    format!(
        r#"<s:Envelope xmlns:s="{SOAP}" xmlns:tds="{DEVICE}" xmlns:trt="{MEDIA}" xmlns:tev="{EVENTS}"
        xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:ter="http://www.onvif.org/ver10/error"
        xmlns:wsnt="{WSNT}" xmlns:v="{VENDOR}" xmlns:wsa="http://www.w3.org/2005/08/addressing"
        xmlns:wsrf-r="http://docs.oasis-open.org/wsrf/r-2" xmlns:wstop="http://docs.oasis-open.org/wsn/t-1"
        xmlns:tns1="http://www.onvif.org/ver10/topics" xmlns:xs="http://www.w3.org/2001/XMLSchema">
        <s:Body>{body}</s:Body></s:Envelope>"#
    )
}

pub(super) fn reply(body: &str) -> Reply {
    Reply::http(200, "application/soap+xml; charset=utf-8", envelope(body))
}

pub(super) fn fault(code: &str, reason: &str, detail: &str) -> Reply {
    let code = xml::escape::escape_str_pcdata(code);
    let reason = xml::escape::escape_str_pcdata(reason);
    let body = envelope(&format!(
        r#"<s:Fault><s:Code><s:Value>s:Sender</s:Value>
        <s:Subcode><s:Value>{code}</s:Value></s:Subcode></s:Code>
        <s:Reason><s:Text xml:lang="en">{reason}</s:Text></s:Reason>
        <s:Detail>{detail}</s:Detail></s:Fault>"#
    ));
    Reply::http(500, "application/soap+xml; charset=utf-8", body)
}

fn services(shared: &Shared) -> Reply {
    let advertised = shared.advertised_origin();
    let origin = xml::escape::escape_str_pcdata(&advertised);
    reply(&format!(
        r#"<tds:GetServicesResponse>
        <tds:Service><tds:Namespace>{EVENTS}</tds:Namespace>
        <tds:XAddr>{origin}/onvif/events_service</tds:XAddr>
        <tds:Version><tt:Major>2</tt:Major><tt:Minor>0</tt:Minor></tds:Version></tds:Service>
        <tds:Service><tds:Namespace>{MEDIA}</tds:Namespace>
        <tds:XAddr>{origin}/onvif/media_service</tds:XAddr>
        <tds:Version><tt:Major>2</tt:Major><tt:Minor>0</tt:Minor></tds:Version></tds:Service>
        </tds:GetServicesResponse>"#
    ))
}

fn device_information(media: &OnvifDeviceMedia) -> Reply {
    let manufacturer = xml::escape::escape_str_pcdata(&media.manufacturer);
    let model = xml::escape::escape_str_pcdata(&media.model);
    let firmware = xml::escape::escape_str_pcdata(&media.firmware);
    let serial = xml::escape::escape_str_pcdata(&media.serial);
    reply(&format!(
        "<tds:GetDeviceInformationResponse><tds:Manufacturer>{manufacturer}</tds:Manufacturer><tds:Model>{model}</tds:Model><tds:FirmwareVersion>{firmware}</tds:FirmwareVersion><tds:SerialNumber>{serial}</tds:SerialNumber><tds:HardwareId>fake-camera</tds:HardwareId></tds:GetDeviceInformationResponse>"
    ))
}

fn profiles(media: &OnvifDeviceMedia) -> Reply {
    reply(&format!(
        "<trt:GetProfilesResponse>{}{}</trt:GetProfilesResponse>",
        profile_xml(&media.main),
        profile_xml(&media.sub),
    ))
}

fn profile_xml(profile: &OnvifMediaProfile) -> String {
    let token = xml::escape::escape_str_attribute(&profile.token);
    let name = xml::escape::escape_str_pcdata(&profile.name);
    let encoding = xml::escape::escape_str_pcdata(&profile.encoding);
    let h264 = if profile.encoding == "H264" {
        "<tt:H264><tt:GovLength>30</tt:GovLength><tt:H264Profile>Baseline</tt:H264Profile></tt:H264>"
    } else {
        ""
    };
    format!(
        "<trt:Profiles token=\"{token}\"><tt:Name>{name}</tt:Name><tt:VideoSourceConfiguration token=\"source-1\"><tt:Name>VideoSource</tt:Name><tt:UseCount>2</tt:UseCount><tt:SourceToken>source-1</tt:SourceToken><tt:Bounds x=\"0\" y=\"0\" width=\"{}\" height=\"{}\"/></tt:VideoSourceConfiguration><tt:VideoEncoderConfiguration token=\"{token}-video\"><tt:Name>{name} Video</tt:Name><tt:UseCount>1</tt:UseCount><tt:Encoding>{encoding}</tt:Encoding><tt:Resolution><tt:Width>{}</tt:Width><tt:Height>{}</tt:Height></tt:Resolution><tt:Quality>5</tt:Quality><tt:RateControl><tt:FrameRateLimit>{}</tt:FrameRateLimit><tt:EncodingInterval>1</tt:EncodingInterval><tt:BitrateLimit>4096</tt:BitrateLimit></tt:RateControl>{h264}<tt:Multicast><tt:Address><tt:Type>IPv4</tt:Type><tt:IPv4Address>0.0.0.0</tt:IPv4Address></tt:Address><tt:Port>0</tt:Port><tt:TTL>0</tt:TTL><tt:AutoStart>false</tt:AutoStart></tt:Multicast><tt:SessionTimeout>PT0S</tt:SessionTimeout></tt:VideoEncoderConfiguration></trt:Profiles>",
        profile.width, profile.height, profile.width, profile.height, profile.fps,
    )
}

fn stream_uri(media: &OnvifDeviceMedia, body: &[u8]) -> Reply {
    let body_text = String::from_utf8_lossy(body);
    let uri = if body_text.contains(&media.sub.token) {
        &media.sub.stream_url
    } else {
        &media.main.stream_url
    };
    let uri = xml::escape::escape_str_pcdata(uri);
    reply(&format!(
        "<trt:GetStreamUriResponse><trt:MediaUri><tt:Uri>{uri}</tt:Uri><tt:InvalidAfterConnect>false</tt:InvalidAfterConnect><tt:InvalidAfterReboot>false</tt:InvalidAfterReboot><tt:Timeout>PT0S</tt:Timeout></trt:MediaUri></trt:GetStreamUriResponse>"
    ))
}

fn snapshot_uri(shared: &Shared) -> Reply {
    let advertised = shared.advertised_origin();
    let origin = xml::escape::escape_str_pcdata(&advertised);
    reply(&format!(
        "<trt:GetSnapshotUriResponse><trt:MediaUri><tt:Uri>{origin}/onvif/snapshot.jpg</tt:Uri><tt:InvalidAfterConnect>false</tt:InvalidAfterConnect><tt:InvalidAfterReboot>false</tt:InvalidAfterReboot><tt:Timeout>PT0S</tt:Timeout></trt:MediaUri></trt:GetSnapshotUriResponse>"
    ))
}

fn capabilities() -> Reply {
    reply(
        r#"<tev:GetServiceCapabilitiesResponse><tev:Capabilities
        WSSubscriptionPolicySupport="false" WSPausableSubscriptionManagerInterfaceSupport="false"
        MaxNotificationProducers="1" MaxPullPoints="1" PersistentNotificationStorage="false"/>
        </tev:GetServiceCapabilitiesResponse>"#,
    )
}

fn properties(tapo_smart_events: bool) -> Reply {
    let motion_alarm = property("MotionAlarm", "State");
    let tamper = property("Tamper", "State");
    let motion = property("Motion", "IsMotion");
    let person = property("Person", "State");
    let vehicle = property("Vehicle", "State");
    let tapo_topics = if tapo_smart_events {
        let smart = property("TPSmartEvent", "State");
        let people = property("People", "IsPeople");
        format!(
            "<tns1:TPSmartEventDetector>{smart}</tns1:TPSmartEventDetector><tns1:PeopleDetector>{people}</tns1:PeopleDetector>"
        )
    } else {
        String::new()
    };
    reply(&format!(
        r#"<tev:GetEventPropertiesResponse>
        <tev:TopicNamespaceLocation>http://www.onvif.org/onvif/ver10/topics/topicns.xml</tev:TopicNamespaceLocation>
        <wsnt:FixedTopicSet>true</wsnt:FixedTopicSet><wstop:TopicSet>
        <tns1:VideoSource>{motion_alarm}{tamper}</tns1:VideoSource>
        <tns1:RuleEngine><tns1:CellMotionDetector>{motion}</tns1:CellMotionDetector>
        <tns1:ObjectDetector>{person}{vehicle}</tns1:ObjectDetector>{tapo_topics}</tns1:RuleEngine></wstop:TopicSet>
        <wsnt:TopicExpressionDialect>http://docs.oasis-open.org/wsn/t-1/TopicExpression/Concrete</wsnt:TopicExpressionDialect>
        <wsnt:TopicExpressionDialect>http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet</wsnt:TopicExpressionDialect>
        <tev:MessageContentFilterDialect/>
        <tev:MessageContentSchemaLocation>http://www.onvif.org/ver10/schema/onvif.xsd</tev:MessageContentSchemaLocation>
        </tev:GetEventPropertiesResponse>"#
    ))
}

fn property(name: &str, data_name: &str) -> String {
    format!(
        r#"<tns1:{name} wstop:topic="true"><tt:MessageDescription IsProperty="true">
        <tt:Source><tt:SimpleItemDescription Name="VideoSourceConfigurationToken" Type="tt:ReferenceToken"/></tt:Source>
        <tt:Data><tt:SimpleItemDescription Name="{data_name}" Type="xs:boolean"/></tt:Data>
        </tt:MessageDescription></tns1:{name}>"#
    )
}
