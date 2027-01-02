use super::super::camera_control::{
    dahua_route, execute_tapo_json, has_tapo_control_credentials, hikvision_route,
    is_tapo_camera_entry, tapo_child_id,
};
use super::{CameraEntry, ServerState};
use crate::cameras::{
    CameraTransport, TalkbackCapability, TalkbackDuplexMode, TalkbackMethod, TalkbackStatus,
    tapo::{TapoCameraConfig, TapoControlPool, TapoMediaBackend, camera_account_credentials},
};
use crate::reolink::speaker_probe::ProbedSpeakerProfile;
use std::{net::SocketAddr, sync::Arc};
use tapo::blocking::RequestIdempotency;
use tapo::control::probe_audio_spec;
use tapo::model::AudioSpec;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::server) enum TapoTalkbackOutcome {
    Supported {
        hub_child: bool,
        codec: String,
        reason: String,
    },
    Unsupported {
        reason: String,
    },
}

impl ServerState {
    /// Runs only on the bounded metadata queue after probes observe CGI permission for this entry.
    pub(in crate::server) fn probe_reolink_speaker(&self, previous: &CameraEntry) {
        let Some(camera) = self.camera(&previous.info.id) else {
            return;
        };
        if !Arc::ptr_eq(&camera.control_revision, &previous.control_revision) {
            return;
        }
        let config = &camera.configuration;
        let Some(channel) =
            crate::keeppeek::powered_reolink_channel(config, camera.info.is_reolink)
        else {
            return;
        };
        if !camera.reolink_talk_permitted {
            self.apply_reolink_speaker(&camera, None);
            return;
        }
        let address = SocketAddr::new(config.ip, self.baichuan_port);
        let profile = crate::reolink::speaker_probe::probe(
            address,
            &config.username,
            &config.password,
            channel,
        )
        .ok()
        .flatten();
        self.apply_reolink_speaker(&camera, profile);
    }

    fn apply_reolink_speaker(&self, previous: &CameraEntry, profile: Option<ProbedSpeakerProfile>) {
        let mut entries = self
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(camera) = entries.iter_mut().find(|entry| {
            entry.info.id == previous.info.id
                && Arc::ptr_eq(&entry.control_revision, &previous.control_revision)
        }) else {
            return;
        };
        let before = camera.speaker_available();
        let before_duplex = camera.reolink_talk_duplex;
        let before_talkback = evaluate_camera_talkback(camera);
        let verified = profile.is_some() && camera.reolink_talk_permitted;
        camera.reolink_speaker_probed = true;
        camera.talkback_probed = true;
        camera.reolink_profile_verified = verified;
        camera.reolink_talk_duplex = if verified {
            profile.map_or(TalkbackDuplexMode::Unknown, |item| item.duplex)
        } else {
            TalkbackDuplexMode::Unknown
        };
        camera.reolink_talk_sample_rate_hz = verified
            .then(|| profile.map(|item| item.sample_rate_hz))
            .flatten();
        let after_talkback = evaluate_camera_talkback(camera);
        if before && !camera.speaker_available() {
            self.talkback.retire_source(&camera.info.id, &self.webrtc);
        }
        let changed = before != camera.speaker_available()
            || before_duplex != camera.reolink_talk_duplex
            || before_talkback != after_talkback;
        drop(entries);
        if changed {
            self.webrtc.refresh_camera_capabilities(&previous.info.id);
        }
    }

    pub(in crate::server) fn probe_tapo_speaker(
        &self,
        previous: &CameraEntry,
        discovered_media_port: Option<u16>,
    ) {
        let Some(camera) = self.camera(&previous.info.id) else {
            return;
        };
        if !Arc::ptr_eq(&camera.control_revision, &previous.control_revision)
            || camera.info.is_reolink
            || dahua_route(&camera).is_some()
            || hikvision_route(&camera).is_some()
        {
            return;
        }
        if !is_tapo_camera_entry(&camera) && discovered_media_port.is_none() {
            return;
        }
        let media_port = camera
            .info
            .ports
            .media
            .or(discovered_media_port)
            .or_else(|| {
                camera
                    .configuration
                    .tapo
                    .as_ref()
                    .filter(|cfg| {
                        cfg.media_port.is_some()
                            || cfg.effective_media_backend() == TapoMediaBackend::Tapo8800
                    })
                    .map(TapoCameraConfig::effective_media_port)
            });
        let outcome = resolve_tapo_talkback_outcome(&camera, media_port);
        self.apply_tapo_speaker(&camera, media_port, outcome);
    }

