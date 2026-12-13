//! Configuration types and validation for HomeKit HAP camera export.
//!
//! All HomeKit settings live under the `[homekit]` table in `config.toml`, with per-camera
//! opt-in entries stored in `[homekit.cameras."<profile_identity>"]` keyed by each camera's
//! stable `profile_identity`.

use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    net::IpAddr,
};

/// Minimum unprivileged TCP port permitted for HomeKit accessory listeners.
pub const MIN_HOMEKIT_PORT: u16 = 1_024;
/// Default first TCP port in the HomeKit dynamic allocation range.
pub const DEFAULT_HOMEKIT_PORT_START: u16 = 32_000;
/// Default last TCP port in the HomeKit dynamic allocation range.
pub const DEFAULT_HOMEKIT_PORT_END: u16 = 32_063;
/// Maximum inclusive number of TCP ports permitted in the allocation range.
pub const MAX_HOMEKIT_PORT_SPAN: u32 = 256;
/// Maximum number of per-camera HomeKit entries permitted in configuration.
pub const MAX_HOMEKIT_CAMERAS: usize = 256;
/// Maximum length of a camera profile identity key in bytes.
pub const MAX_HOMEKIT_PROFILE_IDENTITY_BYTES: usize = 128;
/// Maximum character count of a custom HomeKit accessory name.
pub const MAX_HOMEKIT_CAMERA_NAME_CHARS: usize = 64;

const _: () = {
    assert!(DEFAULT_HOMEKIT_PORT_START >= MIN_HOMEKIT_PORT);
    assert!(DEFAULT_HOMEKIT_PORT_END >= DEFAULT_HOMEKIT_PORT_START);
    assert!(
        (DEFAULT_HOMEKIT_PORT_END as u32 - DEFAULT_HOMEKIT_PORT_START as u32 + 1)
            <= MAX_HOMEKIT_PORT_SPAN
    );
    assert!(MAX_HOMEKIT_CAMERAS > 0);
    assert!(MAX_HOMEKIT_CAMERA_NAME_CHARS > 0);
};

/// Protocol profile controlling which HomeKit camera transports are advertised.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum HomeKitProfile {
    /// Classic HAP camera streaming over H.264 RTP/SRTP and Opus audio.
    #[default]
    #[serde(rename = "legacy")]
    Legacy,
    /// Opt-in preview gate for experimental 2026 HomeKit camera transports.
    #[serde(rename = "experimental_2026", alias = "experimental-2026")]
    Experimental2026,
}

/// Preferred KeepPeek video stream variant exported to HomeKit for a camera.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeKitStreamPreference {
    /// Selects the best compatible stream automatically (preferring native H.264).
    #[default]
    Auto,
    /// Exports the camera's main stream.
    Main,
    /// Exports the camera's sub stream.
    Sub,
}

/// Per-camera HomeKit export settings stored under `[homekit.cameras."<profile_identity>"]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct CameraHomeKitConfig {
    /// Explicit per-camera opt-in flag; global HomeKit enable never exports disabled cameras.
    pub enabled: bool,
    /// Optional custom accessory display name shown in Apple Home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Optional explicit TCP port (`>= 1024`) pinned for this accessory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Preferred KeepPeek stream variant for live HomeKit viewing.
    pub stream_preference: HomeKitStreamPreference,
    /// Advertises microphone audio streaming when `true`.
    #[serde(default = "default_true")]
    pub audio_enabled: bool,
    /// Advertises a HomeKit motion sensor service when `true`.
    #[serde(default = "default_true")]
    pub motion_enabled: bool,
}

impl Default for CameraHomeKitConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            name: None,
            port: None,
            stream_preference: HomeKitStreamPreference::Auto,
            audio_enabled: true,
            motion_enabled: true,
        }
    }
}

impl CameraHomeKitConfig {
    /// Validates per-camera HomeKit settings for `profile_identity`.
    ///
    /// # Errors
    /// Returns an error when `name` is empty, contains control characters, or exceeds
    /// [`MAX_HOMEKIT_CAMERA_NAME_CHARS`], or when `port` is below [`MIN_HOMEKIT_PORT`].
    pub fn validate(&self, profile_identity: &str) -> anyhow::Result<()> {
        if let Some(name) = &self.name {
            let trimmed = name.trim();
            anyhow::ensure!(
                !trimmed.is_empty()
                    && trimmed.chars().count() <= MAX_HOMEKIT_CAMERA_NAME_CHARS
                    && !trimmed.chars().any(char::is_control),
                "HomeKit camera '{profile_identity}' name must contain 1 to {MAX_HOMEKIT_CAMERA_NAME_CHARS} printable characters"
            );
        }
        if let Some(port) = self.port {
            anyhow::ensure!(
                port >= MIN_HOMEKIT_PORT,
                "HomeKit camera '{profile_identity}' port must be at least {MIN_HOMEKIT_PORT}"
            );
        }
        Ok(())
    }

