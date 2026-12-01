use std::time::Duration;

use test_dahua::{DeviceProfile, FakeDahua};

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(5)))
        .build()
        .into()
}

fn get(origin: &str, path: &str) -> (u16, String, Vec<u8>) {
    let mut resp = agent().get(&format!("{origin}{path}")).call().unwrap();
    let status = resp.status().as_u16();
    let ctype = resp
        .headers()
        .get("content-type")
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let body = resp.body_mut().read_to_vec().unwrap();
    (status, ctype, body)
}

#[test]
fn empiretech_ipc_t54ir_ze_s3_profile_matches_hardware_and_degrades_ptz_vto() {
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::ipc_t54ir_ze_s3())
        .digest(false)
        .start()
        .unwrap();
    let origin = fake.origin();

    let (status, _, sys_info) = get(&origin, "/cgi-bin/magicBox.cgi?action=getSystemInfo");
    assert_eq!(status, 200);
    let sys_text = String::from_utf8(sys_info).unwrap();
    assert!(sys_text.contains("deviceType=IPC-T54IR-ZE-S3"));

    let (status, _, sw) = get(&origin, "/cgi-bin/magicBox.cgi?action=getSoftwareVersion");
    assert_eq!(status, 200);
    assert!(String::from_utf8(sw).unwrap().contains("3.142.15OG001.0.R"));

    let (status, _, enc) = get(
        &origin,
        "/cgi-bin/configManager.cgi?action=getConfig&name=Encode",
    );
    assert_eq!(status, 200);
    let enc_text = String::from_utf8(enc).unwrap();
    assert!(enc_text.contains("table.Encode[0].MainFormat[0].Video.Compression=H.265"));
    assert!(enc_text.contains("table.Encode[0].MainFormat[0].Video.Resolution=2688x1520"));
    assert!(enc_text.contains("table.Encode[0].MainFormat[0].Video.FPS=30"));
    assert!(enc_text.contains("table.Encode[0].ExtraFormat[0].Video.Compression=H.265"));
    assert!(enc_text.contains("table.Encode[0].ExtraFormat[0].Video.Resolution=704x480"));

    let (status, _, color) = get(
        &origin,
        "/cgi-bin/configManager.cgi?action=getConfig&name=VideoColor",
    );
    assert_eq!(status, 200);
    assert!(
        String::from_utf8(color)
            .unwrap()
            .contains("table.VideoColor[0][0].Brightness=50")
    );

    let (status, _, set_res) = get(
        &origin,
        "/cgi-bin/configManager.cgi?action=setConfig&MotionDetect[0].Enable=false",
    );
    assert_eq!(status, 200);
    assert_eq!(String::from_utf8(set_res).unwrap(), "OK\r\n");
    let writes = fake.config_writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].key(), "MotionDetect[0].Enable");
    assert_eq!(writes[0].value(), "false");

    let (status, _, md) = get(
        &origin,
        "/cgi-bin/configManager.cgi?action=getConfig&name=MotionDetect",
    );
    assert_eq!(status, 200);
    assert!(
        String::from_utf8(md)
            .unwrap()
            .contains("table.MotionDetect[0].Enable=false")
    );

    let (status, ctype, jpeg) = get(&origin, "/cgi-bin/snapshot.cgi?channel=1");
    assert_eq!(status, 200);
    assert_eq!(ctype, "image/jpeg");
    assert!(jpeg.starts_with(&[0xff, 0xd8]));
    assert!(jpeg.ends_with(&[0xff, 0xd9]));
    let decoded = image::load_from_memory_with_format(&jpeg, image::ImageFormat::Jpeg).unwrap();
    assert_eq!(decoded.width(), 320);
    assert_eq!(decoded.height(), 180);

    // No PTZ, no speaker output, no VTO on IPC-T54IR-ZE-S3.
    let (ptz_status, _, _) = get(&origin, "/cgi-bin/ptz.cgi?action=getPresets&channel=1");
    assert_eq!(ptz_status, 400);
    let (vto_status, _, _) = get(&origin, "/cgi-bin/accessControl.cgi?action=openDoor");
    assert_eq!(vto_status, 400);
    let (collect_status, _, collect_body) =
        get(&origin, "/cgi-bin/devAudioOutput.cgi?action=getCollect");
    assert_eq!(collect_status, 200);
    assert!(
        String::from_utf8(collect_body)
            .unwrap()
            .contains("collect=0")
    );
}

