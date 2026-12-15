use clap::{Args, ValueEnum};
use keeppeek::{
    camera_ingest::{Config as IngestConfig, IngestProtocol, SourceConfig},
    cameras::CameraTransport,
    config,
    logging::{LogHub, LogLevel},
    reolink::{
        BaichuanEmailPushConfig, BaichuanFtpPushConfig, BaichuanPushConfig, ReolinkProbeOptions,
        ReolinkProbeReport, configure_baichuan_push, probe_baichuan_capabilities,
        read_baichuan_device_settings,
    },
    shutdown::Shutdown,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{net::IpAddr, path::PathBuf, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum TransportChoice {
    Tcp,
    Udp,
}

impl From<TransportChoice> for CameraTransport {
    fn from(value: TransportChoice) -> Self {
        match value {
            TransportChoice::Tcp => Self::Tcp,
            TransportChoice::Udp => Self::Udp,
        }
    }
}

#[derive(Debug, Args)]
pub struct Cli {
    /// Configuration file containing the selected camera and companion secrets.
    #[arg(
        short,
        long,
        alias = "credentials-from",
        default_value_os_t = config::config_path()
    )]
    config: PathBuf,

    /// Camera name from the configuration or its IP address.
    #[arg(long)]
    camera: String,

    /// Transport override. Defaults to the camera's configured transport.
    #[arg(long, value_enum)]
    transport: Option<TransportChoice>,

    /// Maximum seconds to wait for login and capability responses.
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u64).range(1..=60))]
    timeout: u64,
}

pub fn run(cli: Cli) -> anyhow::Result<()> {
    let configured = config::load_cameras(&cli.config)
        .map_err(|_| anyhow::anyhow!("could not load camera credentials from the configuration"))?;
    let camera = super::stream_test::select_camera_config(&configured, &cli.camera)?;
    if camera.username.is_empty() || camera.password.is_empty() {
        anyhow::bail!(
            "camera '{}' has incomplete credentials in {}; add credentials before probing",
            camera.display_name().unwrap_or(&cli.camera),
            cli.config.display()
        );
    }

    let report_log = LogHub::default();
    report_log.set_sensitive_values(
        configured
            .values()
            .flatten()
            .flat_map(|entry| [entry.username.clone(), entry.password.clone()]),
    );

    let shutdown = Shutdown::new();
    let signal = shutdown.clone();
    ctrlc::set_handler(move || signal.cancel())
        .map_err(|error| anyhow::anyhow!("unable to install shutdown signal handler: {error}"))?;

    let transport = cli.transport.map_or(camera.transport, Into::into);
    let mut options = ReolinkProbeOptions::new(
        camera.ip,
        transport,
        camera.username.clone(),
        camera.password.clone(),
    );
    options.uid = camera.uid.clone();
    options.timeout = Duration::from_secs(cli.timeout);

    let report = probe_baichuan_capabilities(&options, &shutdown)?;
    emit_redacted_report(&report_log, &camera, transport, &report)
}

fn emit_redacted_report(
    report_log: &LogHub,
    camera: &keeppeek::cameras::CameraConfig,
    transport: CameraTransport,
    report: &ReolinkProbeReport,
) -> anyhow::Result<()> {
    let camera_label = camera
        .display_name()
        .map(str::to_owned)
        .unwrap_or_else(|| camera.ip.to_string());
    let Value::Object(fields) = json!({
        "camera": camera_label,
        "ip": camera.ip,
        "transport": match transport {
            CameraTransport::Tcp => "tcp",
            CameraTransport::Udp => "udp",
        },
        "uid_configured": camera.uid.as_deref().is_some_and(|uid| !uid.trim().is_empty()),
        "report": report,
    }) else {
        unreachable!("probe report output is always a JSON object");
    };
    let entry = report_log.record(
        LogLevel::Info,
        "reolink_probe",
        "probe".to_owned(),
        fields.into_iter().collect(),
        None,
        None,
    );
    let serialized = serde_json::to_string_pretty(&entry.fields)?;
    println!("{serialized}");
    Ok(())
}

