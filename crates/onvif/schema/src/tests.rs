use super::*;
use crate::{
    onvif as tt,
    transport::{Transport, XmlDeserialize, XmlSerialize},
    xsd::{DateTime, Duration},
};
use std::str::FromStr;
use url::Url;

#[cfg(any(
    feature = "devicemgmt",
    feature = "event",
    feature = "media",
    feature = "ptz"
))]
struct FakeTransport {
    response: String,
}

#[cfg(any(
    feature = "devicemgmt",
    feature = "event",
    feature = "media",
    feature = "ptz"
))]
impl Transport for FakeTransport {
    fn request(&self, _message: &str) -> Result<String, transport::Error> {
        Ok(self.response.clone())
    }
}

#[test]
fn xsd_duration_parses_and_rejects_boundary_inputs() {
    assert_eq!(Duration::from_str(""), Duration::from_str("PT0S"));
    for valid in [
        "PT0S",
        "P2Y6M5DT12H35M30S",
        "P1DT2H",
        "P20M",
        "PT20M",
        "P0Y20M0D",
        "P0Y",
        "-P60D",
        "PT1M30.5S",
    ] {
        assert!(
            Duration::from_str(valid).is_ok(),
            "{valid} must parse cleanly"
        );
    }
    for invalid in [
        "P-20M", "P20MT", "P1YM5D", "P15.5Y", "P1D2H", "1Y2M", "P2M1Y", "P", "PT15.S",
    ] {
        assert!(
            Duration::from_str(invalid).is_err(),
            "{invalid} must fail parsing"
        );
    }
    let parsed = Duration::from_str("PT1M30.5S").unwrap();
    assert_eq!(
        parsed.to_std_duration().unwrap(),
        std::time::Duration::from_millis(90_500)
    );
    assert!(
        Duration::from_str("-PT5S")
            .unwrap()
            .to_std_duration()
            .is_err()
    );
    assert!(
        Duration::from_str("P1M")
            .unwrap()
            .to_std_duration()
            .is_err()
    );
}

#[test]
fn xsd_datetime_handles_optional_timezone_suffix() {
    let without_tz = DateTime::from_str("2020-03-07T04:40:00").unwrap();
    let with_z = DateTime::from_str("2020-03-07T04:40:00Z").unwrap();
    assert_eq!(without_tz, with_z);
    let with_offset = DateTime::from_str("2020-03-07T11:10:00+06:30").unwrap();
    assert_eq!(
        with_offset.to_chrono_datetime().timestamp(),
        with_z.to_chrono_datetime().timestamp()
    );
}

#[test]
fn xml_parser_rejects_doctype_and_excessive_nesting() {
    let dtd = "<!DOCTYPE foo [<!ENTITY xxe 'secret'>]><foo>&xxe;</foo>";
    assert!(soap_envelope::Fault::from_xml(dtd).is_err());

    let deep = format!("{}{}", "<n>".repeat(33), "</n>".repeat(33));
    assert!(soap_envelope::Fault::from_xml(&deep).is_err());
}

#[test]
fn soap_fault_deserializes_subcode_and_authorization_flag() {
    let xml = r#"<?xml version="1.0"?>
        <soapenv:Fault xmlns:soapenv="http://www.w3.org/2003/05/soap-envelope">
            <soapenv:Code>
                <soapenv:Value>env:Sender</soapenv:Value>
                <soapenv:Subcode>
                    <soapenv:Value>ter:NotAuthorized</soapenv:Value>
                </soapenv:Subcode>
            </soapenv:Code>
            <soapenv:Reason>
                <soapenv:Text xml:lang="en">Not authorized</soapenv:Text>
            </soapenv:Reason>
        </soapenv:Fault>"#;
    let fault = soap_envelope::Fault::from_xml(xml).unwrap();
    assert!(fault.is_unauthorized());
    assert_eq!(fault.code.value.0, "env:Sender");
    assert_eq!(
        fault.reason.text,
        vec![soap_envelope::Reasontext { lang: "en".into() }]
    );
}