    /// Returns the trimmed custom accessory name when configured.
    #[must_use]
    pub fn trimmed_name(&self) -> Option<&str> {
        self.name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

/// Global `[homekit]` configuration section persisted in `config.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct HomeKitConfig {
    /// Enables the HomeKit HAP export subsystem.
    pub enabled: bool,
    /// Local IP address on which HAP accessories bind and advertise.
    #[serde(default = "default_homekit_bind")]
    pub bind: String,
    /// First TCP port in the automatic accessory port allocation pool.
    #[serde(default = "default_homekit_port_start")]
    pub port_start: u16,
    /// Last inclusive TCP port in the automatic accessory port allocation pool.
    #[serde(default = "default_homekit_port_end")]
    pub port_end: u16,
    /// Active HAP transport profile.
    pub profile: HomeKitProfile,
    /// Monotonic optimistic-concurrency revision incremented on every saved update.
    pub revision: u64,
    /// Per-camera opt-in settings keyed by stable camera `profile_identity`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cameras: BTreeMap<String, CameraHomeKitConfig>,
}

impl Default for HomeKitConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: default_homekit_bind(),
            port_start: default_homekit_port_start(),
            port_end: default_homekit_port_end(),
            profile: HomeKitProfile::Legacy,
            revision: 0,
            cameras: BTreeMap::new(),
        }
    }
}

impl HomeKitConfig {
    /// Returns `true` when every field equals the default disabled configuration.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Parses and returns the configured bind IP address.
    ///
    /// # Errors
    /// Returns an error when `bind` is not a valid IPv4 or IPv6 address literal.
    pub fn bind_ip(&self) -> anyhow::Result<IpAddr> {
        self.bind
            .trim()
            .parse::<IpAddr>()
            .map_err(|error| anyhow::anyhow!("HomeKit bind address is invalid: {error}"))
    }

    /// Returns `true` only when global HomeKit export and the camera entry are both enabled.
    #[must_use]
    pub fn is_camera_exported(&self, profile_identity: &str) -> bool {
        self.enabled
            && self
                .cameras
                .get(profile_identity)
                .is_some_and(|camera| camera.enabled)
    }

    /// Returns the configured camera HomeKit settings or the disabled default.
    #[must_use]
    pub fn camera(&self, profile_identity: &str) -> CameraHomeKitConfig {
        self.cameras
            .get(profile_identity)
            .cloned()
            .unwrap_or_default()
    }

    /// Validates global and per-camera HomeKit settings, bounds, and port uniqueness.
    ///
    /// # Errors
    /// Returns an error when the bind IP is invalid, the port pool is out of bounds or
    /// reversed, a camera key or setting is invalid, or two cameras share an explicit port.
    pub fn validate(&self) -> anyhow::Result<()> {
        let _ = self.bind_ip()?;
        anyhow::ensure!(
            self.port_start >= MIN_HOMEKIT_PORT,
            "HomeKit port_start must be at least {MIN_HOMEKIT_PORT}"
        );
        anyhow::ensure!(
            self.port_end >= self.port_start,
            "HomeKit port_end must be greater than or equal to port_start"
        );
        let span = u32::from(self.port_end) - u32::from(self.port_start) + 1;
        anyhow::ensure!(
            span <= MAX_HOMEKIT_PORT_SPAN,
            "HomeKit port range cannot exceed {MAX_HOMEKIT_PORT_SPAN} ports"
        );
        anyhow::ensure!(
            self.cameras.len() <= MAX_HOMEKIT_CAMERAS,
            "HomeKit camera configuration cannot exceed {MAX_HOMEKIT_CAMERAS} entries"
        );

        let mut explicit_ports = HashSet::new();
        for (profile_identity, camera) in &self.cameras {
            validate_profile_identity_key(profile_identity)?;
            camera.validate(profile_identity)?;
            if let Some(port) = camera.port {
                anyhow::ensure!(
                    explicit_ports.insert(port),
                    "HomeKit camera '{profile_identity}' duplicates explicit port {port}"
                );
            }
        }
        Ok(())
    }
}

fn validate_profile_identity_key(profile_identity: &str) -> anyhow::Result<()> {
    let trimmed = profile_identity.trim();
    anyhow::ensure!(
        !trimmed.is_empty()
            && trimmed == profile_identity
            && trimmed.len() <= MAX_HOMEKIT_PROFILE_IDENTITY_BYTES
            && !trimmed.chars().any(char::is_control),
        "HomeKit camera profile identity must contain 1 to {MAX_HOMEKIT_PROFILE_IDENTITY_BYTES} printable bytes without surrounding whitespace"
    );
    Ok(())
}

