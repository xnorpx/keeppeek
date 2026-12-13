//! Validates every starter configuration pack under `examples/configs/`.
//!
//! Each pack must parse and validate cleanly through KeepPeek's real configuration,
//! camera, secret-reference, and backup-bundle validators without leaking plaintext
//! passwords or non-documentation addresses.

use anyhow::{Context, Result, bail, ensure};
use ipnet::IpNet;
use keeppeek::{
    backup::{BackupSection, CreateBundleOptions, create_bundle, inspect_bundle},
    config::{load_camera_defaults, load_cameras, load_config, load_secrets},
};
use std::{
    collections::BTreeMap,
    fs,
    io::Cursor,
    net::{IpAddr, Ipv4Addr},
    path::{Path, PathBuf},
};

const EXPECTED_PACK_COUNT_MIN: usize = 4;
const MAX_CONFIG_PACKS: usize = 64;
const MAX_TOML_DEPTH: usize = 16;
const MAX_FILE_BYTES: u64 = 1_048_576;
const SYNTHETIC_BACKUP_TIMESTAMP_MS: u64 = 1_760_000_000_000;

const SENSITIVE_FIELD_NAMES: &[&str] = &[
    "password",
    "account_password",
    "cloud_password",
    "client_secret",
    "shared_secret",
    "credential",
    "signing_key",
    "access_key",
];

const SECRET_VALUE_KEY_MARKERS: &[&str] = &["PASSWORD", "SECRET", "TOKEN", "KEY", "CREDENTIAL"];

const _: () = {
    assert!(EXPECTED_PACK_COUNT_MIN > 0);
    assert!(EXPECTED_PACK_COUNT_MIN <= MAX_CONFIG_PACKS);
    assert!(MAX_TOML_DEPTH > 0);
    assert!(MAX_FILE_BYTES > 0);
};

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn create(label: &str) -> Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "keeppeek-example-config-{label}-{}",
            uuid::Uuid::new_v4()
        ));
        fs::create_dir_all(&path)
            .with_context(|| format!("create temporary directory {}", path.display()))?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn starter_config_packs_load_validate_and_redact_cleanly() -> Result<()> {
    let packs = discover_config_packs()?;
    ensure!(
        packs.len() >= EXPECTED_PACK_COUNT_MIN,
        "expected at least {EXPECTED_PACK_COUNT_MIN} starter packs, found {}",
        packs.len()
    );

    for pack_dir in &packs {
        validate_config_pack(pack_dir)
            .with_context(|| format!("starter pack {} failed validation", pack_dir.display()))?;
    }
    Ok(())
}

#[test]
fn secret_leak_check_rejects_inline_passwords_and_verbatim_secrets() {
    let secrets = BTreeMap::from([("CAMERA_PASSWORD".to_owned(), "s3cr3t-pass!".to_owned())]);

    let inline_password = toml::from_str::<toml::Table>(
        r#"
[cameras.front]
ip = "192.0.2.10"
password = "literal-password"
"#,
    )
    .expect("parse inline password table");
    assert!(audit_no_plaintext_secrets("", &inline_password, &secrets).is_err());

    let verbatim_leak = r#"
[cameras.front]
ip = "192.0.2.10"
password = "{secret:CAMERA_PASSWORD}"
# Accidental leak: s3cr3t-pass!
"#;
    let parsed_leak = toml::from_str::<toml::Table>(verbatim_leak).expect("parse leak table");
    assert!(audit_no_plaintext_secrets(verbatim_leak, &parsed_leak, &secrets).is_err());

    let inline_rtsp_secret = toml::from_str::<toml::Table>(
        r#"
[cameras.front]
ip = "192.0.2.10"
main_rtsp_url = "rtsp://admin:literal@192.0.2.10:554/stream1"
"#,
    )
    .expect("parse inline RTSP table");
    assert!(audit_no_plaintext_secrets("", &inline_rtsp_secret, &secrets).is_err());
}

