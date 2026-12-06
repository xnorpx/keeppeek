use isapi::management::{CallbackHost, DeviceInfo, Motion, ResponseStatus, Stream, Time};
use isapi::{Method, Ptz};

#[test]
fn typed_queries_validate_the_resource_root_and_device_status() {
    let query = DeviceInfo::query().unwrap();
    assert_eq!(query.request().resource(), "/ISAPI/System/deviceInfo");
    let info = query.parse("application/xml", b"<DeviceInfo><deviceName>Gate</deviceName><model>I91ET</model><serialNumber>TEST</serialNumber><firmwareVersion>V5.8.10</firmwareVersion></DeviceInfo>").unwrap();
    assert_eq!(info.model(), "I91ET");
    assert_eq!(info.hardware_version(), None);
    assert_eq!(info.mac_address(), None);
    assert_eq!(info.manufacturer(), None);
    let full = query.parse("application/xml", b"<DeviceInfo><deviceName>Gate</deviceName><model>I91ET</model><serialNumber>TEST</serialNumber><firmwareVersion>V5.8.10</firmwareVersion><hardwareVersion>0x0</hardwareVersion><macAddress>aa:bb:cc:dd:ee:ff</macAddress><manufacturer>ANNKE</manufacturer></DeviceInfo>").unwrap();
    assert_eq!(full.hardware_version(), Some("0x0"));
    assert_eq!(full.mac_address(), Some("aa:bb:cc:dd:ee:ff"));
    assert_eq!(full.manufacturer(), Some("ANNKE"));
    assert!(
        query
            .parse("application/xml", b"<Other><model>I91ET</model></Other>")
            .is_err()
    );
    let rejected = b"<ResponseStatus xmlns=\"http://www.std-cgi.org/ver20/XMLSchema\"><statusCode>4</statusCode><subStatusCode>notSupport</subStatusCode></ResponseStatus>";
    assert_eq!(
        query
            .parse("application/xml", rejected)
            .unwrap_err()
            .device_status(),
        Some(4)
    );
    let reboot = ResponseStatus::parse(
        "application/json",
        br#"{"statusCode":7,"subStatusCode":"rebootRequired"}"#,
    )
    .unwrap();
    assert!(reboot.success());
    assert!(reboot.reboot_required());
}

#[test]
fn configuration_updates_preserve_unknown_fields_and_validate_numeric_ranges() {
    let query = Motion::query(1).unwrap();
    let mut motion = query.parse("application/xml", b"<MotionDetection xmlns=\"http://www.hikvision.com/ver20/XMLSchema\"><enabled>true</enabled><sensitivityLevel>60</sensitivityLevel><MotionDetectionLayout><regionName>unchanged</regionName></MotionDetectionLayout><Extension mode=\"keep\">value</Extension></MotionDetection>").unwrap();
    motion.set_enabled(false).unwrap();
    motion.set_sensitivity(55).unwrap();
    assert!(motion.set_sensitivity(101).is_err());
    let request = motion.update(1).unwrap();
    assert_eq!(request.method(), Method::Put);
    assert_eq!(
        request.resource(),
        "/ISAPI/System/Video/inputs/channels/1/motionDetection"
    );
    let text = std::str::from_utf8(request.body()).unwrap();
    assert!(text.contains("<enabled>false</enabled>"));
    assert!(text.contains("mode=\"keep\""));
    assert!(text.contains("regionName"));
    let roundtrip = query.parse("application/xml", request.body()).unwrap();
    assert!(!roundtrip.enabled());
    assert_eq!(roundtrip.sensitivity(), Some(55));
    assert!(Stream::query(0).is_err());
    assert!(
        Time::query()
            .unwrap()
            .parse(
                "application/xml",
                b"<Time><timeMode>invalid</timeMode></Time>"
            )
            .is_err()
    );
}

#[test]
fn callback_management_serializes_credentials_without_debug_disclosure() {
    let host = CallbackHost::new(
        2,
        "https://192.0.2.10:9443/camera",
        "camera-receiver",
        "test-only-secret",
    )
    .unwrap();
    let create = host.create().unwrap();
    assert_eq!(create.method(), Method::Post);
    assert_eq!(create.resource(), "/ISAPI/Event/notification/httpHosts");
    assert!(
        std::str::from_utf8(create.body())
            .unwrap()
            .contains("MD5digest")
    );
    assert!(!format!("{host:?}").contains("test-only-secret"));
    assert_eq!(
        host.update().unwrap().resource(),
        "/ISAPI/Event/notification/httpHosts/2"
    );
    assert_eq!(CallbackHost::delete(2).unwrap().method(), Method::Delete);
    assert_eq!(CallbackHost::test(2).unwrap().method(), Method::Post);
    assert!(
        CallbackHost::new(
            1,
            "https://user:password@example.test/callback",
            "receiver",
            "test-only-secret"
        )
        .is_err()
    );
}

