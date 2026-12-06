//! Configuration types and validation for local FTP/SMTP camera push ingest.

use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fmt,
    net::{IpAddr, Ipv4Addr, SocketAddr},
};

const MIN_CONNECTIONS: usize = 1;
const MAX_CONNECTIONS: usize = 64;
const MIN_PAYLOAD_BYTES: usize = 64 * 1024;
const MAX_FTP_FILE_BYTES: usize = super::auth::MAX_GLOBAL_INGRESS_BYTES;
const MAX_SMTP_MESSAGE_BYTES: usize = 32 * 1024 * 1024;

const _: () = assert!(MAX_FTP_FILE_BYTES <= super::auth::MAX_GLOBAL_INGRESS_BYTES);
const MIN_IDLE_TIMEOUT_SECS: u64 = 5;
const MAX_IDLE_TIMEOUT_SECS: u64 = 300;
const MIN_PASSIVE_PORT_SPAN: u16 = 4;
const MAX_PASSIVE_PORT_SPAN: u16 = 1024;
const MAX_SOURCES: usize = 64;
const MAX_USERNAME_BYTES: usize = 64;
const MAX_PASSWORD_BYTES: usize = 128;
const MAX_SMTP_WAKE_RECORD_SECS: u64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum IngestProtocol {
    Ftp,
    Smtp,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FtpConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_ftp_bind")]
    pub bind: SocketAddr,
    #[serde(default)]
    pub public_ip: Option<Ipv4Addr>,
    #[serde(default = "default_ftp_passive_port_min")]
    pub passive_port_min: u16,
    #[serde(default = "default_ftp_passive_port_max")]
    pub passive_port_max: u16,
    #[serde(default = "default_max_connections")]
    pub max_connections: usize,
    #[serde(default = "default_ftp_max_file_bytes")]
    pub max_file_bytes: usize,
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
}

impl Default for FtpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: default_ftp_bind(),
            public_ip: None,
            passive_port_min: default_ftp_passive_port_min(),
            passive_port_max: default_ftp_passive_port_max(),
            max_connections: default_max_connections(),
            max_file_bytes: default_ftp_max_file_bytes(),
            idle_timeout_secs: default_idle_timeout_secs(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SmtpConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_smtp_bind")]
    pub bind: SocketAddr,
    #[serde(default = "default_max_connections")]
    pub max_connections: usize,
    #[serde(default = "default_smtp_max_message_bytes")]
    pub max_message_bytes: usize,
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
}

impl Default for SmtpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: default_smtp_bind(),
            max_connections: default_max_connections(),
            max_message_bytes: default_smtp_max_message_bytes(),
            idle_timeout_secs: default_idle_timeout_secs(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceConfig {
    pub ip: IpAddr,
    pub username: String,
    pub password: String,
    #[serde(default = "default_source_protocols")]
    pub protocols: Vec<IngestProtocol>,
    #[serde(default = "default_true")]
    pub sleep_when_idle: bool,
    #[serde(default = "default_true")]
    pub smtp_wake_snapshot: bool,
    #[serde(default)]
    pub smtp_wake_record_secs: u64,
}

impl fmt::Debug for SourceConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SourceConfig")
            .field("ip", &self.ip)
            .field("username", &self.username)
            .field("password_configured", &!self.password.is_empty())
            .field("protocols", &self.protocols)
            .field("sleep_when_idle", &self.sleep_when_idle)
            .field("smtp_wake_snapshot", &self.smtp_wake_snapshot)
            .field("smtp_wake_record_secs", &self.smtp_wake_record_secs)
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub ftp: FtpConfig,
    #[serde(default)]
    pub smtp: SmtpConfig,
    #[serde(default)]
    pub trusted_proxy: Option<IpAddr>,
    #[serde(default)]
    pub sources: Vec<SourceConfig>,
}

impl Config {
    /// Validates listener ports, passive range bounds, resource caps, and source identities.
    pub fn validate(&self) -> anyhow::Result<()> {
        validate_ftp_config(&self.ftp)?;
        validate_smtp_config(&self.smtp)?;
        validate_port_conflicts(&self.ftp, &self.smtp)?;
        anyhow::ensure!(
            self.trusted_proxy
                .is_none_or(|ip| !ip.is_unspecified() && !ip.is_multicast()),
            "invalid camera ingest trusted_proxy address"
        );
        validate_sources(self)
    }
}