#[test]
fn ws_discovery_probe_and_probe_matches_round_trip() {
    let probe = ws_discovery::probe::Envelope {
        header: ws_discovery::probe::Header {
            message_id: "uuid:84ede3de-7dec-11d0-c360-f01234567890".into(),
            action: "http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe".into(),
            to: "urn:schemas-xmlsoap-org:ws:2005:04:discovery".into(),
        },
        body: ws_discovery::probe::Body {
            probe: ws_discovery::probe::Probe {
                types: "dn:NetworkVideoTransmitter".into(),
            },
        },
    };
    let encoded = probe.to_xml().unwrap();
    assert!(encoded.contains("<d:Types>dn:NetworkVideoTransmitter</d:Types>"));

    let response = r#"<?xml version="1.0" encoding="UTF-8"?>
        <SOAP-ENV:Envelope
            xmlns:SOAP-ENV="http://www.w3.org/2003/05/soap-envelope"
            xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing"
            xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery">
            <SOAP-ENV:Header>
                <wsa:RelatesTo>uuid:84ede3de-7dec-11d0-c360-F01234567890</wsa:RelatesTo>
            </SOAP-ENV:Header>
            <SOAP-ENV:Body>
                <d:ProbeMatches>
                    <d:ProbeMatch>
                        <wsa:EndpointReference>
                            <wsa:Address>urn:uuid:a1f48ac2</wsa:Address>
                        </wsa:EndpointReference>
                        <d:Types>dn:NetworkVideoTransmitter tds:Device</d:Types>
                        <d:Scopes>
                            onvif://www.onvif.org/hardware/MODEL
                            onvif://www.onvif.org/name/My%20Camera%202000
                        </d:Scopes>
                        <d:XAddrs>http://192.168.1.24/onvif/services</d:XAddrs>
                    </d:ProbeMatch>
                </d:ProbeMatches>
            </SOAP-ENV:Body>
        </SOAP-ENV:Envelope>"#;
    let parsed = ws_discovery::probe_matches::Envelope::from_xml(response).unwrap();
    assert_eq!(
        parsed.header.relates_to,
        "uuid:84ede3de-7dec-11d0-c360-F01234567890"
    );
    let m = &parsed.body.probe_matches.probe_match[0];
    assert_eq!(m.name().as_deref(), Some("My Camera 2000"));
    assert_eq!(m.hardware().as_deref(), Some("MODEL"));
    assert_eq!(m.types(), vec!["NetworkVideoTransmitter", "Device"]);
    assert_eq!(
        m.x_addrs(),
        vec![Url::parse("http://192.168.1.24/onvif/services").unwrap()]
    );
}

#[test]
#[cfg(feature = "devicemgmt")]
fn devicemgmt_operations_parse_expected_fields() {
    let dt_transport = FakeTransport {
        response: r#"
            <tds:GetSystemDateAndTimeResponse
                xmlns:tds="http://www.onvif.org/ver10/device/wsdl"
                xmlns:tt="http://www.onvif.org/ver10/schema">
                <tds:SystemDateAndTime>
                    <tt:DateTimeType>NTP</tt:DateTimeType>
                    <tt:DaylightSavings>false</tt:DaylightSavings>
                    <tt:TimeZone><tt:TZ>PST7PDT</tt:TZ></tt:TimeZone>
                    <tt:UTCDateTime>
                        <tt:Time><tt:Hour>16</tt:Hour><tt:Minute>20</tt:Minute><tt:Second>9</tt:Second></tt:Time>
                        <tt:Date><tt:Year>2019</tt:Year><tt:Month>11</tt:Month><tt:Day>18</tt:Day></tt:Date>
                    </tt:UTCDateTime>
                </tds:SystemDateAndTime>
            </tds:GetSystemDateAndTimeResponse>"#
            .into(),
    };
    let dt = devicemgmt::get_system_date_and_time(&dt_transport, &Default::default())
        .unwrap()
        .system_date_and_time;
    assert_eq!(dt.date_time_type, tt::SetDateTimeType::Ntp);
    assert_eq!(dt.time_zone.unwrap().tz, "PST7PDT");
    assert_eq!(dt.utc_date_time.unwrap().time.second, 9);

    let info_transport = FakeTransport {
        response: r#"
            <tds:GetDeviceInformationResponse xmlns:tds="http://www.onvif.org/ver10/device/wsdl">
                <tds:Manufacturer>Somebody</tds:Manufacturer>
                <tds:Model>IPCamera</tds:Model>
                <tds:FirmwareVersion>1.5</tds:FirmwareVersion>
                <tds:SerialNumber>a12b34</tds:SerialNumber>
                <tds:HardwareId>2.0</tds:HardwareId>
            </tds:GetDeviceInformationResponse>"#
            .into(),
    };
    let info = devicemgmt::get_device_information(&info_transport, &Default::default()).unwrap();
    assert_eq!(info.manufacturer, "Somebody");
    assert_eq!(info.model, "IPCamera");
}