fn default_homekit_bind() -> String {
    "0.0.0.0".to_owned()
}

const fn default_homekit_port_start() -> u16 {
    DEFAULT_HOMEKIT_PORT_START
}

const fn default_homekit_port_end() -> u16 {
    DEFAULT_HOMEKIT_PORT_END
}

const fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid_and_opt_in() {
        let cfg = HomeKitConfig::default();
        assert!(!cfg.enabled);
        assert_eq!(cfg.bind, "0.0.0.0");
        assert_eq!(cfg.port_start, 32_000);
        assert_eq!(cfg.port_end, 32_063);
        assert_eq!(cfg.profile, HomeKitProfile::Legacy);
        assert_eq!(cfg.revision, 0);
        assert!(cfg.cameras.is_empty());
        assert!(cfg.is_default());
        cfg.validate().unwrap();

        let mut enabled_globally = cfg;
        enabled_globally.enabled = true;
        enabled_globally
            .cameras
            .insert("cam-a".to_owned(), CameraHomeKitConfig::default());
        assert!(
            !enabled_globally.is_camera_exported("cam-a"),
            "global enable must never export cameras with enabled = false"
        );
        assert!(!enabled_globally.is_camera_exported("cam-missing"));

        enabled_globally.cameras.get_mut("cam-a").unwrap().enabled = true;
        assert!(enabled_globally.is_camera_exported("cam-a"));
    }

    #[test]
    fn validates_bind_port_range_and_duplicate_explicit_ports() {
        let bad_bind = HomeKitConfig {
            bind: "not-an-ip".to_owned(),
            ..HomeKitConfig::default()
        };
        assert!(bad_bind.validate().is_err());

        let low_port = HomeKitConfig {
            port_start: 1_023,
            port_end: 1_040,
            ..HomeKitConfig::default()
        };
        assert!(low_port.validate().is_err());

        let reversed = HomeKitConfig {
            port_start: 32_010,
            port_end: 32_009,
            ..HomeKitConfig::default()
        };
        assert!(reversed.validate().is_err());

        let exact_max_span = HomeKitConfig {
            port_start: 32_000,
            port_end: 32_255,
            ..HomeKitConfig::default()
        };
        exact_max_span.validate().unwrap();

        let over_max_span = HomeKitConfig {
            port_start: 32_000,
            port_end: 32_256,
            ..HomeKitConfig::default()
        };
        assert!(over_max_span.validate().is_err());

        let mut duplicate_ports = HomeKitConfig::default();
        duplicate_ports.cameras.insert(
            "cam-a".to_owned(),
            CameraHomeKitConfig {
                enabled: true,
                port: Some(33_000),
                ..CameraHomeKitConfig::default()
            },
        );
        duplicate_ports.cameras.insert(
            "cam-b".to_owned(),
            CameraHomeKitConfig {
                enabled: true,
                port: Some(33_000),
                ..CameraHomeKitConfig::default()
            },
        );
        assert!(duplicate_ports.validate().is_err());

        let mut blank_name = HomeKitConfig::default();
        blank_name.cameras.insert(
            "cam-a".to_owned(),
            CameraHomeKitConfig {
                name: Some("   ".to_owned()),
                ..CameraHomeKitConfig::default()
            },
        );
        assert!(blank_name.validate().is_err());

        let mut long_name = HomeKitConfig::default();
        long_name.cameras.insert(
            "cam-a".to_owned(),
            CameraHomeKitConfig {
                name: Some("a".repeat(MAX_HOMEKIT_CAMERA_NAME_CHARS + 1)),
                ..CameraHomeKitConfig::default()
            },
        );
        assert!(long_name.validate().is_err());
    }

    #[test]
    fn toml_round_trip_preserves_profile_and_per_camera_fields() {
        let mut cfg = HomeKitConfig {
            enabled: true,
            bind: "192.168.1.50".to_owned(),
            port_start: 33_000,
            port_end: 33_031,
            profile: HomeKitProfile::Experimental2026,
            revision: 7,
            cameras: BTreeMap::new(),
        };
        cfg.cameras.insert(
            "uuid-front".to_owned(),
            CameraHomeKitConfig {
                enabled: true,
                name: Some("Front Door".to_owned()),
                port: Some(33_100),
                stream_preference: HomeKitStreamPreference::Sub,
                audio_enabled: false,
                motion_enabled: true,
            },
        );
        cfg.validate().unwrap();
        let encoded = toml::to_string_pretty(&cfg).unwrap();
        let decoded: HomeKitConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded, cfg);
    }
}