    fn apply_tapo_speaker(
        &self,
        previous: &CameraEntry,
        media_port: Option<u16>,
        outcome: TapoTalkbackOutcome,
    ) {
        let mut entries = self
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(camera) = entries.iter_mut().find(|entry| {
            entry.info.id == previous.info.id
                && Arc::ptr_eq(&entry.control_revision, &previous.control_revision)
        }) else {
            return;
        };
        if let Some(port) = media_port {
            camera.info.ports.media.get_or_insert(port);
        }
        let before = camera.speaker_available();
        let before_duplex = camera.info.capabilities.talkback_duplex;
        let before_talkback = evaluate_camera_talkback(camera);
        match &outcome {
            TapoTalkbackOutcome::Supported { .. } => {
                camera.info.capabilities.two_way_audio = true;
                camera.info.capabilities.talkback_duplex = TalkbackDuplexMode::HalfDuplex;
            }
            TapoTalkbackOutcome::Unsupported { .. } => {
                camera.info.capabilities.two_way_audio = false;
                camera.info.capabilities.talkback_duplex = TalkbackDuplexMode::Unknown;
            }
        }
        camera.tapo_talkback = Some(outcome);
        camera.talkback_probed = true;
        let after_talkback = evaluate_camera_talkback(camera);
        if before && !camera.speaker_available() {
            self.talkback.retire_source(&camera.info.id, &self.webrtc);
        }
        let changed = before != camera.speaker_available()
            || before_duplex != camera.info.capabilities.talkback_duplex
            || before_talkback != after_talkback;
        drop(entries);
        if changed {
            self.webrtc.refresh_camera_capabilities(&previous.info.id);
        }
    }

    pub(in crate::server) fn mark_talkback_probed(&self, previous: &CameraEntry) {
        let mut entries = self
            .cameras
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(camera) = entries.iter_mut().find(|entry| {
            entry.info.id == previous.info.id
                && Arc::ptr_eq(&entry.control_revision, &previous.control_revision)
        }) else {
            return;
        };
        if camera.talkback_probed {
            return;
        }
        let before_talkback = evaluate_camera_talkback(camera);
        camera.talkback_probed = true;
        let after_talkback = evaluate_camera_talkback(camera);
        drop(entries);
        if before_talkback != after_talkback {
            self.webrtc.refresh_camera_capabilities(&previous.info.id);
        }
    }
}

/// Evaluates whether a camera supports talkback, which protocol and codec it uses, and why.
pub(in crate::server) fn evaluate_camera_talkback(camera: &CameraEntry) -> TalkbackCapability {
    if camera.info.is_reolink {
        return evaluate_reolink_talkback(camera);
    }
    if let Some(route) = hikvision_route(camera) {
        return evaluate_hikvision_talkback(camera, route.channel);
    }
    if dahua_route(camera).is_some() {
        return evaluate_dahua_talkback(camera);
    }
    if camera.tapo_talkback.is_some()
        || is_tapo_camera_entry(camera)
        || camera.info.ports.media.is_some()
    {
        return evaluate_tapo_talkback(camera);
    }
    evaluate_generic_talkback(camera)
}

fn evaluate_reolink_talkback(camera: &CameraEntry) -> TalkbackCapability {
    if camera.reolink_talk_permitted && camera.reolink_profile_verified {
        let codec = match camera.reolink_talk_sample_rate_hz {
            Some(8_000) => "ADPCM 8 kHz".to_owned(),
            Some(16_000) => "ADPCM 16 kHz".to_owned(),
            Some(hz) => format!("ADPCM {hz} Hz"),
            None => "ADPCM".to_owned(),
        };
        let duplex = camera.reolink_talk_duplex;
        let detail = format_codec_and_duplex(&codec, duplex);
        return TalkbackCapability {
            status: TalkbackStatus::Supported,
            method: Some(TalkbackMethod::ReolinkBaichuan),
            duplex,
            codec: Some(codec),
            label: format!("Talkback · Reolink Baichuan ({detail})"),
            reason: format!("Reolink Baichuan {detail}"),
        };
    }
    if crate::keeppeek::powered_reolink_channel(&camera.configuration, true).is_none() {
        let reason =
            if camera.sleep_when_idle || camera.configuration.transport == CameraTransport::Udp {
                "Battery or UDP Reolink camera does not support live talkback"
            } else {
                "Reolink talkback requires the reo-proto TCP backend"
            };
        return unsupported_talkback(reason);
    }
    if camera.reolink_talk_probed && !camera.reolink_talk_permitted {
        return unsupported_talkback("Reolink CGI GetAbility did not permit talkCfg");
    }
    if camera.reolink_talk_permitted && camera.reolink_speaker_probed {
        return unsupported_talkback(
            "Reolink Baichuan ReadTalkAbility returned no compatible ADPCM profile",
        );
    }
    if camera.talkback_probed {
        return unsupported_talkback("Reolink talkback probe did not confirm speaker support");
    }
    pending_talkback("Probing Reolink talkback capability")
}