#[test]
fn documentation_address_check_rejects_private_lan_and_public_ips() {
    let private_lan = toml::from_str::<toml::Table>(
        r#"
[cameras.front]
ip = "192.168.1.50"
"#,
    )
    .expect("parse private LAN table");
    assert!(audit_documentation_addresses(&private_lan).is_err());

    let public_domain = toml::from_str::<toml::Table>(
        r#"
[sharing]
enabled = true
public_origin = "https://keeppeek.real-company.com"
"#,
    )
    .expect("parse non-example domain table");
    assert!(audit_documentation_addresses(&public_domain).is_err());

    let valid_doc_pack = toml::from_str::<toml::Table>(
        r#"
host = "127.0.0.1"
[access]
local_networks = ["127.0.0.0/8", "::1/128", "192.0.2.0/24"]
[sharing]
enabled = true
public_origin = "https://review.office.example"
[cameras.front]
ip = "203.0.113.10"
"#,
    )
    .expect("parse documentation table");
    assert!(audit_documentation_addresses(&valid_doc_pack).is_ok());
}

fn discover_config_packs() -> Result<Vec<PathBuf>> {
    let configs_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join("configs");
    ensure!(
        configs_root.is_dir(),
        "starter configuration directory does not exist: {}",
        configs_root.display()
    );

    let mut packs = Vec::new();
    for entry in fs::read_dir(&configs_root)
        .with_context(|| format!("read directory {}", configs_root.display()))?
    {
        let path = entry?.path();
        if path.is_dir() {
            packs.push(path);
        }
        ensure!(
            packs.len() <= MAX_CONFIG_PACKS,
            "starter pack count exceeds bound of {MAX_CONFIG_PACKS}"
        );
    }
    packs.sort();
    Ok(packs)
}

fn validate_config_pack(pack_dir: &Path) -> Result<()> {
    let pack_name = pack_dir
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .context("starter pack directory name must be valid UTF-8")?;
    let source_config = pack_dir.join("config.toml");
    let source_secrets = pack_dir.join("secrets.toml.example");
    let source_readme = pack_dir.join("README.md");

    let raw_config = read_bounded_utf8(&source_config)?;
    let raw_secrets = read_bounded_utf8(&source_secrets)?;
    let raw_readme = read_bounded_utf8(&source_readme)?;
    ensure!(
        !raw_readme.trim().is_empty(),
        "starter pack README.md must not be empty"
    );

    let raw_table: toml::Table =
        toml::from_str(&raw_config).context("parse starter config.toml")?;
    let raw_secret_map: BTreeMap<String, String> =
        toml::from_str(&raw_secrets).context("parse starter secrets.toml.example")?;
    ensure!(
        !raw_secret_map.is_empty(),
        "starter secrets.toml.example must declare at least one placeholder secret"
    );

    audit_no_plaintext_secrets(&raw_config, &raw_table, &raw_secret_map)?;
    audit_all_example_secrets_referenced(&raw_config, &raw_secret_map)?;
    audit_documentation_addresses(&raw_table)?;

    let staging = TempDirGuard::create(pack_name)?;
    let staged_config = staging.path().join("config.toml");
    let staged_secrets = staging.path().join("secrets.toml");
    fs::write(&staged_config, raw_config.as_bytes())?;
    fs::write(&staged_secrets, raw_secrets.as_bytes())?;

    validate_staged_with_keeppeek(&staged_config, raw_secret_map.len())
}