#[test]
fn ptz_operations_are_explicit_and_bound_axes_channels_and_presets() {
    let velocity = Ptz::new(10, -20, 0).unwrap();
    assert_eq!(
        velocity.continuous(1).unwrap().resource(),
        "/ISAPI/PTZCtrl/channels/1/continuous"
    );
    assert_eq!(
        Ptz::absolute(1, 900, 1800, 20).unwrap().method(),
        Method::Put
    );
    assert!(Ptz::absolute(1, 901, 3601, 0).is_err());
    assert_eq!(
        Ptz::goto_preset(1, 3).unwrap().resource(),
        "/ISAPI/PTZCtrl/channels/1/presets/3/goto"
    );
    assert!(Ptz::goto_preset(0, 3).is_err());
}

#[test]
fn capability_queries_expose_device_limits_and_list_queries_preserve_channel_identity() {
    use isapi::management::{Capabilities, Endpoint, Preset, PtzStatus, Rule, RuleKind};
    let query = Capabilities::query(Endpoint::CallbackHosts).unwrap();
    assert_eq!(
        query.request().resource(),
        "/ISAPI/Event/notification/httpHosts/capabilities"
    );
    let capabilities = query.parse("application/xml", b"<HttpHostNotificationCap><hostNumber>3</hostNumber><httpAuthenticationMethod opt=\"MD5digest,none\"/><portNo min=\"1\" max=\"65535\"/></HttpHostNotificationCap>").unwrap();
    let auth = capabilities
        .field(&["httpAuthenticationMethod"])
        .unwrap()
        .unwrap();
    assert!(auth.options().iter().any(|value| value == "MD5digest"));
    assert_eq!(
        capabilities.field(&["portNo"]).unwrap().unwrap().maximum(),
        Some(65535)
    );
    let hosts = CallbackHost::list().unwrap().parse("application/xml", b"<HttpHostNotificationList><HttpHostNotification><id>1</id><url>http://192.0.2.10/camera</url><httpAuthenticationMethod>MD5digest</httpAuthenticationMethod></HttpHostNotification></HttpHostNotificationList>").unwrap();
    assert_eq!(hosts[0].id(), 1);
    let streams = Stream::list().unwrap().parse("application/xml", b"<StreamingChannelList><StreamingChannel><id>101</id></StreamingChannel><StreamingChannel><id>102</id></StreamingChannel></StreamingChannelList>").unwrap();
    assert_eq!(
        streams.iter().map(Stream::id).collect::<Vec<_>>(),
        [101, 102]
    );
    let status = PtzStatus::query(1).unwrap().parse("application/xml", b"<PTZStatus><AbsoluteHigh><elevation>900</elevation><azimuth>1800</azimuth><absoluteZoom>20</absoluteZoom></AbsoluteHigh></PTZStatus>").unwrap();
    assert_eq!(status.azimuth(), Some(1800));
    let preset = Preset::new(3, "Gate & drive").unwrap();
    assert!(
        std::str::from_utf8(preset.store(1).unwrap().body())
            .unwrap()
            .contains("&amp;")
    );
    let mut rule = Rule::query(RuleKind::Line, 1).unwrap().parse("application/xml", b"<LineDetection><enabled>true</enabled><LineItemList><LineItem><id>4</id></LineItem></LineItemList></LineDetection>").unwrap();
    rule.set_enabled(false).unwrap();
    assert_eq!(
        rule.update(1).unwrap().resource(),
        "/ISAPI/Smart/LineDetection/1"
    );
}

#[test]
fn ptz_capabilities_use_reported_spaces_and_preset_capacity() {
    use isapi::management::PtzCapabilities;
    let query = PtzCapabilities::query(1).unwrap();
    let capabilities = query.parse("application/xml", b"<PTZChanelCap><ContinuousZoomSpace><ZRange><Min>-100</Min><Max>100</Max></ZRange></ContinuousZoomSpace><homePostionSupport>false</homePostionSupport><maxPresetNum>0</maxPresetNum></PTZChanelCap>").unwrap();
    assert!(!capabilities.continuous_pan_tilt());
    assert!(capabilities.continuous_zoom());
    assert_eq!(capabilities.max_presets(), 0);
    assert!(
        query
            .parse(
                "application/xml",
                b"<Capabilities><enabled>true</enabled></Capabilities>"
            )
            .is_err()
    );
    assert!(query.parse("application/xml", b"<PTZChanelCap><ContinuousPanTiltSpace/><maxPresetNum>-1</maxPresetNum></PTZChanelCap>").is_err());
}