fn evaluate_hikvision_talkback(camera: &CameraEntry, video_channel: u32) -> TalkbackCapability {
    if let Some(report) = &camera.hikvision {
        let Some(channels) = &report.audio else {
            return unsupported_talkback(
                "ISAPI TwoWayAudio channels endpoint did not report speaker channels",
            );
        };
        if let Some(channel) = crate::isapi::select_talkback_audio_channel(channels, video_channel)
        {
            let codec = display_isapi_codec(channel.output_codec());
            return TalkbackCapability {
                status: TalkbackStatus::Supported,
                method: Some(TalkbackMethod::HikvisionIsapi),
                duplex: TalkbackDuplexMode::Unknown,
                codec: Some(codec.clone()),
                label: format!("Talkback · Hikvision ISAPI ({codec})"),
                reason: format!("ISAPI TwoWayAudio channel {} ({codec})", channel.id()),
            };
        }
        return unsupported_talkback(hikvision_unavailable_reason(channels, video_channel));
    }
    if camera.talkback_probed {
        return unsupported_talkback("Hikvision ISAPI capability probe did not succeed");
    }
    pending_talkback("Probing Hikvision ISAPI TwoWayAudio channels")
}

fn hikvision_unavailable_reason(
    channels: &[::isapi::management::AudioChannel],
    video_channel: u32,
) -> String {
    let candidate = channels
        .iter()
        .find(|audio| audio.video_inputs().contains(&video_channel))
        .or_else(|| {
            channels
                .iter()
                .find(|audio| audio.video_inputs().is_empty() && audio.id() == video_channel)
        });
    let Some(channel) = candidate else {
        return "ISAPI reported no TwoWayAudio channel for this video input".to_owned();
    };
    if !channel.speaker_supported() {
        return "ISAPI speaker output is disabled (lineOutForbidden)".to_owned();
    }
    if !channel.enabled() {
        return "ISAPI TwoWayAudio channel is disabled".to_owned();
    }
    if channel.output_codec().sample_rate_hz().is_none() {
        return format!(
            "ISAPI TwoWayAudio codec {} is not supported",
            channel.output_codec()
        );
    }
    "ISAPI reported no openable TwoWayAudio channel".to_owned()
}

fn evaluate_dahua_talkback(camera: &CameraEntry) -> TalkbackCapability {
    if let Some(report) = &camera.dahua {
        if let Some(selection) = report.talkback {
            let codec = match selection.codec {
                ::dahua::audio::G711Codec::Pcma => "G.711A",
                ::dahua::audio::G711Codec::Pcmu => "G.711u",
            };
            return TalkbackCapability {
                status: TalkbackStatus::Supported,
                method: Some(TalkbackMethod::DahuaCgi),
                duplex: TalkbackDuplexMode::Unknown,
                codec: Some(codec.to_owned()),
                label: format!("Talkback · Dahua CGI ({codec})"),
                reason: format!(
                    "Dahua devAudioOutput.cgi channel {} ({codec}, {} Hz)",
                    selection.channel.one_based(),
                    selection.sample_rate_hz
                ),
            };
        }
        let reason = match &report.audio_output {
            Some(caps) if !caps.supported || caps.channel_count == Some(0) => {
                "Dahua camera reported no speaker output"
            }
            Some(_) => "Dahua speaker did not negotiate a supported 8 kHz G.711 codec",
            None => "Dahua devAudioOutput.cgi did not report speaker capabilities",
        };
        return unsupported_talkback(reason);
    }
    if camera.talkback_probed {
        return unsupported_talkback("Dahua CGI capability probe did not succeed");
    }
    pending_talkback("Probing Dahua CGI audio output capabilities")
}

