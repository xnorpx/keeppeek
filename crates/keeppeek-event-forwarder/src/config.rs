use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use url::Url;

const DEFAULT_OUTBOX_MAX_MB: u64 = 64;
const DEFAULT_RETRY_MIN_MS: u64 = 250;
const DEFAULT_RETRY_MAX_MS: u64 = 30_000;
const DEFAULT_HOME_ASSISTANT_DISCOVERY_PREFIX: &str = "homeassistant";
const DEFAULT_HOME_ASSISTANT_EVENT_EXPIRY_SECS: u32 = 30;
const MIN_HOME_ASSISTANT_EVENT_EXPIRY_SECS: u32 = 5;
const MAX_HOME_ASSISTANT_EVENT_EXPIRY_SECS: u32 = 3_600;
const MAX_DISCOVERY_PREFIX_BYTES: usize = 128;
pub const MQTT_PASSWORD_SECRET: &str = "MQTT_PASSWORD";

/// Opt-in Home Assistant MQTT Discovery settings under `[event_forwarder.mqtt.home_assistant]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct HomeAssistantDiscoveryConfig {
    pub enabled: bool,
    pub discovery_prefix: String,
    pub event_expiry_secs: u32,
}

impl HomeAssistantDiscoveryConfig {
    #[must_use]
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        validate_discovery_prefix(&self.discovery_prefix)?;
        if !(MIN_HOME_ASSISTANT_EVENT_EXPIRY_SECS..=MAX_HOME_ASSISTANT_EVENT_EXPIRY_SECS)
            .contains(&self.event_expiry_secs)
        {
            anyhow::bail!(
                "Home Assistant MQTT event_expiry_secs must be between {MIN_HOME_ASSISTANT_EVENT_EXPIRY_SECS} and {MAX_HOME_ASSISTANT_EVENT_EXPIRY_SECS}"
            );
        }
        Ok(())
    }
}

impl Default for HomeAssistantDiscoveryConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            discovery_prefix: DEFAULT_HOME_ASSISTANT_DISCOVERY_PREFIX.to_owned(),
            event_expiry_secs: DEFAULT_HOME_ASSISTANT_EVENT_EXPIRY_SECS,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct EventForwarderConfig {
    pub mqtt: MqttForwarderConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct MqttForwarderConfig {
    #[serde(default = "default_configuration_revision")]
    pub revision: u64,
    pub enabled: bool,
    pub broker_url: String,
    pub client_id: String,
    pub instance_id: String,
    pub forwarder_id: String,
    pub topic_prefix: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub tls_ca_path: Option<PathBuf>,
    pub qos: u8,
    pub retain_events: bool,
    pub retain_health: bool,
    pub outbox_max_mb: u64,
    pub retry_min_ms: u64,
    pub retry_max_ms: u64,
    #[serde(
        default,
        skip_serializing_if = "HomeAssistantDiscoveryConfig::is_default"
    )]
    pub home_assistant: HomeAssistantDiscoveryConfig,
}

impl MqttForwarderConfig {
    pub fn validate(&self) -> anyhow::Result<()> {
        let broker_url = Url::parse(&self.broker_url)
            .map_err(|error| anyhow::anyhow!("MQTT broker URL is invalid: {error}"))?;
        if !matches!(broker_url.scheme(), "mqtt" | "mqtts") {
            anyhow::bail!("MQTT broker URL scheme must be mqtt or mqtts");
        }
        if broker_url.host_str().is_none() {
            anyhow::bail!("MQTT broker URL must include a host");
        }
        if !broker_url.username().is_empty() || broker_url.password().is_some() {
            anyhow::bail!("MQTT credentials must use the username and password fields");
        }
        if broker_url.path() != "" && broker_url.path() != "/" {
            anyhow::bail!("MQTT broker URL cannot include a path");
        }
        if broker_url.query().is_some() || broker_url.fragment().is_some() {
            anyhow::bail!("MQTT broker URL cannot include a query or fragment");
        }
        validate_identifier(&self.client_id, "MQTT client ID")?;
        validate_identifier(&self.instance_id, "MQTT instance ID")?;
        validate_identifier(&self.forwarder_id, "MQTT forwarder ID")?;
        if self.topic_prefix.is_empty()
            || self.topic_prefix.len() > 512
            || self.topic_prefix.starts_with('/')
            || self.topic_prefix.ends_with('/')
            || self.topic_prefix.contains(['\0', '+', '#'])
        {
            anyhow::bail!(
                "MQTT topic prefix must contain 1 to 512 bytes without leading or trailing slashes, NUL, +, or #"
            );
        }
        if self.qos > 2 {
            anyhow::bail!("MQTT QoS must be 0, 1, or 2");
        }
        if self.outbox_max_mb == 0 || self.outbox_max_mb > 65_536 {
            anyhow::bail!("MQTT outbox limit must be between 1 and 65536 MiB");
        }
        if self.retry_min_ms == 0 || self.retry_min_ms > self.retry_max_ms {
            anyhow::bail!("MQTT retry minimum must be nonzero and cannot exceed its maximum");
        }
        if self.retry_max_ms > 3_600_000 {
            anyhow::bail!("MQTT retry maximum cannot exceed one hour");
        }
        if broker_url.scheme() == "mqtt" && self.tls_ca_path.is_some() {
            anyhow::bail!("MQTT TLS trust can only be configured for an mqtts broker URL");
        }
        if self.password.is_some() && self.username.is_none() {
            anyhow::bail!("MQTT password requires a username");
        }
        self.home_assistant.validate()?;
        Ok(())
    }
}

