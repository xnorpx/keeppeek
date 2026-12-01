use dahua::record::{
    AudioOutputCaps, EncodeCaps, EncodeConfig, MotionDetectConfig, PtzCapabilities, PtzPreset,
    Record, SystemInfo, VideoColorConfig,
};
use dahua::{Channel, Kind, RESPONSE_SIZE_BYTES_MAX};

#[test]
fn parses_key_value_lines_preserving_indexed_keys_and_equals_in_values() {
    let payload = b"table.Encode[0].MainFormat[0].Video.Compression=H.265\n\
        table.Custom.Token=abc=def==\r\n\
        table.Encode[0].MainFormat[0].Video.Compression=H.265\r\n";
    let record = Record::parse(payload).expect("valid record");
    assert_eq!(
        record.get("table.Encode[0].MainFormat[0].Video.Compression"),
        Some("H.265")
    );
    assert_eq!(record.get("table.Custom.Token"), Some("abc=def=="));
    assert_eq!(record.len(), 2);
}

#[test]
fn rejects_conflicting_duplicates_and_oversized_records() {
    let conflict = b"key=one\r\nkey=two\r\n";
    assert_eq!(Record::parse(conflict).unwrap_err().kind(), Kind::Protocol);

    let bad_line = b"not_a_key_value_line\r\n";
    assert_eq!(Record::parse(bad_line).unwrap_err().kind(), Kind::Protocol);

    let big_scalar = format!("key={}\r\n", "a".repeat(4097));
    assert_eq!(
        Record::parse(big_scalar.as_bytes()).unwrap_err().kind(),
        Kind::ResponseTooLarge
    );

    let oversized = vec![b'a'; RESPONSE_SIZE_BYTES_MAX + 1];
    assert_eq!(
        Record::parse(&oversized).unwrap_err().kind(),
        Kind::ResponseTooLarge
    );
}

#[test]
fn classifies_http_200_error_bodies() {
    assert_eq!(
        Record::parse(b"Error\r\nBad Request!\r\n")
            .unwrap_err()
            .kind(),
        Kind::InvalidInput
    );
    assert_eq!(
        Record::parse(b"Error\r\nIllegal Parameter!\r\n")
            .unwrap_err()
            .kind(),
        Kind::InvalidInput
    );
    assert_eq!(
        Record::parse(b"Error\r\nUnsupported!\r\n")
            .unwrap_err()
            .kind(),
        Kind::Unsupported
    );
    assert_eq!(
        Record::parse(b"Error\r\nInterface Not Exist!\r\n")
            .unwrap_err()
            .kind(),
        Kind::Unsupported
    );
    assert_eq!(
        Record::parse(b"Error\r\nInvalid Authority!\r\n")
            .unwrap_err()
            .kind(),
        Kind::Authentication
    );
    assert_eq!(
        Record::parse(b"Error\r\nBusy!\r\n").unwrap_err().kind(),
        Kind::RateLimited
    );
    assert_eq!(
        Record::parse(b"Error\r\nSomething failed\r\n")
            .unwrap_err()
            .kind(),
        Kind::DeviceError
    );
    Record::ensure_ok(b"OK\r\n").expect("OK response succeeds");
}

#[test]
fn decodes_system_info_and_software_version() {
    let sys = Record::parse(
        b"appAutoStart=true\r\n\
          deviceType=IPC-T54IR-ZE-S3\r\n\
          hardwareVersion=1.00\r\n\
          processor=S3LM\r\n\
          serialNumber=8J01234PAZ00001\r\n\
          updateSerial=IPC-HX5XXX-Taurus\r\n",
    )
    .expect("system info record");
    let ver = Record::parse(b"version=3.142.15OG001.0.R,build:2024-05-15\r\n")
        .expect("software version record");
    let mut info = SystemInfo::from_record(&sys).expect("decoded system info");
    info.merge_software_version(&ver)
        .expect("merged software version");
    assert_eq!(info.device_type.as_deref(), Some("IPC-T54IR-ZE-S3"));
    assert_eq!(info.serial_number.as_deref(), Some("8J01234PAZ00001"));
    assert_eq!(info.hardware_version.as_deref(), Some("1.00"));
    assert_eq!(info.software_version.as_deref(), Some("3.142.15OG001.0.R"));
    assert_eq!(info.build_date.as_deref(), Some("2024-05-15"));
    assert_eq!(info.app_auto_start, Some(true));
}