fn evaluate_tapo_talkback(camera: &CameraEntry) -> TalkbackCapability {
    if let Some(outcome) = &camera.tapo_talkback {
        return match outcome {
            TapoTalkbackOutcome::Supported {
                hub_child,
                codec,
                reason,
            } => tapo_supported_talkback(*hub_child, codec, reason),
            TapoTalkbackOutcome::Unsupported { reason } => unsupported_talkback(reason),
        };
    }
    if camera.info.capabilities.two_way_audio {
        let hub_child = tapo_child_id(camera).is_some();
        let reason = if hub_child {
            "Tapo H200 hub audio backchannel (PCMA, half-duplex)"
        } else {
            "Tapo TCP 8800 backchannel (PCMA, half-duplex)"
        };
        return tapo_supported_talkback(hub_child, "PCMA", reason);
    }
    if camera.talkback_probed {
        return unsupported_talkback("Tapo speaker probe did not confirm backchannel support");
    }
    pending_talkback("Probing Tapo speaker and TCP 8800 backchannel")
}

fn evaluate_generic_talkback(camera: &CameraEntry) -> TalkbackCapability {
    if camera.info.capabilities.two_way_audio {
        let duplex = camera.info.capabilities.talkback_duplex;
        let suffix = duplex_label(duplex)
            .map(|mode| format!(" ({mode})"))
            .unwrap_or_default();
        return TalkbackCapability {
            status: TalkbackStatus::Supported,
            method: None,
            duplex,
            codec: None,
            label: format!("Talkback{suffix}"),
            reason: "Camera reported two-way audio capability".to_owned(),
        };
    }
    if camera.talkback_probed {
        return unsupported_talkback("No supported vendor talkback protocol (ONVIF/RTSP only)");
    }
    pending_talkback("Probing camera talkback capability")
}

fn tapo_supported_talkback(hub_child: bool, codec: &str, reason: &str) -> TalkbackCapability {
    let (method, transport) = if hub_child {
        (TalkbackMethod::TapoHub8800, "Tapo H200 hub")
    } else {
        (TalkbackMethod::Tapo8800, "Tapo 8800")
    };
    let detail = format_codec_and_duplex(codec, TalkbackDuplexMode::HalfDuplex);
    TalkbackCapability {
        status: TalkbackStatus::Supported,
        method: Some(method),
        duplex: TalkbackDuplexMode::HalfDuplex,
        codec: Some(codec.to_owned()),
        label: format!("Talkback · {transport} ({detail})"),
        reason: reason.to_owned(),
    }
}

fn display_isapi_codec(codec: &::isapi::management::AudioCodec) -> String {
    match codec {
        ::isapi::management::AudioCodec::G711Alaw => "G.711A".to_owned(),
        ::isapi::management::AudioCodec::G711Ulaw => "G.711u".to_owned(),
        other => other.as_str().to_owned(),
    }
}

const fn duplex_label(duplex: TalkbackDuplexMode) -> Option<&'static str> {
    match duplex {
        TalkbackDuplexMode::FullDuplex => Some("full-duplex"),
        TalkbackDuplexMode::HalfDuplex => Some("half-duplex"),
        TalkbackDuplexMode::Unknown => None,
    }
}

fn format_codec_and_duplex(codec: &str, duplex: TalkbackDuplexMode) -> String {
    duplex_label(duplex).map_or_else(|| codec.to_owned(), |mode| format!("{codec}, {mode}"))
}

fn unsupported_talkback(reason: impl Into<String>) -> TalkbackCapability {
    TalkbackCapability {
        status: TalkbackStatus::Unsupported,
        method: None,
        duplex: TalkbackDuplexMode::Unknown,
        codec: None,
        label: "No talkback".to_owned(),
        reason: reason.into(),
    }
}

fn pending_talkback(reason: impl Into<String>) -> TalkbackCapability {
    TalkbackCapability {
        status: TalkbackStatus::Pending,
        method: None,
        duplex: TalkbackDuplexMode::Unknown,
        codec: None,
        label: "Checking talkback".to_owned(),
        reason: reason.into(),
    }
}