impl Default for MqttForwarderConfig {
    fn default() -> Self {
        Self {
            revision: default_configuration_revision(),
            enabled: false,
            broker_url: "mqtt://127.0.0.1:1883".to_owned(),
            client_id: "keeppeek".to_owned(),
            instance_id: "home-nvr".to_owned(),
            forwarder_id: "mqtt".to_owned(),
            topic_prefix: "keeppeek".to_owned(),
            username: None,
            password: None,
            tls_ca_path: None,
            qos: 1,
            retain_events: false,
            retain_health: true,
            outbox_max_mb: DEFAULT_OUTBOX_MAX_MB,
            retry_min_ms: DEFAULT_RETRY_MIN_MS,
            retry_max_ms: DEFAULT_RETRY_MAX_MS,
            home_assistant: HomeAssistantDiscoveryConfig::default(),
        }
    }
}

const fn default_configuration_revision() -> u64 {
    1
}

fn validate_identifier(value: &str, label: &str) -> anyhow::Result<()> {
    if value.is_empty() || value.len() > 128 || value.contains(['\0', '/', '+', '#']) {
        anyhow::bail!("{label} must contain 1 to 128 bytes without NUL, /, +, or #");
    }
    Ok(())
}

fn validate_discovery_prefix(prefix: &str) -> anyhow::Result<()> {
    let has_control = prefix.bytes().any(|byte| byte < 0x20 || byte == 0x7f);
    let has_empty_segment = prefix.contains("//");
    if prefix.is_empty()
        || prefix.len() > MAX_DISCOVERY_PREFIX_BYTES
        || prefix.starts_with('/')
        || prefix.ends_with('/')
        || has_empty_segment
        || has_control
        || prefix.contains(['+', '#', '\0'])
    {
        anyhow::bail!(
            "Home Assistant MQTT discovery_prefix must contain 1 to {MAX_DISCOVERY_PREFIX_BYTES} bytes without leading, trailing, or empty slashes, control characters, +, or #"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_plain_local_configuration() {
        let config = MqttForwarderConfig::default();
        config.validate().unwrap();
    }

    #[test]
    fn accepts_authenticated_tls_configuration() {
        let config = MqttForwarderConfig {
            broker_url: "mqtts://broker.home.example:8883".to_owned(),
            username: Some("keeppeek".to_owned()),
            password: Some("{secret:MQTT_PASSWORD}".to_owned()),
            tls_ca_path: Some(PathBuf::from("/etc/keeppeek/mqtt-ca.pem")),
            ..MqttForwarderConfig::default()
        };
        config.validate().unwrap();
    }

    #[test]
    fn rejects_credentials_in_broker_url() {
        let config = MqttForwarderConfig {
            broker_url: "mqtts://operator:secret@broker.example:8883".to_owned(),
            ..MqttForwarderConfig::default()
        };
        assert_eq!(
            config.validate().unwrap_err().to_string(),
            "MQTT credentials must use the username and password fields"
        );
    }

    #[test]
    fn rejects_topic_wildcards() {
        let config = MqttForwarderConfig {
            topic_prefix: "keeppeek/+/events".to_owned(),
            ..MqttForwarderConfig::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn home_assistant_discovery_defaults_and_skips_serialization() {
        let config = MqttForwarderConfig::default();
        assert!(!config.home_assistant.enabled);
        assert_eq!(config.home_assistant.discovery_prefix, "homeassistant");
        assert_eq!(config.home_assistant.event_expiry_secs, 30);
        assert!(config.home_assistant.is_default());
        let serialized = toml::Value::try_from(&config).unwrap();
        assert!(serialized.get("home_assistant").is_none());
    }

    #[test]
    fn home_assistant_discovery_accepts_custom_valid_settings() {
        let config = MqttForwarderConfig {
            home_assistant: HomeAssistantDiscoveryConfig {
                enabled: true,
                discovery_prefix: "ha/discovery".to_owned(),
                event_expiry_secs: 60,
            },
            ..MqttForwarderConfig::default()
        };
        config.validate().unwrap();
        let serialized = toml::Value::try_from(&config).unwrap();
        assert!(serialized.get("home_assistant").is_some());
    }

    #[test]
    fn home_assistant_discovery_rejects_invalid_prefix_and_expiry() {
        let long_prefix = "a".repeat(MAX_DISCOVERY_PREFIX_BYTES + 1);
        for prefix in [
            "",
            "/homeassistant",
            "homeassistant/",
            "ha//discovery",
            "ha/+/discovery",
            "ha/#",
            "ha\0prefix",
            long_prefix.as_str(),
        ] {
            let config = MqttForwarderConfig {
                home_assistant: HomeAssistantDiscoveryConfig {
                    enabled: true,
                    discovery_prefix: prefix.to_owned(),
                    event_expiry_secs: 30,
                },
                ..MqttForwarderConfig::default()
            };
            assert!(
                config.validate().is_err(),
                "expected prefix {prefix:?} to fail validation"
            );
        }

        for expiry in [4, 3_601] {
            let config = MqttForwarderConfig {
                home_assistant: HomeAssistantDiscoveryConfig {
                    enabled: true,
                    discovery_prefix: "homeassistant".to_owned(),
                    event_expiry_secs: expiry,
                },
                ..MqttForwarderConfig::default()
            };
            assert!(
                config.validate().is_err(),
                "expected expiry {expiry} to fail validation"
            );
        }
    }
}