#[test]
#[cfg(feature = "media")]
fn media_profiles_and_encoder_set_round_trip() {
    let profile_transport = FakeTransport {
        response: r#"
            <trt:GetProfilesResponse
                xmlns:trt="http://www.onvif.org/ver10/media/wsdl"
                xmlns:tt="http://www.onvif.org/ver10/schema">
                <trt:Profiles token="a" fixed="true">
                    <tt:Name>TestProfile</tt:Name>
                    <tt:PTZConfiguration token="b">
                        <tt:Name>PTZConfig</tt:Name>
                        <tt:UseCount>1</tt:UseCount>
                        <tt:NodeToken>node1</tt:NodeToken>
                    </tt:PTZConfiguration>
                </trt:Profiles>
            </trt:GetProfilesResponse>"#
            .into(),
    };
    let profiles = media::get_profiles(&profile_transport, &media::GetProfiles {})
        .unwrap()
        .profiles;
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].token.0, "a");
    assert_eq!(profiles[0].fixed, Some(true));
    assert_eq!(profiles[0].ptz_configuration.as_ref().unwrap().token.0, "b");

    let set_req = media::SetVideoEncoderConfiguration {
        configuration: tt::VideoEncoderConfiguration {
            token: tt::ReferenceToken("enc-main".into()),
            name: tt::Name("Main".into()),
            use_count: 1,
            encoding: tt::VideoEncoding::H264,
            resolution: tt::VideoResolution {
                width: 1920,
                height: 1080,
            },
            quality: 4.0,
            rate_control: Some(tt::VideoRateControl {
                frame_rate_limit: 25,
                encoding_interval: 1,
                bitrate_limit: 4096,
            }),
            h264: Some(tt::H264Configuration {
                gov_length: 25,
                h264_profile: tt::H264Profile::Main,
            }),
            session_timeout: Duration::from_str("PT60S").unwrap(),
            ..Default::default()
        },
        force_persistence: true,
    };
    let xml = set_req.to_xml().unwrap();
    assert!(xml.contains(r#"token="enc-main""#));
    assert!(xml.contains("<tt:FrameRateLimit>25</tt:FrameRateLimit>"));
    assert!(xml.contains("<tt:GovLength>25</tt:GovLength>"));
}

#[test]
#[cfg(feature = "ptz")]
fn ptz_requests_and_responses_serialize_cleanly() {
    let move_req = ptz::ContinuousMove {
        profile_token: tt::ReferenceToken("prof-1".into()),
        velocity: tt::Ptzspeed {
            pan_tilt: Some(tt::Vector2D {
                x: 0.5,
                y: -0.25,
                space: None,
            }),
            zoom: None,
        },
        timeout: None,
    };
    let xml = move_req.to_xml().unwrap();
    assert!(xml.contains("<tptz:ProfileToken>prof-1</tptz:ProfileToken>"));
    assert!(xml.contains(r#"<tt:PanTilt x="0.5" y="-0.25"/>"#));
}

#[test]
#[cfg(feature = "event")]
fn event_pullpoint_subscription_parses_endpoint_and_lease() {
    let transport = FakeTransport {
        response: r#"
            <tev:CreatePullPointSubscriptionResponse
                xmlns:tev="http://www.onvif.org/ver10/events/wsdl"
                xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2"
                xmlns:wsa5="http://www.w3.org/2005/08/addressing">
                <tev:SubscriptionReference>
                    <wsa5:Address>http://192.168.88.108/onvif/Subscription?Idx=5</wsa5:Address>
                </tev:SubscriptionReference>
                <wsnt:CurrentTime>2023-09-28T16:01:15Z</wsnt:CurrentTime>
                <wsnt:TerminationTime>2023-09-28T16:11:15Z</wsnt:TerminationTime>
            </tev:CreatePullPointSubscriptionResponse>"#
            .into(),
    };
    let resp = event::create_pull_point_subscription(&transport, &Default::default()).unwrap();
    assert_eq!(
        resp.subscription_reference.address,
        "http://192.168.88.108/onvif/Subscription?Idx=5"
    );
    assert!(resp.subscription_reference.reference_parameters.is_none());
}