#[test]
fn motion_detection_2_0_layout_grid_targets_and_vmd_trigger_roundtrip() {
    use isapi::management::EventTrigger;

    let annke_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<MotionDetection version="2.0" xmlns="http://www.std-cgi.com/ver20/XMLSchema">
<enabled>true</enabled>
<enableHighlight>true</enableHighlight>
<samplingInterval>2</samplingInterval>
<regionType>grid</regionType>
<Grid><rowGranularity>15</rowGranularity><columnGranularity>22</columnGranularity></Grid>
<MotionDetectionLayout version="2.0" xmlns="http://www.std-cgi.com/ver20/XMLSchema">
<sensitivityLevel>60</sensitivityLevel>
<layout><gridMap>fffffcfffffcf8007cf0007ce0000cc00004800000000000000000000000000000000000000000000000000000</gridMap></layout>
<targetType>human</targetType>
</MotionDetectionLayout>
</MotionDetection>"#;

    let query = Motion::query(1).unwrap();
    let mut motion = query.parse("application/xml", annke_xml).unwrap();
    assert!(motion.enabled());
    assert_eq!(motion.sensitivity(), Some(60));
    assert_eq!(motion.target_types(), Some(&["human".to_owned()][..]));
    let grid = motion.grid().unwrap();
    assert_eq!(grid.rows(), 15);
    assert_eq!(grid.columns(), 22);
    assert_eq!(grid.total_cells(), 330);
    assert_eq!(grid.active_cells(), 72);

    motion.set_sensitivity(80).unwrap();
    motion.set_target_types(&[]).unwrap();
    motion.set_full_grid().unwrap();
    assert!(motion.set_target_types(&["INVALID"]).is_err());

    let request = motion.update(1).unwrap();
    let body = std::str::from_utf8(request.body()).unwrap();
    assert!(body.contains("<enableHighlight>true</enableHighlight>"));
    assert!(body.contains("<samplingInterval>2</samplingInterval>"));
    assert!(body.contains(&"fffffc".repeat(15)));

    let reparsed = query.parse("application/xml", request.body()).unwrap();
    assert_eq!(reparsed.sensitivity(), Some(80));
    assert_eq!(reparsed.target_types(), Some(&[][..]));
    assert_eq!(reparsed.grid().unwrap().active_cells(), 330);

    let trigger_with_center = br#"<?xml version="1.0" encoding="UTF-8"?>
<EventTrigger version="2.0" xmlns="http://www.std-cgi.com/ver20/XMLSchema">
<id>VMD-1</id>
<EventTriggerNotificationList>
<EventTriggerNotification><id>center</id><notificationMethod>center</notificationMethod><notificationRecurrence>beginning</notificationRecurrence></EventTriggerNotification>
</EventTriggerNotificationList>
</EventTrigger>"#;
    let trigger_query = EventTrigger::vmd(1).unwrap();
    let mut has_center = trigger_query
        .parse("application/xml", trigger_with_center)
        .unwrap();
    assert!(has_center.notifies_center());
    assert!(!has_center.ensure_notify_center().unwrap());

    let trigger_without_center = br#"<?xml version="1.0" encoding="UTF-8"?>
<EventTrigger version="2.0" xmlns="http://www.std-cgi.com/ver20/XMLSchema">
<id>VMD-1</id>
<EventTriggerNotificationList>
<EventTriggerNotification><id>record-1</id><notificationMethod>record</notificationMethod><notificationRecurrence>beginning</notificationRecurrence></EventTriggerNotification>
</EventTriggerNotificationList>
</EventTrigger>"#;
    let mut missing_center = trigger_query
        .parse("application/xml", trigger_without_center)
        .unwrap();
    assert!(!missing_center.notifies_center());
    assert!(missing_center.ensure_notify_center().unwrap());
    let trigger_req = missing_center.update(1).unwrap();
    assert_eq!(trigger_req.resource(), "/ISAPI/Event/triggers/VMD-1");
    let trigger_reparsed = trigger_query
        .parse("application/xml", trigger_req.body())
        .unwrap();
    assert!(trigger_reparsed.notifies_center());
    let reparsed_body = std::str::from_utf8(trigger_req.body()).unwrap();
    assert!(reparsed_body.contains("record-1"));
}