#[derive(Debug, Args)]
pub struct PushCli {
    /// Configuration file containing the camera, secrets, and `[camera_ingest]` settings.
    #[arg(
        short,
        long,
        alias = "credentials-from",
        default_value_os_t = config::config_path()
    )]
    config: PathBuf,

    /// Camera name from the configuration or its IP address.
    #[arg(long)]
    camera: String,

    /// Transport override. Defaults to the camera's configured transport.
    #[arg(long, value_enum)]
    transport: Option<TransportChoice>,

    /// Maximum seconds to wait for Baichuan login and settings RPCs.
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u64).range(1..=60))]
    timeout: u64,

    /// Read current PIR, AI alarm, battery, email, ftp, and push task settings (default mode).
    #[arg(long)]
    inspect: bool,

    /// Apply PIR, AI person detection, and SMTP and/or FTP push settings to the camera.
    #[arg(long, conflicts_with = "inspect")]
    apply: bool,

    /// Reachable KeepPeek host LAN IP for SMTP push when `--apply` is active.
    #[arg(long)]
    smtp_host: Option<IpAddr>,

    /// Optional SMTP port override. Defaults to `[camera_ingest.smtp].bind` port.
    #[arg(long)]
    smtp_port: Option<u16>,

    /// Trigger Baichuan TestEmail after applying SMTP settings.
    #[arg(long)]
    test_email: bool,

    /// Reachable KeepPeek host LAN IP for FTP clip/image push when `--apply` is active.
    #[arg(long)]
    ftp_host: Option<IpAddr>,

    /// Optional FTP port override. Defaults to `[camera_ingest.ftp].bind` port.
    #[arg(long)]
    ftp_port: Option<u16>,

    /// Optional FTP remote directory override.
    #[arg(long)]
    ftp_remote_dir: Option<String>,

    /// Optional FTP upload mode override (firmware value).
    #[arg(long)]
    ftp_mode: Option<String>,

    /// Optional FTP picture policy override.
    #[arg(long)]
    ftp_pic_policy: Option<String>,

    /// Optional FTP video policy override.
    #[arg(long)]
    ftp_video_policy: Option<String>,

    /// Optional FTP stream type override ("0" main, "1" sub).
    #[arg(long)]
    ftp_stream_type: Option<String>,

    /// Trigger Baichuan TestFtp after applying FTP settings.
    #[arg(long)]
    test_ftp: bool,

    /// Optional PIR sensitivity (0..=100) to write during --apply.
    #[arg(long, value_parser = clap::value_parser!(u32).range(0..=100))]
    pir_sensitivity: Option<u32>,

    /// Optional AI people sensitivity (0..=100) to write during --apply.
    #[arg(long, value_parser = clap::value_parser!(u32).range(0..=100))]
    ai_people_sensitivity: Option<u32>,
}

pub fn run_push(cli: PushCli) -> anyhow::Result<()> {
    let configured = config::load_cameras(&cli.config)
        .map_err(|_| anyhow::anyhow!("could not load camera credentials from the configuration"))?;
    let camera = super::stream_test::select_camera_config(&configured, &cli.camera)?;
    if camera.username.is_empty() || camera.password.is_empty() {
        anyhow::bail!(
            "camera '{}' has incomplete credentials in {}; add credentials before running configure-reolink-push",
            camera.display_name().unwrap_or(&cli.camera),
            cli.config.display()
        );
    }

    let app_cfg = config::load_config(&cli.config).map_err(|err| {
        anyhow::anyhow!(
            "could not load configuration from {}: {err}",
            cli.config.display()
        )
    })?;
    let ingest = app_cfg.camera_ingest.as_ref();
    let matching_source = ingest.and_then(|cfg| cfg.sources.iter().find(|src| src.ip == camera.ip));

    let mut sensitive = Vec::new();
    for entry in configured.values().flatten() {
        sensitive.push(entry.username.clone());
        sensitive.push(entry.password.clone());
    }
    if let Some(src) = matching_source {
        sensitive.push(src.password.clone());
    }
    let report_log = LogHub::default();
    report_log.set_sensitive_values(sensitive);

    let shutdown = Shutdown::new();
    let signal = shutdown.clone();
    ctrlc::set_handler(move || signal.cancel())
        .map_err(|error| anyhow::anyhow!("unable to install shutdown signal handler: {error}"))?;

    let transport = cli.transport.map_or(camera.transport, Into::into);
    let mut options = ReolinkProbeOptions::new(
        camera.ip,
        transport,
        camera.username.clone(),
        camera.password.clone(),
    );
    options.uid = camera.uid.clone();
    options.timeout = Duration::from_secs(cli.timeout);

    if cli.apply {
        if cli.smtp_host.is_none() && cli.ftp_host.is_none() {
            anyhow::bail!(
                "at least one of --smtp-host <LAN_IP> or --ftp-host <LAN_IP> is required when using --apply"
            );
        }
        let ingest_cfg = ingest.ok_or_else(|| {
            anyhow::anyhow!(
                "[camera_ingest] must be configured in {}",
                cli.config.display()
            )
        })?;
        let source = matching_source.ok_or_else(|| {
            anyhow::anyhow!(
                "no [camera_ingest.sources] entry matches camera IP {}",
                camera.ip
            )
        })?;
        validate_apply_protocols(
            ingest_cfg,
            source,
            cli.smtp_host.is_some(),
            cli.ftp_host.is_some(),
            &cli.config.display().to_string(),
        )?;
        let email = if let Some(smtp_host) = cli.smtp_host {
            let smtp_port = cli.smtp_port.unwrap_or_else(|| ingest_cfg.smtp.bind.port());
            let addr = format!("{}@keeppeek.local", source.username);
            Some(BaichuanEmailPushConfig {
                smtp_host: smtp_host.to_string(),
                smtp_port,
                username: source.username.clone(),
                password: source.password.clone(),
                sender: addr.clone(),
                recipient: addr,
                ssl: false,
                enable_email_task: true,
                send_test_email: cli.test_email,
            })
        } else {
            None
        };
        let ftp = if let Some(ftp_host) = cli.ftp_host {
            let ftp_port = cli.ftp_port.unwrap_or_else(|| ingest_cfg.ftp.bind.port());
            Some(BaichuanFtpPushConfig {
                ftp_host: ftp_host.to_string(),
                ftp_port,
                username: source.username.clone(),
                password: source.password.clone(),
                remote_dir: cli.ftp_remote_dir.clone(),
                only_ftps: false,
                mode: cli.ftp_mode.clone(),
                pic_policy: cli.ftp_pic_policy.clone(),
                video_policy: cli.ftp_video_policy.clone(),
                stream_type: cli.ftp_stream_type.clone(),
                enable_ftp_task: true,
                send_test_ftp: cli.test_ftp,
            })
        } else {
            None
        };
        let push_cfg = BaichuanPushConfig {
            enable_pir: true,
            pir_sensitivity: cli.pir_sensitivity,
            enable_ai_people: true,
            ai_people_sensitivity: cli.ai_people_sensitivity,
            email,
            ftp,
        };
        let report = configure_baichuan_push(&options, &push_cfg, None, &shutdown)?;
        return emit_redacted_json(&report_log, &camera, transport, "apply", &report);
    }

    let settings = read_baichuan_device_settings(&options, None, &shutdown)?;
    emit_redacted_json(&report_log, &camera, transport, "inspect", &settings)
}