fn validate_staged_with_keeppeek(staged_config: &Path, expected_secret_count: usize) -> Result<()> {
    let secrets = load_secrets(staged_config).context("load staged secrets.toml")?;
    ensure!(
        secrets.keys().len() == expected_secret_count,
        "loaded secret count did not match secrets.toml.example"
    );

    let config = load_config(staged_config).context("load staged config.toml")?;
    config.access.validate().context("validate [access]")?;
    config
        .direct_card
        .validate()
        .context("validate [direct_card]")?;
    config.desktop.validate().context("validate [desktop]")?;
    config.mcp.validate().context("validate [mcp]")?;
    config.homekit.validate().context("validate [homekit]")?;
    config
        .battery_wake
        .validate()
        .context("validate [battery_wake]")?;
    config
        .analytics
        .validate()
        .context("validate [analytics]")?;
    config
        .usage_reporting
        .validate()
        .context("validate [usage_reporting]")?;
    if let Some(ingest) = &config.camera_ingest {
        ingest.validate().context("validate [camera_ingest]")?;
    }
    if let Some(retention) = &config.storage.retention {
        retention
            .validate()
            .context("validate [storage.retention]")?;
    }

    let _defaults = load_camera_defaults(staged_config).context("load staged [camera_defaults]")?;
    let cameras = load_cameras(staged_config).context("load staged camera entries")?;
    let total_cameras: usize = cameras.values().map(Vec::len).sum();
    ensure!(
        total_cameras > 0,
        "starter configuration must define at least one valid camera"
    );

    // Round-trip through KeepPeek's native configuration bundle inspector so every
    // crate-internal validator (MQTT, privacy, storage safety, profiles) executes.
    let (cursor, _manifest) = create_bundle(
        Cursor::new(Vec::new()),
        CreateBundleOptions {
            config_path: staged_config,
            sections: &[BackupSection::RuntimeConfig],
            created_at_unix_ms: SYNTHETIC_BACKUP_TIMESTAMP_MS,
        },
    )
    .context("create native configuration bundle")?;
    inspect_bundle(Cursor::new(cursor.into_inner()))
        .context("inspect and validate native configuration bundle")?;
    Ok(())
}

fn read_bounded_utf8(path: &Path) -> Result<String> {
    let metadata =
        fs::metadata(path).with_context(|| format!("stat required file {}", path.display()))?;
    ensure!(
        metadata.is_file(),
        "expected regular file at {}",
        path.display()
    );
    ensure!(
        metadata.len() <= MAX_FILE_BYTES,
        "file {} exceeds bound of {MAX_FILE_BYTES} bytes",
        path.display()
    );
    fs::read_to_string(path).with_context(|| format!("read UTF-8 file {}", path.display()))
}

fn audit_no_plaintext_secrets(
    raw_config: &str,
    table: &toml::Table,
    secrets: &BTreeMap<String, String>,
) -> Result<()> {
    for (key, value) in secrets {
        let is_sensitive_key = SECRET_VALUE_KEY_MARKERS
            .iter()
            .any(|marker| key.contains(marker));
        if is_sensitive_key && !value.is_empty() && raw_config.contains(value) {
            bail!("raw config.toml contains literal value from secret key '{key}'");
        }
    }
    audit_table_secret_fields(table, "", 0)
}

fn audit_all_example_secrets_referenced(
    raw_config: &str,
    secrets: &BTreeMap<String, String>,
) -> Result<()> {
    for key in secrets.keys() {
        let verbatim = format!("{{secret:{key}}}");
        let url_encoded = format!("{{secret:{key}|url}}");
        ensure!(
            raw_config.contains(&verbatim) || raw_config.contains(&url_encoded),
            "placeholder secret '{key}' in secrets.toml.example is not referenced by config.toml"
        );
    }
    Ok(())
}

fn audit_table_secret_fields(table: &toml::Table, prefix: &str, depth: usize) -> Result<()> {
    ensure!(
        depth <= MAX_TOML_DEPTH,
        "TOML nesting depth exceeded {MAX_TOML_DEPTH} at '{prefix}'"
    );
    for (key, value) in table {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        audit_value_secret_fields(key, &path, value, depth + 1)?;
    }
    Ok(())
}