#[test]
fn motion_grid_and_event_trigger_edge_cases() {
    use isapi::management::EventTrigger;

    // Channel bounds: reject 0, allow NVR channel >= 5, and create missing notification list.
    assert!(EventTrigger::vmd(0).is_err());
    let ch8 = EventTrigger::vmd(8).unwrap();
    assert_eq!(ch8.request().resource(), "/ISAPI/Event/triggers/VMD-8");
    let mut no_container = ch8
        .parse(
            "application/xml",
            b"<EventTrigger version=\"2.0\" xmlns=\"http://www.std-cgi.com/ver20/XMLSchema\"><id>VMD-8</id></EventTrigger>",
        )
        .unwrap();
    assert!(!no_container.notifies_center());
    assert!(no_container.ensure_notify_center().unwrap());
    let update_req = no_container.update(8).unwrap();
    assert_eq!(update_req.resource(), "/ISAPI/Event/triggers/VMD-8");
    assert!(no_container.update(0).is_err());
    assert!(
        ch8.parse("application/xml", update_req.body())
            .unwrap()
            .notifies_center()
    );

    // Byte-aligned grid (8x16) and masking of unused low bits when columns % 8 != 0 (1x1 -> 0x80 vs 0x7f).
    let query = Motion::query(1).unwrap();
    let aligned = query
        .parse(
            "application/xml",
            br#"<MotionDetection xmlns="http://www.std-cgi.com/ver20/XMLSchema">
                <enabled>true</enabled>
                <Grid><rowGranularity>2</rowGranularity><columnGranularity>16</columnGranularity></Grid>
                <MotionDetectionLayout><layout><gridMap>ffff0001</gridMap></layout></MotionDetectionLayout>
            </MotionDetection>"#,
        )
        .unwrap();
    let grid = aligned.grid().unwrap();
    assert_eq!(grid.active_cells(), 17);
    assert_eq!(grid.total_cells(), 32);

    // For 1 row x 2 columns, only top 2 MSBs (0xc0) count; trailing low 6 bits (0x3f) are ignored.
    let masked = query
        .parse(
            "application/xml",
            br#"<MotionDetection xmlns="http://www.std-cgi.com/ver20/XMLSchema">
                <enabled>true</enabled>
                <Grid><rowGranularity>1</rowGranularity><columnGranularity>2</columnGranularity></Grid>
                <MotionDetectionLayout><layout><gridMap>ff</gridMap></layout></MotionDetectionLayout>
            </MotionDetection>"#,
        )
        .unwrap();
    assert_eq!(masked.grid().unwrap().active_cells(), 2);
    assert_eq!(masked.grid().unwrap().total_cells(), 2);

    // Reject malformed hex, wrong length, and out-of-bounds dimensions (> 64).
    for bad in [
        b"<MotionDetection xmlns=\"http://www.std-cgi.com/ver20/XMLSchema\"><enabled>true</enabled><Grid><rowGranularity>1</rowGranularity><columnGranularity>8</columnGranularity></Grid><MotionDetectionLayout><layout><gridMap>zz</gridMap></layout></MotionDetectionLayout></MotionDetection>".as_slice(),
        b"<MotionDetection xmlns=\"http://www.std-cgi.com/ver20/XMLSchema\"><enabled>true</enabled><Grid><rowGranularity>2</rowGranularity><columnGranularity>8</columnGranularity></Grid><MotionDetectionLayout><layout><gridMap>ff</gridMap></layout></MotionDetectionLayout></MotionDetection>".as_slice(),
        b"<MotionDetection xmlns=\"http://www.std-cgi.com/ver20/XMLSchema\"><enabled>true</enabled><Grid><rowGranularity>65</rowGranularity><columnGranularity>8</columnGranularity></Grid><MotionDetectionLayout><layout><gridMap/></layout></MotionDetectionLayout></MotionDetection>".as_slice(),
        b"<MotionDetection xmlns=\"http://www.std-cgi.com/ver20/XMLSchema\"><enabled>true</enabled><Grid><rowGranularity>1</rowGranularity><columnGranularity>65</columnGranularity></Grid><MotionDetectionLayout><layout><gridMap/></layout></MotionDetectionLayout></MotionDetection>".as_slice(),
    ] {
        assert!(query.parse("application/xml", bad).is_err());
    }
}