#[test]
fn ptz_profile_records_commands_and_serves_presets() {
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::ptz())
        .digest(false)
        .start()
        .unwrap();
    let origin = fake.origin();

    let (status, _, presets) = get(&origin, "/cgi-bin/ptz.cgi?action=getPresets&channel=1");
    assert_eq!(status, 200);
    let text = String::from_utf8(presets).unwrap();
    assert!(text.contains("presets[0].Index=1"));
    assert!(text.contains("presets[0].Name=Home"));
    assert!(text.contains("presets[1].Name=Driveway"));

    let (s1, _, _) = get(
        &origin,
        "/cgi-bin/ptz.cgi?action=start&channel=1&code=Up&arg1=0&arg2=4&arg3=0",
    );
    let (s2, _, _) = get(
        &origin,
        "/cgi-bin/ptz.cgi?action=stop&channel=1&code=Up&arg1=0&arg2=0&arg3=0",
    );
    assert_eq!(s1, 200);
    assert_eq!(s2, 200);

    let cmds = fake.ptz_commands();
    assert_eq!(cmds.len(), 2);
    assert_eq!(cmds[0].action, "start");
    assert_eq!(cmds[0].channel, 1);
    assert_eq!(cmds[0].code, "Up");
    assert_eq!(cmds[0].arg2, 4);
    assert_eq!(cmds[1].action, "stop");

    let (r_status, _, _) = get(&origin, "/cgi-bin/magicBox.cgi?action=reboot");
    assert_eq!(r_status, 200);
    assert_eq!(fake.reboot_count(), 1);

    fake.reset_records();
    assert!(fake.requests().is_empty());
    assert!(fake.ptz_commands().is_empty());
    assert_eq!(fake.reboot_count(), 0);
}

#[test]
fn nvr_profile_exposes_multiple_channels_and_interleaved_events() {
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::nvr(3))
        .digest(false)
        .start()
        .unwrap();
    let origin = fake.origin();

    let (status, _, enc) = get(
        &origin,
        "/cgi-bin/configManager.cgi?action=getConfig&name=Encode",
    );
    assert_eq!(status, 200);
    let text = String::from_utf8(enc).unwrap();
    assert!(text.contains("table.Encode[0].MainFormat[0].VideoEnable=true"));
    assert!(text.contains("table.Encode[1].MainFormat[0].VideoEnable=true"));
    assert!(text.contains("table.Encode[2].MainFormat[0].VideoEnable=true"));

    let (s_ch3, _, _) = get(&origin, "/cgi-bin/snapshot.cgi?channel=3");
    let (s_ch4, _, _) = get(&origin, "/cgi-bin/snapshot.cgi?channel=4");
    assert_eq!(s_ch3, 200);
    assert_eq!(s_ch4, 400);

    let (caps_status, _, caps) = get(
        &origin,
        "/cgi-bin/encode.cgi?action=getConfigCaps&channel=2",
    );
    assert_eq!(caps_status, 200);
    assert!(
        String::from_utf8(caps)
            .unwrap()
            .contains("caps[2].MainFormat[0]")
    );
}

#[test]
fn vto_profile_supports_audio_collect_and_open_door() {
    let fake = FakeDahua::builder()
        .profile(DeviceProfile::vto())
        .digest(false)
        .start()
        .unwrap();
    let origin = fake.origin();

    let (status, _, collect) = get(&origin, "/cgi-bin/devAudioOutput.cgi?action=getCollect");
    assert_eq!(status, 200);
    let collect_text = String::from_utf8(collect).unwrap();
    assert!(collect_text.contains("collect=1"));
    assert!(collect_text.contains("table.AudioOutput[0].Support=true"));

    let (door_status, _, door_body) = get(&origin, "/cgi-bin/accessControl.cgi?action=openDoor");
    assert_eq!(door_status, 200);
    assert_eq!(String::from_utf8(door_body).unwrap(), "OK\r\n");
    assert_eq!(fake.door_open_count(), 1);
}
