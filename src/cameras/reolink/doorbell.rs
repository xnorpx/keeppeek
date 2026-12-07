//! UNTESTED ON HARDWARE: Best-effort Reolink doorbell and chime HTTP CGI
//! client extensions for Issue #95.
//!
//! These CGI endpoints (`GetAudioCfg`/`SetAudioCfg`, `GetAutoReply`/`SetAutoReply`,
//! `GetPowerLed`/`SetPowerLed`, `GetEvents`, `DingDongOpt`, `GetDingDongCfg`/`SetDingDongCfg`,
//! `GetDingDongSilent`/`SetDingDongSilent`, and `GetDingDongCtrl`/`SetDingDongCtrl`)
//! are implemented from Reolink Camera HTTP API conventions and fixture tests
//! in `crates/test-camera`, and have NOT been verified against a physical Reolink
//! doorbell or wireless/hardwired chime due to lack of hardware.

use super::{
    ReolinkClient, channel_inventory, doorbell_assets, parse_enable_flag, reply_channel_matches,
};
use serde_json::{Map, Value};

pub const DOORBELL_VOLUME_MAX: u8 = 100;
pub const AUTO_REPLY_TIMEOUT_MAX_SECS: u32 = 300;
pub const CHIME_VOLUME_MAX: u8 = 4;
pub const CHIME_SILENT_MAX_SECS: u32 = 43_200;
pub const CHIME_EVENT_RULES_MAX: usize = 16;
pub const CHIME_EVENT_KIND_BYTES_MAX: usize = 64;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReolinkAutoReply {
    pub enabled: bool,
    pub file_id: String,
    pub timeout_secs: u32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ReolinkDoorbellAudioSettings {
    pub talk_and_reply_volume: Option<u8>,
    pub visitor_volume: Option<u8>,
    pub speaker_volume: Option<u8>,
    pub button_sound_enabled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReolinkDoorbellSettings {
    pub auto_reply: Option<ReolinkAutoReply>,
    pub talk_and_reply_volume: Option<u8>,
    pub visitor_volume: Option<u8>,
    pub speaker_volume: Option<u8>,
    pub button_sound_enabled: Option<bool>,
    pub indicator_led_enabled: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReolinkHardwiredChimeType {
    #[default]
    Unknown,
    None,
    Mechanical,
    DigitalNegative,
    DigitalPositive,
}

impl ReolinkHardwiredChimeType {
    pub fn from_wire(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" | "off" | "disable" => Self::None,
            "mechanical" => Self::Mechanical,
            "digitalnegative" | "digital_negative" | "digitalnegativewave" => Self::DigitalNegative,
            "digitalpositive" | "digital_positive" | "digitalpositivewave" => Self::DigitalPositive,
            _ => Self::Unknown,
        }
    }

    pub const fn to_wire(self) -> Option<&'static str> {
        match self {
            Self::Unknown => None,
            Self::None => Some("none"),
            Self::Mechanical => Some("mechanical"),
            Self::DigitalNegative => Some("digitalNegative"),
            Self::DigitalPositive => Some("digitalPositive"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReolinkChimeEventRule {
    pub event_kind: String,
    pub enabled: bool,
    pub music_id: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReolinkChimeSettings {
    pub chime_id: Option<String>,
    pub display_name: Option<String>,
    pub volume: Option<u8>,
    pub led_enabled: Option<bool>,
    pub silent_secs: Option<u32>,
    pub event_rules: Vec<ReolinkChimeEventRule>,
    pub hardwired_chime_type: ReolinkHardwiredChimeType,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReolinkChimeUpdate<'a> {
    pub chime_id: Option<&'a str>,
    pub volume: Option<u8>,
    pub led_enabled: Option<bool>,
    pub silent_secs: Option<u32>,
    pub event_rules: &'a [ReolinkChimeEventRule],
    pub hardwired_chime_type: Option<ReolinkHardwiredChimeType>,
}

impl ReolinkClient {
    /// Bounded read-only visitor alarm poll (`GetEvents`) for multi-protocol fallback.
    /// UNTESTED ON HARDWARE.
    #[cfg(test)]
    pub(crate) fn get_visitor_alarm_state(&self, channel: u32) -> anyhow::Result<Option<bool>> {
        let reply = self.api_call("GetEvents", Some(serde_json::json!({ "channel": channel })))?;
        anyhow::ensure!(
            reply_channel_matches(&reply, channel),
            "GetEvents response channel mismatch"
        );
        let data = reply.get("Events").unwrap_or(&reply);
        anyhow::ensure!(
            reply_channel_matches(data, channel),
            "GetEvents payload channel mismatch"
        );
        let Some(visitor) = data.get("visitor") else {
            return Ok(None);
        };
        anyhow::ensure!(
            reply_channel_matches(visitor, channel),
            "GetEvents visitor channel mismatch"
        );
        if visitor.get("support").and_then(Value::as_u64) == Some(0) {
            return Ok(None);
        }
        Ok(visitor
            .get("alarm_state")
            .and_then(Value::as_u64)
            .map(|state| state != 0))
    }

    /// Reads whether the doorbell status/ring indicator LED appears supported without mutating it.
    pub(super) fn doorbell_led_supported(&self, channel: u32) -> bool {
        self.get_doorbell_led(channel).ok().flatten().is_some()
    }

    /// Reads whether hardwired chime configuration appears supported without mutating it.
    /// Changing hardwired chime type can physically actuate/rattle a chime, so reads never write.
    pub(super) fn hardwired_chime_supported(&self, channel: u32) -> bool {
        self.get_hardwired_chime_type(channel)
            .is_ok_and(|kind| kind != ReolinkHardwiredChimeType::Unknown)
    }

    /// Reads `GetAutoReply` for `channel`. UNTESTED ON HARDWARE.
    pub(crate) fn get_auto_reply(&self, channel: u32) -> anyhow::Result<Option<ReolinkAutoReply>> {
        let reply = self.api_call(
            "GetAutoReply",
            Some(serde_json::json!({ "channel": channel })),
        )?;
        anyhow::ensure!(
            reply_channel_matches(&reply, channel),
            "GetAutoReply channel mismatch"
        );
        let Some(cfg) = reply.get("AutoReply").filter(|v| v.is_object()) else {
            return Ok(None);
        };
        anyhow::ensure!(
            reply_channel_matches(cfg, channel),
            "GetAutoReply object channel mismatch"
        );
        let enabled = parse_enable_flag(cfg).unwrap_or(false);
        let file_id = value_to_id(cfg.get("fileId")).unwrap_or_default();
        let timeout_secs = cfg
            .get("timeout")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .unwrap_or(0);
        Ok(Some(ReolinkAutoReply {
            enabled,
            file_id,
            timeout_secs,
        }))
    }

    /// Updates `SetAutoReply` for `channel`. UNTESTED ON HARDWARE.
    pub(crate) fn set_auto_reply(
        &self,
        channel: u32,
        cfg: &ReolinkAutoReply,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            cfg.timeout_secs <= AUTO_REPLY_TIMEOUT_MAX_SECS,
            "auto reply timeout {0} exceeds max {AUTO_REPLY_TIMEOUT_MAX_SECS}s",
            cfg.timeout_secs
        );
        let file_id = parse_id_value(&cfg.file_id)?;
        let param = serde_json::json!({
            "AutoReply": {
                "channel": channel,
                "enable": u8::from(cfg.enabled),
                "fileId": file_id,
                "timeout": cfg.timeout_secs,
            }
        });
        self.api_call("SetAutoReply", Some(param))?;
        Ok(())
    }

    /// Reads independent doorbell volumes & button sound from `GetAudioCfg`. UNTESTED ON HARDWARE.
    fn get_doorbell_audio_settings(
        &self,
        channel: u32,
    ) -> anyhow::Result<Option<ReolinkDoorbellAudioSettings>> {
        let reply = self.api_call(
            "GetAudioCfg",
            Some(serde_json::json!({ "channel": channel })),
        )?;
        anyhow::ensure!(
            reply_channel_matches(&reply, channel),
            "GetAudioCfg channel mismatch"
        );
        let Some(cfg) = reply.get("AudioCfg").filter(|v| v.is_object()) else {
            return Ok(None);
        };
        anyhow::ensure!(
            reply_channel_matches(cfg, channel),
            "GetAudioCfg object channel mismatch"
        );
        let parsed = ReolinkDoorbellAudioSettings {
            talk_and_reply_volume: parse_u8_field(cfg, "talkAndReplyVolume"),
            visitor_volume: parse_u8_field(cfg, "visitorVolume"),
            speaker_volume: parse_u8_field(cfg, "volume"),
            button_sound_enabled: cfg
                .get("visitorLoudspeaker")
                .and_then(Value::as_u64)
                .map(|value| value != 0),
        };
        Ok((parsed != ReolinkDoorbellAudioSettings::default()).then_some(parsed))
    }

    /// Updates supported fields in `SetAudioCfg`. UNTESTED ON HARDWARE.
    fn set_doorbell_audio_settings(
        &self,
        channel: u32,
        settings: &ReolinkDoorbellAudioSettings,
    ) -> anyhow::Result<()> {
        let mut audio = Map::new();
        audio.insert("channel".to_owned(), Value::from(channel));
        insert_bounded_volume(
            &mut audio,
            "talkAndReplyVolume",
            settings.talk_and_reply_volume,
        )?;
        insert_bounded_volume(&mut audio, "visitorVolume", settings.visitor_volume)?;
        insert_bounded_volume(&mut audio, "volume", settings.speaker_volume)?;
        if let Some(enabled) = settings.button_sound_enabled {
            audio.insert(
                "visitorLoudspeaker".to_owned(),
                Value::from(u8::from(enabled)),
            );
        }
        anyhow::ensure!(audio.len() > 1, "no doorbell audio fields specified");
        self.api_call(
            "SetAudioCfg",
            Some(Value::Object(Map::from_iter([(
                "AudioCfg".to_owned(),
                Value::Object(audio),
            )]))),
        )?;
        Ok(())
    }

    /// Reads doorbell status/ring indicator LED via `GetPowerLed`. UNTESTED ON HARDWARE.
    pub(crate) fn get_doorbell_led(&self, channel: u32) -> anyhow::Result<Option<bool>> {
        let led = self.get_power_led(channel)?;
        if !led.is_object() {
            return Ok(None);
        }
        anyhow::ensure!(
            reply_channel_matches(&led, channel),
            "GetPowerLed object channel mismatch"
        );
        let state = led.get("state").and_then(Value::as_str).map(str::trim);
        Ok(match state {
            Some(s) if s.eq_ignore_ascii_case("on") => Some(true),
            Some(s) if s.eq_ignore_ascii_case("off") => Some(false),
            _ => None,
        })
    }

    /// Updates doorbell status/ring indicator LED via `SetPowerLed`. UNTESTED ON HARDWARE.
    pub(crate) fn set_doorbell_led(&self, channel: u32, enabled: bool) -> anyhow::Result<()> {
        self.set_power_led(channel, if enabled { "On" } else { "Off" })
    }

    /// Reads all supported doorbell settings for `channel`. UNTESTED ON HARDWARE.
    pub(crate) fn get_doorbell_settings(
        &self,
        channel: u32,
    ) -> anyhow::Result<ReolinkDoorbellSettings> {
        let audio = self.get_doorbell_audio_settings(channel).ok().flatten();
        let auto_reply = self.get_auto_reply(channel).ok().flatten();
        let indicator_led_enabled = self.get_doorbell_led(channel).ok().flatten();
        if audio.is_none() && auto_reply.is_none() {
            anyhow::bail!("doorbell settings are unavailable on channel {channel}");
        }
        Ok(ReolinkDoorbellSettings {
            auto_reply,
            talk_and_reply_volume: audio.and_then(|a| a.talk_and_reply_volume),
            visitor_volume: audio.and_then(|a| a.visitor_volume),
            speaker_volume: audio.and_then(|a| a.speaker_volume),
            button_sound_enabled: audio.and_then(|a| a.button_sound_enabled),
            indicator_led_enabled,
        })
    }

    /// Applies requested doorbell setting updates and reads back the resulting state. UNTESTED ON HARDWARE.
    pub(crate) fn set_doorbell_settings(
        &self,
        channel: u32,
        update: &ReolinkDoorbellSettings,
    ) -> anyhow::Result<ReolinkDoorbellSettings> {
        if let Some(auto_reply) = &update.auto_reply {
            self.set_auto_reply(channel, auto_reply)?;
        }
        let audio_update = ReolinkDoorbellAudioSettings {
            talk_and_reply_volume: update.talk_and_reply_volume,
            visitor_volume: update.visitor_volume,
            speaker_volume: update.speaker_volume,
            button_sound_enabled: update.button_sound_enabled,
        };
        if audio_update != ReolinkDoorbellAudioSettings::default() {
            self.set_doorbell_audio_settings(channel, &audio_update)?;
        }
        if let Some(led) = update.indicator_led_enabled {
            self.set_doorbell_led(channel, led)?;
        }
        self.get_doorbell_settings(channel)
    }

    /// Reads hardwired chime type without modifying hardware state. UNTESTED ON HARDWARE.
    pub(crate) fn get_hardwired_chime_type(
        &self,
        channel: u32,
    ) -> anyhow::Result<ReolinkHardwiredChimeType> {
        let reply = self.api_call(
            "GetDingDongCtrl",
            Some(serde_json::json!({ "channel": channel })),
        )?;
        anyhow::ensure!(
            reply_channel_matches(&reply, channel),
            "GetDingDongCtrl channel mismatch"
        );
        let ctrl = reply.get("DingDongCtrl").unwrap_or(&reply);
        anyhow::ensure!(
            reply_channel_matches(ctrl, channel),
            "GetDingDongCtrl object channel mismatch"
        );
        Ok(ctrl.get("type").and_then(Value::as_str).map_or(
            ReolinkHardwiredChimeType::Unknown,
            ReolinkHardwiredChimeType::from_wire,
        ))
    }

    /// Updates hardwired chime type (`SetDingDongCtrl`). Only invoke from explicit admin action.
    /// UNTESTED ON HARDWARE.
    pub(crate) fn set_hardwired_chime_type(
        &self,
        channel: u32,
        kind: ReolinkHardwiredChimeType,
    ) -> anyhow::Result<()> {
        let wire = kind
            .to_wire()
            .ok_or_else(|| anyhow::anyhow!("hardwired chime type must be specified"))?;
        let param = serde_json::json!({
            "DingDongCtrl": {
                "channel": channel,
                "type": wire,
            }
        });
        self.api_call("SetDingDongCtrl", Some(param))?;
        Ok(())
    }

    /// Reads paired wireless chime and hardwired chime settings. UNTESTED ON HARDWARE.
    pub(crate) fn get_chime_settings(
        &self,
        channel: u32,
        chime_id: Option<&str>,
    ) -> anyhow::Result<ReolinkChimeSettings> {
        let resolved = self.resolve_chime_id(channel, chime_id)?;
        let hardwired = self.get_hardwired_chime_type(channel).unwrap_or_default();
        let Some((id, display_name)) = resolved else {
            anyhow::ensure!(
                hardwired != ReolinkHardwiredChimeType::Unknown,
                "no wireless or hardwired chime found on channel {channel}"
            );
            return Ok(ReolinkChimeSettings {
                hardwired_chime_type: hardwired,
                ..ReolinkChimeSettings::default()
            });
        };
        let (opt_name, volume, led_enabled) = self.read_ding_dong_params(channel, &id);
        let event_rules = self.read_ding_dong_cfg(channel, &id);
        let silent_secs = self.read_ding_dong_silent(channel, &id);
        Ok(ReolinkChimeSettings {
            chime_id: Some(id),
            display_name: opt_name.or(display_name),
            volume,
            led_enabled,
            silent_secs,
            event_rules,
            hardwired_chime_type: hardwired,
        })
    }

    /// Applies explicit wireless/hardwired chime settings and reads back updated state.
    /// UNTESTED ON HARDWARE.
    pub(crate) fn set_chime_settings(
        &self,
        channel: u32,
        update: &ReolinkChimeUpdate<'_>,
    ) -> anyhow::Result<ReolinkChimeSettings> {
        validate_chime_update(update.volume, update.silent_secs, update.event_rules)?;
        let target_id = self.resolve_chime_id_for_update(channel, update)?;
        if let Some(id) = target_id.as_deref() {
            if update.volume.is_some() || update.led_enabled.is_some() {
                self.write_ding_dong_params(channel, id, update.volume, update.led_enabled)?;
            }
            if let Some(secs) = update.silent_secs {
                self.write_ding_dong_silent(channel, id, secs)?;
            }
            if !update.event_rules.is_empty() {
                self.write_ding_dong_cfg(channel, id, update.event_rules)?;
            }
        }
        if let Some(kind) = update
            .hardwired_chime_type
            .filter(|k| *k != ReolinkHardwiredChimeType::Unknown)
        {
            self.set_hardwired_chime_type(channel, kind)?;
        }
        self.get_chime_settings(channel, target_id.as_deref().or(update.chime_id))
    }

    fn resolve_chime_id(
        &self,
        channel: u32,
        requested: Option<&str>,
    ) -> anyhow::Result<Option<(String, Option<String>)>> {
        let chimes = self.list_chimes(channel);
        if let Some(id) = requested.filter(|s| !s.trim().is_empty()) {
            let label = chimes
                .into_iter()
                .find(|(existing_id, _)| existing_id == id)
                .map(|(_, label)| label);
            if label.is_none() {
                anyhow::bail!("chime {id} is not registered on channel {channel}");
            }
            return Ok(Some((id.to_owned(), label)));
        }
        Ok(chimes
            .into_iter()
            .next()
            .map(|(id, label)| (id, Some(label))))
    }

    fn resolve_chime_id_for_update(
        &self,
        channel: u32,
        update: &ReolinkChimeUpdate<'_>,
    ) -> anyhow::Result<Option<String>> {
        let needs_wireless = update.volume.is_some()
            || update.led_enabled.is_some()
            || update.silent_secs.is_some()
            || !update.event_rules.is_empty();
        let resolved = self
            .resolve_chime_id(channel, update.chime_id)?
            .map(|(id, _)| id);
        if needs_wireless && resolved.is_none() {
            anyhow::bail!("no paired wireless chime available on channel {channel}");
        }
        Ok(resolved)
    }

    fn list_chimes(&self, channel: u32) -> Vec<(String, String)> {
        let reply = self
            .api_call(
                "GetDingDongList",
                Some(serde_json::json!({ "channel": channel })),
            )
            .ok();
        doorbell_assets(
            reply
                .as_ref()
                .and_then(|value| channel_inventory(value, "DingDongList", channel))
                .and_then(|list| list.get("dingDong")),
            false,
            channel,
        )
    }

    fn read_ding_dong_params(
        &self,
        channel: u32,
        chime_id: &str,
    ) -> (Option<String>, Option<u8>, Option<bool>) {
        let Ok(id) = parse_id_value(chime_id) else {
            return (None, None, None);
        };
        let Ok(reply) = self.api_call(
            "DingDongOpt",
            Some(serde_json::json!({ "channel": channel, "id": id, "option": 1 })),
        ) else {
            return (None, None, None);
        };
        if !reply_channel_matches(&reply, channel) {
            return (None, None, None);
        }
        let params = reply.get("DingDongOpt").unwrap_or(&reply);
        if !reply_channel_matches(params, channel) {
            return (None, None, None);
        }
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let volume = parse_u8_field(params, "volLevel");
        let led_enabled = params
            .get("ledState")
            .and_then(Value::as_u64)
            .map(|state| state != 0);
        (name, volume, led_enabled)
    }

    fn write_ding_dong_params(
        &self,
        channel: u32,
        chime_id: &str,
        volume: Option<u8>,
        led_enabled: Option<bool>,
    ) -> anyhow::Result<()> {
        let mut param = Map::new();
        param.insert("channel".to_owned(), Value::from(channel));
        param.insert("id".to_owned(), parse_id_value(chime_id)?);
        param.insert("option".to_owned(), Value::from(2u8));
        if let Some(level) = volume {
            param.insert("volLevel".to_owned(), Value::from(level));
        }
        if let Some(led) = led_enabled {
            param.insert("ledState".to_owned(), Value::from(u8::from(led)));
        }
        self.api_call("DingDongOpt", Some(Value::Object(param)))?;
        Ok(())
    }

    fn read_ding_dong_silent(&self, channel: u32, chime_id: &str) -> Option<u32> {
        let id = parse_id_value(chime_id).ok()?;
        let reply = self
            .api_call(
                "GetDingDongSilent",
                Some(serde_json::json!({ "channel": channel, "id": id })),
            )
            .ok()?;
        if !reply_channel_matches(&reply, channel) {
            return None;
        }
        let silent = reply.get("DingDongSilent").unwrap_or(&reply);
        if !reply_channel_matches(silent, channel) {
            return None;
        }
        silent
            .get("time")
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok())
    }

    fn write_ding_dong_silent(
        &self,
        channel: u32,
        chime_id: &str,
        secs: u32,
    ) -> anyhow::Result<()> {
        let id = parse_id_value(chime_id)?;
        let param = serde_json::json!({
            "channel": channel,
            "id": id,
            "time": secs,
        });
        self.api_call("SetDingDongSilent", Some(param))?;
        Ok(())
    }

    fn read_ding_dong_cfg(&self, channel: u32, chime_id: &str) -> Vec<ReolinkChimeEventRule> {
        let Ok(id) = parse_id_value(chime_id) else {
            return Vec::new();
        };
        let Ok(reply) = self.api_call(
            "GetDingDongCfg",
            Some(serde_json::json!({ "channel": channel, "id": id })),
        ) else {
            return Vec::new();
        };
        if !reply_channel_matches(&reply, channel) {
            return Vec::new();
        }
        let cfg = reply.get("DingDongCfg").unwrap_or(&reply);
        if !reply_channel_matches(cfg, channel) {
            return Vec::new();
        }
        let Some(entries) = cfg.get("typeList").and_then(Value::as_array) else {
            return Vec::new();
        };
        entries
            .iter()
            .take(CHIME_EVENT_RULES_MAX)
            .filter_map(parse_chime_event_rule)
            .collect()
    }

    fn write_ding_dong_cfg(
        &self,
        channel: u32,
        chime_id: &str,
        rules: &[ReolinkChimeEventRule],
    ) -> anyhow::Result<()> {
        let id = parse_id_value(chime_id)?;
        let type_list: Vec<Value> = rules
            .iter()
            .map(|rule| {
                serde_json::json!({
                    "type": rule.event_kind,
                    "valid": u8::from(rule.enabled),
                    "musicId": rule.music_id,
                })
            })
            .collect();
        let param = serde_json::json!({
            "channel": channel,
            "id": id,
            "typeList": type_list,
        });
        self.api_call("SetDingDongCfg", Some(param))?;
        Ok(())
    }
}

fn parse_chime_event_rule(entry: &Value) -> Option<ReolinkChimeEventRule> {
    let event_kind = entry
        .get("type")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= CHIME_EVENT_KIND_BYTES_MAX)?
        .to_owned();
    let enabled = entry
        .get("valid")
        .and_then(Value::as_u64)
        .is_some_and(|v| v != 0);
    let music_id = entry
        .get("musicId")
        .and_then(Value::as_i64)
        .and_then(|v| i32::try_from(v).ok())
        .unwrap_or(0);
    Some(ReolinkChimeEventRule {
        event_kind,
        enabled,
        music_id,
    })
}

fn parse_u8_field(object: &Value, key: &str) -> Option<u8> {
    object
        .get(key)
        .and_then(Value::as_u64)
        .and_then(|v| u8::try_from(v).ok())
}

fn value_to_id(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if let Some(s) = value.as_str() {
        return Some(s.to_owned());
    }
    value.as_u64().map(|n| n.to_string())
}

pub fn parse_id_value(raw: &str) -> anyhow::Result<Value> {
    let trimmed = raw.trim();
    anyhow::ensure!(
        !trimmed.is_empty() && trimmed.len() <= super::DOORBELL_ASSET_TEXT_BYTES_MAX,
        "chime or quick-reply identifier is empty or too long"
    );
    Ok(trimmed
        .parse::<u64>()
        .map_or_else(|_| Value::String(trimmed.to_owned()), Value::from))
}

fn insert_bounded_volume(
    audio: &mut Map<String, Value>,
    field: &str,
    value: Option<u8>,
) -> anyhow::Result<()> {
    let Some(level) = value else {
        return Ok(());
    };
    anyhow::ensure!(
        level <= DOORBELL_VOLUME_MAX,
        "doorbell volume {field}={level} exceeds max {DOORBELL_VOLUME_MAX}"
    );
    audio.insert(field.to_owned(), Value::from(level));
    Ok(())
}

fn validate_chime_update(
    volume: Option<u8>,
    silent_secs: Option<u32>,
    event_rules: &[ReolinkChimeEventRule],
) -> anyhow::Result<()> {
    if let Some(level) = volume {
        anyhow::ensure!(
            level <= CHIME_VOLUME_MAX,
            "chime volume {level} exceeds max {CHIME_VOLUME_MAX}"
        );
    }
    if let Some(secs) = silent_secs {
        anyhow::ensure!(
            secs <= CHIME_SILENT_MAX_SECS,
            "chime silent_secs {secs} exceeds max {CHIME_SILENT_MAX_SECS}"
        );
    }
    anyhow::ensure!(
        event_rules.len() <= CHIME_EVENT_RULES_MAX,
        "chime event_rules length {0} exceeds max {CHIME_EVENT_RULES_MAX}",
        event_rules.len()
    );
    for rule in event_rules {
        let kind = rule.event_kind.trim();
        anyhow::ensure!(
            !kind.is_empty() && kind.len() <= CHIME_EVENT_KIND_BYTES_MAX,
            "invalid chime event_kind"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    #[test]
    fn doorbell_and_chime_settings_validate_ranges_before_network_io() {
        let client = ReolinkClient::new_with_http_port(IpAddr::V4(Ipv4Addr::LOCALHOST), Some(1));
        assert!(
            client
                .set_doorbell_settings(
                    0,
                    &ReolinkDoorbellSettings {
                        visitor_volume: Some(101),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert!(
            client
                .set_auto_reply(
                    0,
                    &ReolinkAutoReply {
                        enabled: true,
                        file_id: "1".into(),
                        timeout_secs: AUTO_REPLY_TIMEOUT_MAX_SECS + 1,
                    }
                )
                .is_err()
        );
        assert!(
            client
                .set_chime_settings(
                    0,
                    &ReolinkChimeUpdate {
                        chime_id: Some("c1"),
                        volume: Some(5),
                        ..Default::default()
                    }
                )
                .is_err()
        );
        assert!(
            client
                .set_chime_settings(
                    0,
                    &ReolinkChimeUpdate {
                        chime_id: Some("c1"),
                        silent_secs: Some(CHIME_SILENT_MAX_SECS + 1),
                        ..Default::default()
                    }
                )
                .is_err()
        );
    }

    #[test]
    fn capability_probe_never_mutates_hardwired_chime_and_doorbell_settings_round_trip() {
        #[derive(Default)]
        struct State {
            auto_reply_enable: u8,
            auto_reply_file: u64,
            auto_reply_timeout: u64,
            talk_vol: u64,
            visitor_vol: u64,
            speaker_vol: u64,
            button_sound: u64,
            led_on: bool,
            chime_vol: u64,
            chime_led: u64,
            chime_silent: u64,
            hardwired: String,
        }
        let state = Arc::new(Mutex::new(State {
            auto_reply_enable: 0,
            auto_reply_file: 1,
            auto_reply_timeout: 10,
            talk_vol: 70,
            visitor_vol: 80,
            speaker_vol: 90,
            button_sound: 1,
            led_on: true,
            chime_vol: 2,
            chime_led: 1,
            chime_silent: 0,
            hardwired: "mechanical".into(),
        }));
        let set_ctrl_seen = Arc::new(AtomicBool::new(false));
        let st = Arc::clone(&state);
        let ctrl_seen = Arc::clone(&set_ctrl_seen);
        let server = rouille::Server::new("127.0.0.1:0", move |request| {
            let cmd = request.get_param("cmd").unwrap_or_default();
            let mut body = String::new();
            request.data().unwrap().read_to_string(&mut body).unwrap();
            let json_body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let param = &json_body[0]["param"];
            let mut guard = st.lock().unwrap();
            let value = match cmd.as_str() {
                "GetAbility" => serde_json::json!({
                    "Ability": { "abilityChn": [{ "talkCfg": { "permit": 1 }, "audioCfg": { "permit": 1 } }] }
                }),
                "GetEvents" => serde_json::json!({ "Events": { "visitor": { "support": 1, "alarm_state": 1, "channel": 1 } } }),
                "GetAudioFileList" => serde_json::json!({ "AudioFileList": { "supportAudioPlay": 1, "audioFile": [{ "id": 1, "name": "Wait" }] } }),
                "GetAutoReply" => serde_json::json!({ "AutoReply": { "enable": guard.auto_reply_enable, "fileId": guard.auto_reply_file, "timeout": guard.auto_reply_timeout } }),
                "SetAutoReply" => {
                    let ar = &param["AutoReply"];
                    guard.auto_reply_enable = ar["enable"].as_u64().unwrap() as u8;
                    guard.auto_reply_file = ar["fileId"].as_u64().unwrap();
                    guard.auto_reply_timeout = ar["timeout"].as_u64().unwrap();
                    serde_json::json!({})
                }
                "GetAudioCfg" => serde_json::json!({ "AudioCfg": { "channel": 1, "talkAndReplyVolume": guard.talk_vol, "visitorVolume": guard.visitor_vol, "volume": guard.speaker_vol, "visitorLoudspeaker": guard.button_sound } }),
                "SetAudioCfg" => {
                    let ac = &param["AudioCfg"];
                    if let Some(v) = ac.get("talkAndReplyVolume").and_then(Value::as_u64) { guard.talk_vol = v; }
                    if let Some(v) = ac.get("visitorVolume").and_then(Value::as_u64) { guard.visitor_vol = v; }
                    if let Some(v) = ac.get("volume").and_then(Value::as_u64) { guard.speaker_vol = v; }
                    if let Some(v) = ac.get("visitorLoudspeaker").and_then(Value::as_u64) { guard.button_sound = v; }
                    serde_json::json!({})
                }
                "GetPowerLed" => serde_json::json!({ "PowerLed": { "state": if guard.led_on { "On" } else { "Off" } } }),
                "SetPowerLed" => {
                    guard.led_on = param["PowerLed"]["state"].as_str() == Some("On");
                    serde_json::json!({})
                }
                "GetDingDongList" => serde_json::json!({ "DingDongList": { "dingDong": [{ "id": "c1", "name": "Hall" }] } }),
                "DingDongOpt" if param["option"].as_u64() == Some(1) => serde_json::json!({ "DingDongOpt": { "name": "Hall", "volLevel": guard.chime_vol, "ledState": guard.chime_led } }),
                "DingDongOpt" if param["option"].as_u64() == Some(2) => {
                    if let Some(v) = param.get("volLevel").and_then(Value::as_u64) { guard.chime_vol = v; }
                    if let Some(v) = param.get("ledState").and_then(Value::as_u64) { guard.chime_led = v; }
                    serde_json::json!({})
                }
                "GetDingDongSilent" => serde_json::json!({ "DingDongSilent": { "time": guard.chime_silent } }),
                "SetDingDongSilent" => {
                    guard.chime_silent = param["time"].as_u64().unwrap();
                    serde_json::json!({})
                }
                "GetDingDongCfg" => serde_json::json!({ "DingDongCfg": { "typeList": [{ "type": "visitor", "valid": 1, "musicId": 2 }] } }),
                "GetDingDongCtrl" => serde_json::json!({ "DingDongCtrl": { "type": guard.hardwired } }),
                "SetDingDongCtrl" => {
                    ctrl_seen.store(true, Ordering::Release);
                    guard.hardwired = param["DingDongCtrl"]["type"].as_str().unwrap().to_owned();
                    serde_json::json!({})
                }
                _ => serde_json::json!({}),
            };
            rouille::Response::json(&serde_json::json!([{ "cmd": cmd, "code": 0, "value": value }]))
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let client = ReolinkClient::new_with_http_port(IpAddr::V4(Ipv4Addr::LOCALHOST), Some(port));

        let caps = client.get_doorbell_capabilities(1, "admin").unwrap();
        assert!(!set_ctrl_seen.load(Ordering::Acquire));
        assert!(caps.doorbell_led && caps.hardwired_chime && caps.chime_settings);
        assert_eq!(client.get_visitor_alarm_state(1).unwrap(), Some(true));

        let updated = client
            .set_doorbell_settings(
                1,
                &ReolinkDoorbellSettings {
                    auto_reply: Some(ReolinkAutoReply {
                        enabled: true,
                        file_id: "2".into(),
                        timeout_secs: 25,
                    }),
                    talk_and_reply_volume: Some(65),
                    visitor_volume: Some(55),
                    speaker_volume: Some(75),
                    button_sound_enabled: Some(false),
                    indicator_led_enabled: Some(false),
                },
            )
            .unwrap();
        assert_eq!(updated.talk_and_reply_volume, Some(65));
        assert_eq!(updated.visitor_volume, Some(55));
        assert_eq!(updated.speaker_volume, Some(75));
        assert_eq!(updated.button_sound_enabled, Some(false));
        assert_eq!(updated.indicator_led_enabled, Some(false));
        assert_eq!(
            updated.auto_reply,
            Some(ReolinkAutoReply {
                enabled: true,
                file_id: "2".into(),
                timeout_secs: 25,
            })
        );

        let chime = client
            .set_chime_settings(
                1,
                &ReolinkChimeUpdate {
                    chime_id: Some("c1"),
                    volume: Some(4),
                    led_enabled: Some(false),
                    silent_secs: Some(600),
                    event_rules: &[],
                    hardwired_chime_type: Some(ReolinkHardwiredChimeType::DigitalPositive),
                },
            )
            .unwrap();
        assert!(set_ctrl_seen.load(Ordering::Acquire));
        assert_eq!(chime.volume, Some(4));
        assert_eq!(chime.led_enabled, Some(false));
        assert_eq!(chime.silent_secs, Some(600));
        assert_eq!(
            chime.hardwired_chime_type,
            ReolinkHardwiredChimeType::DigitalPositive
        );

        stop.send(()).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn non_doorbell_power_led_does_not_enable_doorbell_capabilities_or_settings() {
        let server = rouille::Server::new("127.0.0.1:0", move |request| {
            let cmd = request.get_param("cmd").unwrap_or_default();
            let value = match cmd.as_str() {
                "GetAbility" => serde_json::json!({
                    "Ability": { "abilityChn": [{ "talkCfg": { "permit": 1 }, "audioCfg": { "permit": 1 } }] }
                }),
                "GetPowerLed" => serde_json::json!({ "PowerLed": { "state": "On" } }),
                "GetAudioCfg" => serde_json::json!({ "AudioCfg": { "channel": 0, "audioType": "aac" } }),
                _ => serde_json::json!({}),
            };
            rouille::Response::json(&serde_json::json!([{ "cmd": cmd, "code": 0, "value": value }]))
        })
        .unwrap();
        let port = server.server_addr().port();
        let (worker, stop) = server.stoppable();
        let client = ReolinkClient::new_with_http_port(IpAddr::V4(Ipv4Addr::LOCALHOST), Some(port));

        let caps = client.get_doorbell_capabilities(0, "RLC-810A").unwrap();
        assert!(!caps.doorbell_flags().any());
        assert!(!caps.doorbell_led);
        assert!(client.get_doorbell_settings(0).is_err());

        stop.send(()).unwrap();
        worker.join().unwrap();
    }
}