#[test]
fn stream_gov_length_and_key_frame_interval_roundtrip() {
    let query = Stream::query(101).unwrap();
    let annke_xml =
        br#"<StreamingChannel version="2.0" xmlns="http://www.std-cgi.com/ver20/XMLSchema">
        <id>101</id>
        <Video>
            <videoCodecType>H.265</videoCodecType>
            <videoResolutionWidth>4096</videoResolutionWidth>
            <videoResolutionHeight>1860</videoResolutionHeight>
            <constantBitRate>12288</constantBitRate>
            <maxFrameRate>2000</maxFrameRate>
            <keyFrameInterval>2500</keyFrameInterval>
            <GovLength>50</GovLength>
            <SVC><enabled>false</enabled></SVC>
            <H265Profile>Main</H265Profile>
            <SmartCodec><enabled>false</enabled></SmartCodec>
        </Video>
    </StreamingChannel>"#;
    let mut stream = query.parse("application/xml", annke_xml).unwrap();
    assert_eq!(stream.gov_length().unwrap(), Some(50));
    assert_eq!(stream.key_frame_interval_ms().unwrap(), Some(2500));
    assert_eq!(stream.frame_rate_hundredths().unwrap(), Some(2000));

    assert!(stream.set_gov_length(0).unwrap_err().is_invalid_input());
    assert!(stream.set_gov_length(1001).unwrap_err().is_invalid_input());

    stream.set_gov_length(20).unwrap();
    assert_eq!(stream.gov_length().unwrap(), Some(20));
    assert_eq!(stream.key_frame_interval_ms().unwrap(), Some(1000));
    let req = stream.update().unwrap();
    let body = std::str::from_utf8(req.body()).unwrap();
    assert!(body.contains("<GovLength>20</GovLength>"));
    assert!(body.contains("<keyFrameInterval>1000</keyFrameInterval>"));
    assert!(body.contains("<SVC><enabled>false</enabled></SVC>"));
    assert!(body.contains("<H265Profile>Main</H265Profile>"));
    assert!(body.contains("<SmartCodec><enabled>false</enabled></SmartCodec>"));

    // Stream without keyFrameInterval does not synthesize one when updating GovLength.
    let no_kfi_xml = br#"<StreamingChannel xmlns="http://www.isapi.org/ver20/XMLSchema">
        <id>102</id>
        <Video><maxFrameRate>1500</maxFrameRate><GovLength>50</GovLength></Video>
    </StreamingChannel>"#;
    let mut no_kfi = Stream::query(102)
        .unwrap()
        .parse("application/xml", no_kfi_xml)
        .unwrap();
    no_kfi.set_gov_length(15).unwrap();
    assert_eq!(no_kfi.gov_length().unwrap(), Some(15));
    assert_eq!(no_kfi.key_frame_interval_ms().unwrap(), None);

    // set_video keeps keyFrameInterval synchronized when GovLength > 0, and leaves it untouched when 0.
    let mut video_sync = query.parse("application/xml", annke_xml).unwrap();
    video_sync.set_video(1920, 1080, 4096, 1000).unwrap();
    assert_eq!(video_sync.gov_length().unwrap(), Some(50));
    assert_eq!(video_sync.key_frame_interval_ms().unwrap(), Some(5000));

    let zero_gov_xml = br#"<StreamingChannel xmlns="http://www.isapi.org/ver20/XMLSchema">
        <id>103</id>
        <Video>
            <videoResolutionWidth>1280</videoResolutionWidth>
            <videoResolutionHeight>720</videoResolutionHeight>
            <constantBitRate>1024</constantBitRate>
            <maxFrameRate>1500</maxFrameRate>
            <keyFrameInterval>2000</keyFrameInterval>
            <GovLength>0</GovLength>
        </Video>
    </StreamingChannel>"#;
    let mut zero_gov = Stream::query(103)
        .unwrap()
        .parse("application/xml", zero_gov_xml)
        .unwrap();
    zero_gov.set_video(1280, 720, 1024, 1000).unwrap();
    assert_eq!(zero_gov.key_frame_interval_ms().unwrap(), Some(2000));

    let not_activated = isapi::management::ResponseStatus::parse(
        "application/xml",
        br#"<ResponseStatus xmlns="http://www.isapi.org/ver20/XMLSchema"><statusCode>4</statusCode><subStatusCode>notActivated</subStatusCode></ResponseStatus>"#,
    )
    .unwrap();
    assert!(not_activated.is_not_activated());
    assert!(
        not_activated
            .ensure_success()
            .unwrap_err()
            .is_not_activated()
    );
}