fn resolve_tapo_talkback_outcome(
    camera: &CameraEntry,
    media_port: Option<u16>,
) -> TapoTalkbackOutcome {
    let hub_child = tapo_child_id(camera).is_some();
    if has_tapo_control_credentials(&camera.configuration)
        && let Ok((_, _, client)) =
            TapoControlPool::global().get_or_create_for_camera(&camera.configuration)
        && let Ok(val) = execute_tapo_json(
            &client,
            tapo_child_id(camera),
            probe_audio_spec(),
            RequestIdempotency::IdempotentRead,
        )
        && let Ok(spec) = AudioSpec::from_json(&val)
    {
        if !spec.speaker_codecs.is_empty() {
            let reason = if hub_child {
                "Tapo H200 hub audio backchannel verified via AudioSpec (PCMA, half-duplex)"
            } else {
                "Tapo TCP 8800 backchannel verified via AudioSpec (PCMA, half-duplex)"
            };
            return TapoTalkbackOutcome::Supported {
                hub_child,
                codec: "PCMA".to_owned(),
                reason: reason.to_owned(),
            };
        }
        return TapoTalkbackOutcome::Unsupported {
            reason: "Tapo AudioSpec reported no speaker codecs".to_owned(),
        };
    }
    let has_8800_creds =
        media_port.is_some() && camera_account_credentials(&camera.configuration).is_ok();
    if has_8800_creds || camera.info.capabilities.two_way_audio {
        let reason = if hub_child {
            "Tapo H200 hub audio backchannel (PCMA, half-duplex)"
        } else {
            "Tapo TCP 8800 backchannel (PCMA, half-duplex)"
        };
        TapoTalkbackOutcome::Supported {
            hub_child,
            codec: "PCMA".to_owned(),
            reason: reason.to_owned(),
        }
    } else if media_port.is_none() {
        TapoTalkbackOutcome::Unsupported {
            reason: "Tapo TCP 8800 media port was not found".to_owned(),
        }
    } else {
        TapoTalkbackOutcome::Unsupported {
            reason: "Tapo camera account credentials are missing for TCP 8800 talkback".to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cameras::{CameraBackend, reolink::ReolinkDoorbellCapabilities};

    #[test]
    fn a_wired_p2p_uid_can_report_outputs_without_polling_a_sleeping_camera() {
        let state = crate::server::tests::media_test_state();
        let mut config = state.camera("127.0.0.1").unwrap().configuration;
        config.backend = CameraBackend::ReoProto;
        config.transport = CameraTransport::Tcp;
        config.uid = Some("TESTCAMERA0001".into());
        let wired = crate::server::camera_entry(&config, None);
        assert!(wired.may_read_audio_outputs(true, None));
        assert!(!wired.may_read_audio_outputs(false, None));
        for (registered, pending) in [(true, None), (false, Some(1))] {
            let wake = crate::battery_wake::BatteryWakeHealth {
                registered,
                sleeping: registered,
                last_seen_age_ms: None,
                wake_pending_age_ms: pending,
            };
            assert!(!wired.may_read_audio_outputs(true, Some(wake)));
        }
        config.transport = CameraTransport::Udp;
        let battery = crate::server::camera_entry(&config, None);
        assert!(!battery.may_read_audio_outputs(true, None));
    }

    #[test]
    fn speaker_requires_permission_and_positive_profile_from_the_same_configuration() {
        let state = crate::server::tests::media_test_state();
        let mut config = state.camera("127.0.0.1").unwrap().configuration;
        config.backend = CameraBackend::ReoProto;
        config.transport = CameraTransport::Tcp;
        state.upsert_camera(crate::server::camera_entry(&config, None));
        let current = state.camera("127.0.0.1").unwrap();
        let advertised = || {
            state
                .camera_info(&state.camera(&current.info.id).unwrap())
                .capabilities
                .two_way_audio
        };
        let cgi = |entry: &CameraEntry, talkback| {
            super::super::apply_audio_capabilities(
                &state,
                entry,
                ReolinkDoorbellCapabilities {
                    talkback,
                    ..Default::default()
                },
            );
        };
        let full = Some(ProbedSpeakerProfile {
            duplex: crate::cameras::TalkbackDuplexMode::FullDuplex,
            sample_rate_hz: 16_000,
        });
        state.apply_reolink_speaker(&current, full);
        assert!(!advertised());
        cgi(&current, true);
        assert!(!advertised());
        state.apply_reolink_speaker(&current, full);
        assert!(advertised());
        cgi(&current, false);
        cgi(&current, true);
        assert!(!advertised());
        config.username = "replacement".into();
        state.upsert_camera(crate::server::camera_entry(&config, None));
        let replacement = state.camera(&current.info.id).unwrap();
        cgi(&replacement, true);
        state.apply_reolink_speaker(&current, full);
        assert!(!advertised());
        state.apply_reolink_speaker(&replacement, full);
        assert!(advertised());
        state.apply_reolink_speaker(&replacement, None);
        assert!(!advertised());
        config.transport = CameraTransport::Udp;
        assert!(crate::keeppeek::powered_reolink_channel(&config, true).is_none());
        config.transport = CameraTransport::Tcp;
        config.backend = CameraBackend::Retina;
        assert!(crate::keeppeek::powered_reolink_channel(&config, true).is_none());
    }

    #[test]
    fn lost_speaker_evidence_retires_only_that_sources_active_microphone_route() {
        use crate::{api::proto, server::update_talkback, webrtc::SessionId};

        for change in [
            "CGI permission",
            "native profile",
            "camera replacement",
            "removed",
        ] {
            let state = crate::server::tests::media_test_state();
            let owner = SessionId::from_u64(5);
            let mut config = state.camera("127.0.0.1").unwrap().configuration;
            config.backend = CameraBackend::ReoProto;
            config.transport = CameraTransport::Tcp;
            for ip in ["127.0.0.1", "192.0.2.10"] {
                config.ip = ip.parse().unwrap();
                state.upsert_camera(crate::server::camera_entry(&config, None));
                let entry = state.camera(ip).unwrap();
                super::super::apply_audio_capabilities(
                    &state,
                    &entry,
                    ReolinkDoorbellCapabilities {
                        talkback: true,
                        ..Default::default()
                    },
                );
                state.apply_reolink_speaker(
                    &entry,
                    Some(ProbedSpeakerProfile {
                        duplex: crate::cameras::TalkbackDuplexMode::FullDuplex,
                        sample_rate_hz: 16_000,
                    }),
                );
            }
            let command = proto::TalkbackCommand {
                action: Some(proto::talkback_command::Action::Start(
                    proto::StartTalkback {
                        target: Some(proto::TalkbackTarget {
                            selection: Some(proto::talkback_target::Selection::All(
                                proto::AllTalkbackTargets {},
                            )),
                        }),
                    },
                )),
            };
            update_talkback(&state, owner, command).unwrap();
            let live = state.webrtc.live();
            assert!(live.talkback_is_armed("127.0.0.1") && live.talkback_is_armed("192.0.2.10"));
            let entry = state.camera("127.0.0.1").unwrap();
            match change {
                "CGI permission" => {
                    super::super::apply_audio_capabilities(&state, &entry, Default::default());
                }
                "native profile" => state.apply_reolink_speaker(&entry, None),
                "camera replacement" => {
                    let mut replacement = entry.configuration;
                    replacement.username = "new-camera".to_owned();
                    state.upsert_camera(crate::server::camera_entry(&replacement, None));
                }
                _ => {
                    super::super::forget_removed_audio(&state, &entry.info.id);
                    state.apply_reolink_speaker(
                        &entry,
                        Some(ProbedSpeakerProfile {
                            duplex: crate::cameras::TalkbackDuplexMode::FullDuplex,
                            sample_rate_hz: 16_000,
                        }),
                    );
                    assert!(!state.camera(&entry.info.id).unwrap().speaker_available());
                }
            }
            assert!(!live.talkback_is_armed("127.0.0.1"), "{change}");
            assert!(live.talkback_is_armed("192.0.2.10"), "{change}");
            let last = state.camera("192.0.2.10").unwrap();
            state.apply_reolink_speaker(&last, None);
            assert!(!live.talkback_is_armed("192.0.2.10"), "{change}");
        }
    }

    #[test]
    fn non_reolink_replacement_and_removal_retire_active_microphone_route() {
        use crate::{api::proto, server::update_talkback, webrtc::SessionId};

        for change in ["camera replacement", "removed"] {
            let state = crate::server::tests::media_test_state();
            let owner = SessionId::from_u64(6);
            let mut config = state.camera("127.0.0.1").unwrap().configuration;
            config.backend = CameraBackend::Retina;
            config.transport = CameraTransport::Tcp;
            for ip in ["127.0.0.1", "192.0.2.10"] {
                config.ip = ip.parse().unwrap();
                let mut entry = crate::server::camera_entry(&config, None);
                entry.info.is_reolink = false;
                entry.info.capabilities.two_way_audio = true;
                state.upsert_camera(entry);
            }
            let command = proto::TalkbackCommand {
                action: Some(proto::talkback_command::Action::Start(
                    proto::StartTalkback {
                        target: Some(proto::TalkbackTarget {
                            selection: Some(proto::talkback_target::Selection::All(
                                proto::AllTalkbackTargets {},
                            )),
                        }),
                    },
                )),
            };
            update_talkback(&state, owner, command).unwrap();
            let live = state.webrtc.live();
            assert!(live.talkback_is_armed("127.0.0.1") && live.talkback_is_armed("192.0.2.10"));
            let entry = state.camera("127.0.0.1").unwrap();
            if change == "camera replacement" {
                let mut replacement_config = entry.configuration;
                replacement_config.username = "new-non-reolink".to_owned();
                let mut replacement = crate::server::camera_entry(&replacement_config, None);
                replacement.info.is_reolink = false;
                replacement.info.capabilities.two_way_audio = true;
                state.upsert_camera(replacement);
            } else {
                super::super::forget_removed_audio(&state, &entry.info.id);
                assert!(!state.camera(&entry.info.id).unwrap().speaker_available());
            }
            assert!(!live.talkback_is_armed("127.0.0.1"), "{change}");
            assert!(live.talkback_is_armed("192.0.2.10"), "{change}");
        }
    }

    #[test]
    fn tapo_speaker_probe_advertises_half_duplex_without_touching_other_brands() {
        let fake = test_tapo::FakeTapo::builder()
            .profile(test_tapo::DeviceProfile::ptz())
            .credentials("owner@example.invalid", "cloud-secret")
            .media_credentials("Admin1", "cam-secret")
            .start()
            .unwrap();
        let state = crate::server::tests::media_test_state();

        let tapo_cfg: crate::cameras::CameraConfig = toml::from_str(&format!(
            "ip='127.0.0.1'\nmanufacturer='TP-Link'\nmodel='Tapo C225'\nusername='Admin1'\npassword='cam-secret'\n[tapo]\nprotocol='legacy_https'\ncontrol_port={}\nmedia_port={}\ncloud_email='owner@example.invalid'\ncloud_password='cloud-secret'\ntls_mode='pinned_sha256'\ntls_sha256='{}'\n",
            fake.legacy_address().port(),
            fake.media_address().port(),
            fake.tls_cert().sha256_hex
        ))
        .unwrap();
        let tapo_entry = crate::server::camera_entry(&tapo_cfg, None);
        state.upsert_camera(tapo_entry.clone());
        state.probe_tapo_speaker(&tapo_entry, Some(fake.media_address().port()));
        let info = state.camera_info(&state.camera("127.0.0.1").unwrap());
        assert!(info.capabilities.two_way_audio);
        assert_eq!(
            info.capabilities.talkback_duplex,
            TalkbackDuplexMode::HalfDuplex
        );

        let mut reolink = state.camera("127.0.0.1").unwrap();
        reolink.info.id = "192.0.2.20".to_owned();
        reolink.info.is_reolink = true;
        reolink.reolink_talk_duplex = TalkbackDuplexMode::FullDuplex;
        reolink.info.capabilities.talkback_duplex = TalkbackDuplexMode::Unknown;
        state.upsert_camera(reolink.clone());
        state.probe_tapo_speaker(&reolink, Some(8800));
        assert_eq!(
            state
                .camera("192.0.2.20")
                .unwrap()
                .info
                .capabilities
                .talkback_duplex,
            TalkbackDuplexMode::Unknown
        );

        for (ip, mfg) in [("192.0.2.21", "Dahua"), ("192.0.2.22", "Hikvision")] {
            let cfg: crate::cameras::CameraConfig = toml::from_str(&format!(
                "ip='{ip}'\nmanufacturer='{mfg}'\nusername='admin'\npassword='pw'\n"
            ))
            .unwrap();
            let entry = crate::server::camera_entry(&cfg, None);
            state.upsert_camera(entry.clone());
            state.probe_tapo_speaker(&entry, Some(8800));
            assert_eq!(
                state.camera(ip).unwrap().info.capabilities.talkback_duplex,
                TalkbackDuplexMode::Unknown
            );
        }
    }
}