fn validate_ftp_config(ftp: &FtpConfig) -> anyhow::Result<()> {
    anyhow::ensure!(
        ftp.passive_port_min > 0 && ftp.passive_port_max >= ftp.passive_port_min,
        "camera ingest FTP passive port range is invalid"
    );
    let span = ftp.passive_port_max - ftp.passive_port_min + 1;
    anyhow::ensure!(
        (MIN_PASSIVE_PORT_SPAN..=MAX_PASSIVE_PORT_SPAN).contains(&span),
        "camera ingest FTP passive port range must cover {MIN_PASSIVE_PORT_SPAN} to {MAX_PASSIVE_PORT_SPAN} ports"
    );
    if ftp.bind.port() != 0 {
        anyhow::ensure!(
            !(ftp.passive_port_min..=ftp.passive_port_max).contains(&ftp.bind.port()),
            "camera ingest FTP control port must not overlap passive_port_min..=passive_port_max"
        );
    }
    anyhow::ensure!(
        ftp.public_ip
            .is_none_or(|ip| !ip.is_unspecified() && !ip.is_multicast()),
        "camera ingest FTP public_ip must be a concrete IPv4 address"
    );
    anyhow::ensure!(
        (MIN_CONNECTIONS..=MAX_CONNECTIONS).contains(&ftp.max_connections),
        "camera ingest FTP max_connections must be between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}"
    );
    anyhow::ensure!(
        (MIN_PAYLOAD_BYTES..=MAX_FTP_FILE_BYTES).contains(&ftp.max_file_bytes),
        "camera ingest FTP max_file_bytes must be between {MIN_PAYLOAD_BYTES} and {MAX_FTP_FILE_BYTES}"
    );
    anyhow::ensure!(
        (MIN_IDLE_TIMEOUT_SECS..=MAX_IDLE_TIMEOUT_SECS).contains(&ftp.idle_timeout_secs),
        "camera ingest FTP idle_timeout_secs must be between {MIN_IDLE_TIMEOUT_SECS} and {MAX_IDLE_TIMEOUT_SECS}"
    );
    Ok(())
}

fn validate_smtp_config(smtp: &SmtpConfig) -> anyhow::Result<()> {
    anyhow::ensure!(
        (MIN_CONNECTIONS..=MAX_CONNECTIONS).contains(&smtp.max_connections),
        "camera ingest SMTP max_connections must be between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}"
    );
    anyhow::ensure!(
        (MIN_PAYLOAD_BYTES..=MAX_SMTP_MESSAGE_BYTES).contains(&smtp.max_message_bytes),
        "camera ingest SMTP max_message_bytes must be between {MIN_PAYLOAD_BYTES} and {MAX_SMTP_MESSAGE_BYTES}"
    );
    anyhow::ensure!(
        (MIN_IDLE_TIMEOUT_SECS..=MAX_IDLE_TIMEOUT_SECS).contains(&smtp.idle_timeout_secs),
        "camera ingest SMTP idle_timeout_secs must be between {MIN_IDLE_TIMEOUT_SECS} and {MAX_IDLE_TIMEOUT_SECS}"
    );
    Ok(())
}

fn validate_port_conflicts(ftp: &FtpConfig, smtp: &SmtpConfig) -> anyhow::Result<()> {
    if !ftp.enabled || !smtp.enabled || smtp.bind.port() == 0 {
        return Ok(());
    }
    let same_host = ftp.bind.ip() == smtp.bind.ip()
        || ftp.bind.ip().is_unspecified()
        || smtp.bind.ip().is_unspecified();
    if !same_host {
        return Ok(());
    }
    if ftp.bind.port() != 0 {
        anyhow::ensure!(
            ftp.bind.port() != smtp.bind.port(),
            "camera ingest FTP and SMTP listeners cannot share the same port"
        );
    }
    anyhow::ensure!(
        !(ftp.passive_port_min..=ftp.passive_port_max).contains(&smtp.bind.port()),
        "camera ingest SMTP port must not overlap FTP passive_port_min..=passive_port_max"
    );
    Ok(())
}

fn validate_sources(config: &Config) -> anyhow::Result<()> {
    let server_enabled = config.ftp.enabled || config.smtp.enabled;
    if server_enabled {
        anyhow::ensure!(
            !config.sources.is_empty() && config.sources.len() <= MAX_SOURCES,
            "camera ingest requires 1 to {MAX_SOURCES} configured sources when FTP or SMTP is enabled"
        );
    } else {
        anyhow::ensure!(
            config.sources.len() <= MAX_SOURCES,
            "camera ingest accepts at most {MAX_SOURCES} sources"
        );
    }
    let mut ips = BTreeSet::new();
    let mut users = BTreeSet::new();
    for source in &config.sources {
        validate_single_source(source, config, server_enabled, &mut ips, &mut users)?;
    }
    Ok(())
}