#[test]
fn decodes_encode_config_and_rejects_conflicting_dimensions() {
    let record = Record::parse(
        b"table.Encode[0].MainFormat[0].VideoEnable=true\r\n\
          table.Encode[0].MainFormat[0].Video.Compression=H.265\r\n\
          table.Encode[0].MainFormat[0].Video.Resolution=2688*1520\r\n\
          table.Encode[0].MainFormat[0].Video.FPS=30\r\n\
          table.Encode[0].MainFormat[0].Video.BitRate=4096\r\n\
          table.Encode[0].MainFormat[0].Video.GOP=60\r\n\
          table.Encode[0].MainFormat[0].AudioEnable=true\r\n\
          table.Encode[0].MainFormat[0].Audio.Compression=G.711Mu\r\n\
          table.Encode[0].MainFormat[0].Audio.Frequency=8000\r\n\
          table.Encode[0].MainFormat[0].Audio.Bitrate=64\r\n\
          table.Encode[0].ExtraFormat[0].Video.Compression=H.265\r\n\
          table.Encode[0].ExtraFormat[0].Video.Width=704\r\n\
          table.Encode[0].ExtraFormat[0].Video.Height=480\r\n\
          table.Encode[0].ExtraFormat[0].Video.FPS=30\r\n\
          table.Encode[1].MainFormat[0].Video.Compression=H.264\r\n\
          table.Encode[1].MainFormat[0].Video.Resolution=1920x1080\r\n",
    )
    .expect("encode record");
    let config = EncodeConfig::from_record(&record).expect("decoded encode config");
    let ch1 = config.channel(Channel::new(1).unwrap()).expect("channel 1");
    let main = ch1.main().expect("main format");
    assert_eq!(main.video.compression.as_deref(), Some("H.265"));
    assert_eq!(main.video.width, Some(2688));
    assert_eq!(main.video.height, Some(1520));
    assert_eq!(main.video.fps, Some(30));
    assert_eq!(main.video.bitrate_kbps, Some(4096));
    assert_eq!(main.video.gop, Some(60));
    assert_eq!(main.audio.enabled, Some(true));
    assert_eq!(main.audio.compression.as_deref(), Some("G.711Mu"));
    assert_eq!(main.audio.sample_rate_hz, Some(8000));
    let sub = ch1.sub().expect("sub format");
    assert_eq!(sub.video.width, Some(704));
    assert_eq!(sub.video.height, Some(480));
    let ch2 = config.channel(Channel::new(2).unwrap()).expect("channel 2");
    assert_eq!(ch2.main().unwrap().video.width, Some(1920));

    let conflict = Record::parse(
        b"table.Encode[0].MainFormat[0].Video.Width=1920\r\n\
          table.Encode[0].MainFormat[0].Video.Resolution=1280*720\r\n",
    )
    .unwrap();
    assert_eq!(
        EncodeConfig::from_record(&conflict).unwrap_err().kind(),
        Kind::Protocol
    );
}