fn validate_apply_protocols(
    ingest_cfg: &IngestConfig,
    source: &SourceConfig,
    smtp_requested: bool,
    ftp_requested: bool,
    config_display: &str,
) -> anyhow::Result<()> {
    if smtp_requested {
        anyhow::ensure!(
            ingest_cfg.smtp.enabled,
            "[camera_ingest.smtp].enabled must be true in {config_display}"
        );
        anyhow::ensure!(
            source.protocols.contains(&IngestProtocol::Smtp),
            "camera ingest source {} does not allow \"smtp\" in protocols in {config_display}",
            source.ip
        );
    }
    if ftp_requested {
        anyhow::ensure!(
            ingest_cfg.ftp.enabled,
            "[camera_ingest.ftp].enabled must be true in {config_display}"
        );
        anyhow::ensure!(
            source.protocols.contains(&IngestProtocol::Ftp),
            "camera ingest source {} does not allow \"ftp\" in protocols in {config_display}",
            source.ip
        );
    }
    Ok(())
}

fn emit_redacted_json<T: Serialize>(
    report_log: &LogHub,
    camera: &keeppeek::cameras::CameraConfig,
    transport: CameraTransport,
    mode: &str,
    payload: &T,
) -> anyhow::Result<()> {
    let camera_label = camera
        .display_name()
        .map(str::to_owned)
        .unwrap_or_else(|| camera.ip.to_string());
    let Value::Object(fields) = json!({
        "camera": camera_label,
        "ip": camera.ip,
        "transport": match transport {
            CameraTransport::Tcp => "tcp",
            CameraTransport::Udp => "udp",
        },
        "mode": mode,
        "result": payload,
    }) else {
        unreachable!("CLI report output is always a JSON object");
    };
    let entry = report_log.record(
        LogLevel::Info,
        "reolink_push",
        mode.to_owned(),
        fields.into_iter().collect(),
        None,
        None,
    );
    let serialized = serde_json::to_string_pretty(&entry.fields)?;
    println!("{serialized}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use keeppeek::camera_ingest::{FtpConfig, SmtpConfig};
    use std::net::Ipv4Addr;

    #[test]
    fn apply_protocols_rejects_disallowed_source_protocol() {
        let ip = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 10));
        let source_ftp_only = SourceConfig {
            ip,
            username: "cam".to_owned(),
            password: "pw".to_owned(),
            protocols: vec![IngestProtocol::Ftp],
            sleep_when_idle: true,
            smtp_wake_snapshot: true,
            smtp_wake_record_secs: 0,
        };
        let mut cfg = IngestConfig {
            ftp: FtpConfig {
                enabled: true,
                ..FtpConfig::default()
            },
            smtp: SmtpConfig {
                enabled: true,
                ..SmtpConfig::default()
            },
            trusted_proxy: None,
            sources: vec![source_ftp_only.clone()],
        };

        assert!(
            validate_apply_protocols(&cfg, &source_ftp_only, true, false, "config.toml")
                .unwrap_err()
                .to_string()
                .contains("\"smtp\"")
        );
        assert!(
            validate_apply_protocols(&cfg, &source_ftp_only, false, true, "config.toml").is_ok()
        );

        let source_smtp_only = SourceConfig {
            protocols: vec![IngestProtocol::Smtp],
            ..source_ftp_only
        };
        cfg.sources = vec![source_smtp_only.clone()];
        assert!(
            validate_apply_protocols(&cfg, &source_smtp_only, false, true, "config.toml")
                .unwrap_err()
                .to_string()
                .contains("\"ftp\"")
        );
        assert!(
            validate_apply_protocols(&cfg, &source_smtp_only, true, false, "config.toml").is_ok()
        );
    }
}