fn validate_single_source<'a>(
    source: &'a SourceConfig,
    config: &Config,
    server_enabled: bool,
    ips: &mut BTreeSet<IpAddr>,
    users: &mut BTreeSet<&'a str>,
) -> anyhow::Result<()> {
    let trimmed_user = source.username.trim();
    anyhow::ensure!(
        !source.ip.is_unspecified()
            && !source.ip.is_multicast()
            && ips.insert(source.ip)
            && !trimmed_user.is_empty()
            && trimmed_user == source.username
            && trimmed_user.len() <= MAX_USERNAME_BYTES
            && !has_control_chars(trimmed_user)
            && users.insert(trimmed_user),
        "camera ingest source identity is invalid or duplicated"
    );
    anyhow::ensure!(
        !source.password.is_empty()
            && source.password.len() <= MAX_PASSWORD_BYTES
            && !has_control_chars(&source.password),
        "camera ingest source password is invalid"
    );
    anyhow::ensure!(
        source.smtp_wake_record_secs <= MAX_SMTP_WAKE_RECORD_SECS,
        "camera ingest smtp_wake_record_secs must be at most {MAX_SMTP_WAKE_RECORD_SECS}"
    );
    anyhow::ensure!(
        !source.protocols.is_empty(),
        "camera ingest source must enable at least one protocol"
    );
    let mut seen_protocols = BTreeSet::new();
    for protocol in &source.protocols {
        anyhow::ensure!(
            seen_protocols.insert(*protocol),
            "camera ingest source protocols must not repeat"
        );
    }
    if server_enabled {
        let matches_enabled = source.protocols.iter().any(|protocol| match protocol {
            IngestProtocol::Ftp => config.ftp.enabled,
            IngestProtocol::Smtp => config.smtp.enabled,
        });
        anyhow::ensure!(
            matches_enabled,
            "camera ingest source {} does not allow any enabled protocol",
            source.ip
        );
    }
    Ok(())
}

fn has_control_chars(value: &str) -> bool {
    value.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n')
}

/// Rejects inline plaintext passwords in raw `[camera_ingest.sources]` TOML entries.
pub fn validate_raw_secrets(root: &toml::Table) -> anyhow::Result<()> {
    if let Some(sources) = root
        .get("camera_ingest")
        .and_then(|value| value.get("sources"))
        .and_then(toml::Value::as_array)
    {
        for source in sources {
            anyhow::ensure!(
                source
                    .get("password")
                    .and_then(toml::Value::as_str)
                    .is_some_and(crate::config::contains_secret_reference),
                "camera ingest passwords must use private secret references"
            );
        }
    }
    Ok(())
}

/// Removes `[camera_ingest.sources]` entries for `camera_ip` and drops `[camera_ingest]` if empty.
pub fn remove_camera_source(root: &mut toml::Table, camera_ip: IpAddr) {
    let Some(ingest) = root
        .get_mut("camera_ingest")
        .and_then(toml::Value::as_table_mut)
    else {
        return;
    };
    if let Some(sources) = ingest
        .get_mut("sources")
        .and_then(toml::Value::as_array_mut)
    {
        sources.retain(|source| {
            source
                .get("ip")
                .and_then(toml::Value::as_str)
                .and_then(|ip| ip.parse::<IpAddr>().ok())
                != Some(camera_ip)
        });
        if sources.is_empty() {
            root.remove("camera_ingest");
        }
    }
}

fn default_ftp_bind() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 2121))
}

const fn default_ftp_passive_port_min() -> u16 {
    2122
}

const fn default_ftp_passive_port_max() -> u16 {
    2150
}

fn default_smtp_bind() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 2525))
}

const fn default_max_connections() -> usize {
    8
}

const fn default_ftp_max_file_bytes() -> usize {
    64 * 1024 * 1024
}

const fn default_smtp_max_message_bytes() -> usize {
    16 * 1024 * 1024
}

const fn default_idle_timeout_secs() -> u64 {
    30
}

fn default_source_protocols() -> Vec<IngestProtocol> {
    vec![IngestProtocol::Ftp, IngestProtocol::Smtp]
}

const fn default_true() -> bool {
    true
}