#[test]
fn decodes_encode_caps_audio_caps_motion_ptz_and_color() {
    let caps_rec = Record::parse(
        b"caps[0].MainFormat[0].Video.CompressionTypes=H.264,H.265\r\n\
          caps[0].MainFormat[0].Video.ResolutionTypes=2688*1520,1920*1080\r\n\
          caps[0].MainFormat[0].Video.FPSMax=30\r\n\
          caps[0].MainFormat[0].Audio.CompressionTypes=G.711A,G.711Mu\r\n\
          caps[0].MainFormat[0].Audio.Frequency=8000,16000\r\n",
    )
    .unwrap();
    let caps = EncodeCaps::from_record(&caps_rec).unwrap();
    let ch1_caps = caps.channel(Channel::new(1).unwrap()).unwrap();
    assert_eq!(ch1_caps.fps_max, Some(30));
    assert_eq!(ch1_caps.resolutions, vec![(2688, 1520), (1920, 1080)]);

    let audio_yes = Record::parse(
        b"collect=1\r\n\
          table.AudioOutput[0].Support=true\r\n\
          table.AudioOutput[0].Compression=G.711A\r\n\
          table.AudioOutput[0].Frequency=8000\r\n",
    )
    .unwrap();
    let audio_yes = AudioOutputCaps::from_record(&audio_yes).unwrap();
    assert!(audio_yes.supported);
    assert_eq!(audio_yes.formats[0].codec, "G.711A");
    assert_eq!(audio_yes.formats[0].sample_rate_hz, Some(8000));

    let audio_no = Record::parse(b"collect=0\r\n").unwrap();
    assert!(!AudioOutputCaps::from_record(&audio_no).unwrap().supported);

    // `collect=1` followed by `table.AudioOutput[0].Support=false` must stay unsupported regardless of key order.
    let audio_collect_false = Record::parse(
        b"collect=1\r\n\
          table.AudioOutput[0].Support=false\r\n\
          table.AudioOutput[0].Compression=G.711A\r\n\
          table.AudioOutput[0].Frequency=8000\r\n",
    )
    .unwrap();
    assert!(
        !AudioOutputCaps::from_record(&audio_collect_false)
            .unwrap()
            .supported
    );

    let indexed_caps_rec = Record::parse(
        b"caps[0].MainFormat[0].Video.CompressionTypes[0]=H.264\r\n\
          caps[0].MainFormat[0].Video.CompressionTypes[1]=H.265\r\n\
          caps[0].MainFormat[0].Video.ResolutionTypes[0]=2688x1520\r\n\
          caps[0].MainFormat[0].Video.ResolutionTypes[1]=1920x1080\r\n\
          caps[0].MainFormat[0].Audio.CompressionTypes[0]=G.711A\r\n\
          caps[0].MainFormat[0].Audio.CompressionTypes[1]=G.711Mu\r\n\
          caps[0].ExtraFormat[1].Video.CompressionTypes[0]=H.264\r\n",
    )
    .unwrap();
    let indexed_caps = EncodeCaps::from_record(&indexed_caps_rec).unwrap();
    let ch1_indexed = indexed_caps.channel(Channel::new(1).unwrap()).unwrap();
    assert_eq!(ch1_indexed.video_compressions, vec!["H.264", "H.265"]);
    assert_eq!(ch1_indexed.resolutions, vec![(2688, 1520), (1920, 1080)]);
    assert_eq!(ch1_indexed.audio_compressions, vec!["G.711A", "G.711Mu"]);

    let motion_rec = Record::parse(
        b"table.MotionDetect[0].Enable=true\r\n\
          table.MotionDetect[0].MotionDetectWindow[0].Sensitive=60\r\n\
          table.MotionDetect[1].Enable=false\r\n\
          table.MotionDetect[1].Sensitivity=45\r\n",
    )
    .unwrap();
    let motion = MotionDetectConfig::from_record(&motion_rec).unwrap();
    assert!(motion.channel(Channel::new(1).unwrap()).unwrap().enabled);
    assert_eq!(
        motion
            .channel(Channel::new(1).unwrap())
            .unwrap()
            .sensitivity,
        Some(60)
    );
    assert!(!motion.channel(Channel::new(2).unwrap()).unwrap().enabled);

    let presets_rec = Record::parse(
        b"presets[0].Index=1\r\npresets[0].Name=Home\r\n\
          presets[1].Index=2\r\npresets[1].Name=Driveway\r\n",
    )
    .unwrap();
    let presets = PtzPreset::list_from_record(&presets_rec).unwrap();
    assert_eq!(presets.len(), 2);
    assert_eq!(presets[0].name, "Home");
    let ptz_caps = PtzCapabilities::from_presets_record(&presets_rec).unwrap();
    assert!(ptz_caps.supported && ptz_caps.supports_presets);

    let color_rec = Record::parse(
        b"table.VideoColor[0][0].Brightness=50\r\n\
          table.VideoColor[0][0].Contrast=55\r\n\
          table.VideoColor[0][0].Saturation=48\r\n\
          table.VideoColor[0][0].Hue=52\r\n",
    )
    .unwrap();
    let color = VideoColorConfig::from_record(&color_rec).unwrap();
    let ch1_color = color.channel(Channel::new(1).unwrap()).unwrap();
    assert_eq!(ch1_color.brightness, Some(50));
    assert_eq!(ch1_color.contrast, Some(55));
    assert_eq!(ch1_color.saturation, Some(48));
    assert_eq!(ch1_color.hue, Some(52));
}