fn audit_value_secret_fields(
    key: &str,
    path: &str,
    value: &toml::Value,
    depth: usize,
) -> Result<()> {
    match value {
        toml::Value::String(text) => {
            if SENSITIVE_FIELD_NAMES.contains(&key)
                && !text.is_empty()
                && !text.contains("{secret:")
            {
                bail!("sensitive field '{path}' must use a {{secret:KEY}} reference");
            }
            audit_url_credentials(path, text)?;
        }
        toml::Value::Table(nested) => audit_table_secret_fields(nested, path, depth)?,
        toml::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let item_path = format!("{path}[{index}]");
                audit_value_secret_fields(key, &item_path, item, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn audit_url_credentials(path: &str, text: &str) -> Result<()> {
    let Some((_, remainder)) = text.split_once("://") else {
        return Ok(());
    };
    let authority = remainder.split('/').next().unwrap_or(remainder);
    let Some((userinfo, _host)) = authority.split_once('@') else {
        return Ok(());
    };
    ensure!(
        userinfo.contains("{secret:"),
        "URL field '{path}' embeds credentials without a {{secret:KEY|url}} reference"
    );
    Ok(())
}

fn audit_documentation_addresses(table: &toml::Table) -> Result<()> {
    audit_table_addresses(table, "", 0)
}

fn audit_table_addresses(table: &toml::Table, prefix: &str, depth: usize) -> Result<()> {
    ensure!(
        depth <= MAX_TOML_DEPTH,
        "TOML nesting depth exceeded {MAX_TOML_DEPTH} at '{prefix}'"
    );
    for (key, value) in table {
        let path = if prefix.is_empty() {
            key.clone()
        } else {
            format!("{prefix}.{key}")
        };
        if let Ok(ip) = key.parse::<IpAddr>() {
            ensure!(
                is_allowed_example_ip(ip),
                "table key '{path}' must use an RFC 5737 documentation IP"
            );
        }
        audit_value_addresses(key, &path, value, depth + 1)?;
    }
    Ok(())
}

fn audit_value_addresses(key: &str, path: &str, value: &toml::Value, depth: usize) -> Result<()> {
    match value {
        toml::Value::String(text) => audit_string_address(key, path, text),
        toml::Value::Table(nested) => audit_table_addresses(nested, path, depth),
        toml::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let item_path = format!("{path}[{index}]");
                audit_value_addresses(key, &item_path, item, depth + 1)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn audit_string_address(key: &str, path: &str, text: &str) -> Result<()> {
    if let Ok(ip) = text.parse::<IpAddr>() {
        ensure!(
            is_allowed_example_ip(ip),
            "field '{path}' uses non-documentation IP address {ip}"
        );
        return Ok(());
    }
    if let Ok(socket) = text.parse::<std::net::SocketAddr>() {
        ensure!(
            is_allowed_example_ip(socket.ip()),
            "field '{path}' uses non-documentation bind IP {}",
            socket.ip()
        );
        return Ok(());
    }
    if let Ok(net) = text.parse::<IpNet>() {
        ensure!(
            is_allowed_example_net(net),
            "field '{path}' uses non-documentation CIDR {net}"
        );
        return Ok(());
    }
    if text.contains("://") && !text.starts_with('{') {
        audit_url_host(path, text)?;
        return Ok(());
    }
    if matches!(key, "ip" | "host" | "bind" | "public_ip") {
        bail!("address field '{path}' has unexpected value '{text}'");
    }
    Ok(())
}

fn audit_url_host(path: &str, text: &str) -> Result<()> {
    let (_, remainder) = text.split_once("://").unwrap_or(("", text));
    let authority = remainder.split('/').next().unwrap_or(remainder);
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = host_port.strip_prefix('[').map_or_else(
        || host_port.split(':').next().unwrap_or(host_port),
        |bracketed| bracketed.split(']').next().unwrap_or(bracketed),
    );
    if let Ok(ip) = host.parse::<IpAddr>() {
        ensure!(
            is_allowed_example_ip(ip),
            "URL field '{path}' uses non-documentation host IP {ip}"
        );
        return Ok(());
    }
    let allowed_domain = host == "localhost"
        || host.ends_with(".example")
        || host.ends_with(".local")
        || host == "example.com"
        || host.ends_with(".example.com");
    ensure!(
        allowed_domain,
        "URL field '{path}' must use a .example, .local, or localhost domain, found '{host}'"
    );
    Ok(())
}

const fn is_allowed_example_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_allowed_example_ipv4(v4),
        IpAddr::V6(v6) => v6.is_loopback() || v6.is_unspecified(),
    }
}

const fn is_allowed_example_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    ip.is_loopback()
        || ip.is_unspecified()
        || (a == 192 && b == 0 && c == 2)
        || (a == 198 && b == 51 && c == 100)
        || (a == 203 && b == 0 && c == 113)
}

fn is_allowed_example_net(net: IpNet) -> bool {
    match net {
        IpNet::V4(v4) => {
            is_allowed_example_ipv4(v4.network()) && is_allowed_example_ipv4(v4.broadcast())
        }
        IpNet::V6(v6) => v6.network().is_loopback() && v6.broadcast().is_loopback(),
    }
}
