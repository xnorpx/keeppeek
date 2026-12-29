mod keeppeek_backup;

use clap::{Parser, Subcommand};
use keeppeek::{
    config,
    logging::initialize_global_logging,
    shutdown::{Restart, Shutdown, restart_current_process},
};
use tracing::info;

rallocator::rallocator!(backend = dynamic, default = snmalloc);

#[derive(Parser)]
#[command(name = "keeppeek", version)]
struct Cli {
    /// Use a specific server configuration file.
    #[arg(short = 'c', long, value_name = "PATH")]
    config: Option<std::path::PathBuf>,
    /// Show stream statistics in an interactive terminal.
    #[arg(long, value_enum, default_value_t = keeppeek::tui::DashboardMode::Auto)]
    tui: keeppeek::tui::DashboardMode,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Export or apply configuration and secrets through the HTTP API.
    Config(keeppeek_backup::BackupArgs),
    /// Run the KeepPeek MCP stdio bridge or export bundled agent skills.
    Mcp(keeppeek::mcp::stdio::McpArgs),
    /// Manage private entries in secrets.toml without passing secret values on the command line.
    Secret(keeppeek::mcp::secret_cli::SecretArgs),
    /// Manage optional outbound remote relay pairing.
    Relay(RelayArgs),
}

#[derive(clap::Args)]
struct RelayArgs {
    #[command(subcommand)]
    command: RelayCommand,
}

#[derive(Subcommand)]
enum RelayCommand {
    /// Claim a one-time pairing code and store credentials in secrets.toml.
    Pair {
        /// Short-lived pairing code from the viewer client.
        code: String,
        /// HTTPS origin of the relay signaling service.
        #[arg(long)]
        service_origin: String,
        /// Optional path to config.toml.
        #[arg(long)]
        config: Option<std::path::PathBuf>,
    },
    /// Probe the STUN/TURN relay using ephemeral credentials.
    TestTurn {
        /// Optional HTTPS origin of the relay signaling service.
        #[arg(long)]
        service_origin: Option<String>,
        /// Optional path to config.toml.
        #[arg(long)]
        config: Option<std::path::PathBuf>,
        /// Optional environment variable holding a bearer JWT.
        #[arg(long)]
        token_env: Option<String>,
    },
}

fn main() -> std::process::ExitCode {
    keeppeek_supervisor::install_panic_hook_from_env();
    match run() {
        Ok(RunOutcome::Finished) => std::process::ExitCode::SUCCESS,
        Ok(RunOutcome::SupervisedRestart) => {
            std::process::ExitCode::from(keeppeek_supervisor::EXIT_CODE_RESTART_REQUESTED)
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::from(error.exit_code())
        }
    }
}

enum RunOutcome {
    Finished,
    SupervisedRestart,
}

enum MainError {
    Server(anyhow::Error),
    Backup(keeppeek_backup::BackupCliError),
    Secret(keeppeek::mcp::secret_cli::SecretCliError),
}

impl MainError {
    const fn exit_code(&self) -> u8 {
        match self {
            Self::Server(_) => 1,
            Self::Backup(error) => error.exit_code(),
            Self::Secret(error) => error.exit_code(),
        }
    }
}

impl std::fmt::Display for MainError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Server(error) => error.fmt(formatter),
            Self::Backup(error) => error.fmt(formatter),
            Self::Secret(error) => error.fmt(formatter),
        }
    }
}

fn run() -> Result<RunOutcome, MainError> {
    let cli = Cli::parse();
    match cli.command {
        Some(Command::Config(args)) => {
            return keeppeek_backup::run(args)
                .map(|()| RunOutcome::Finished)
                .map_err(MainError::Backup);
        }
        Some(Command::Mcp(args)) => {
            return keeppeek::mcp::stdio::run(args)
                .map(|()| RunOutcome::Finished)
                .map_err(MainError::Server);
        }
        Some(Command::Secret(args)) => {
            return keeppeek::mcp::secret_cli::run(args)
                .map(|()| RunOutcome::Finished)
                .map_err(MainError::Secret);
        }
        Some(Command::Relay(args)) => {
            return run_relay_cli(args)
                .map(|()| RunOutcome::Finished)
                .map_err(MainError::Server);
        }
        None => {}
    }
    let _ = cli.config;
    run_server(cli.tui).map_err(MainError::Server)
}

fn run_server(tui: keeppeek::tui::DashboardMode) -> anyhow::Result<RunOutcome> {
    let (cfg, config_path) = config::load()?;
    let logging = initialize_global_logging(&config_path)?;
    let mut seismograph_monitor = start_seismograph_monitor();

    info!("Starting KeepPeek - press Ctrl+C to stop");

    let shutdown = Shutdown::new();
    let restart = Restart::default();
    let signal_shutdown = shutdown.clone();
    #[cfg(windows)]
    enable_windows_ctrl_c();
    ctrlc::set_handler(move || {
        tracing::info!("shutting down");
        signal_shutdown.cancel();
    })
    .map_err(|error| anyhow::anyhow!("unable to install shutdown signal handler: {error}"))?;

    if keeppeek::app::run_with_dashboard(cfg, &config_path, logging, shutdown, restart, tui)? {
        if keeppeek_supervisor::is_supervised_process() {
            tracing::info!(
                exit_code = keeppeek_supervisor::EXIT_CODE_RESTART_REQUESTED,
                "exiting so parent supervisor can cleanly restart or upgrade KeepPeek"
            );
            return Ok(RunOutcome::SupervisedRestart);
        }
        tracing::info!("restarting to apply camera configuration");
        drop(seismograph_monitor.take());
        restart_current_process()?;
    }

    Ok(RunOutcome::Finished)
}

fn seismograph_monitor_enabled(raw: &str) -> bool {
    matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true")
}

fn start_seismograph_monitor() -> Option<seismograph::monitor::Monitor> {
    let Ok(raw) = std::env::var("KEEPPEEK_SEISMOGRAPH_MONITOR") else {
        return None;
    };
    if !seismograph_monitor_enabled(&raw) {
        return None;
    }
    match seismograph::monitor::Monitor::builder()
        .name("keeppeek")
        .start()
    {
        Ok(monitor) => {
            tracing::info!(
                descriptor = ?monitor.descriptor(),
                "started Seismograph live monitor"
            );
            Some(monitor)
        }
        Err(error) => {
            tracing::warn!(%error, "unable to start Seismograph live monitor");
            None
        }
    }
}

#[cfg(windows)]
fn enable_windows_ctrl_c() {
    // Processes spawned under CREATE_NEW_PROCESS_GROUP or a parent that set IGNORE_CTRL_C
    // inherit ignored Ctrl+C delivery even after registering a console handler.
    // SAFETY: Passing `None` with `false` clears only the calling process's inherited
    // `IGNORE_CTRL_C` attribute; no callback pointer is registered or dereferenced.
    if let Err(error) =
        unsafe { windows::Win32::System::Console::SetConsoleCtrlHandler(None, false) }
    {
        tracing::warn!(%error, "unable to clear inherited Ctrl+C ignore attribute");
    }
}

fn run_relay_cli(args: RelayArgs) -> anyhow::Result<()> {
    match args.command {
        RelayCommand::Pair {
            code,
            service_origin,
            config,
        } => {
            let config_path = config.unwrap_or_else(|| std::path::PathBuf::from("config.toml"));
            let origin = keeppeek::config::remote_relay::validate_service_origin(&service_origin)?;
            let secrets_path = keeppeek::config::secrets_path(&config_path);
            let secrets = keeppeek::config::load_secrets(&config_path).unwrap_or_default();
            let existing =
                secrets.get(keeppeek::config::remote_relay::DEFAULT_NVR_ED25519_KEY_SECRET_KEY);
            let (kp, priv_b64, pub_b64) =
                keeppeek::relay::load_or_generate_ed25519_keypair(existing)?;
            let mut settings = keeppeek::config::load_config(&config_path)?.remote_relay;
            let nvr_id = settings
                .nvr_id
                .clone()
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let claim =
                keeppeek::relay::claim_pairing_code(&origin, &code, &nvr_id, &pub_b64, &kp)?;
            keeppeek::config::secrets_store::set_secret_entry(
                &secrets_path,
                keeppeek::config::remote_relay::DEFAULT_NVR_ED25519_KEY_SECRET_KEY,
                priv_b64.as_str(),
            )?;
            keeppeek::config::secrets_store::set_secret_entry(
                &secrets_path,
                keeppeek::config::remote_relay::DEFAULT_RELAY_TOKEN_SECRET_KEY,
                claim.signal_token.as_str(),
            )?;
            settings.enabled = true;
            settings.service_origin = Some(origin);
            settings.nvr_id = Some(claim.nvr_id.clone());
            settings.relay_token = Some(keeppeek::config::remote_relay::default_relay_token_ref());
            settings.nvr_ed25519_key =
                Some(keeppeek::config::remote_relay::default_nvr_ed25519_key_ref());
            settings.revision = settings.revision.saturating_add(1);
            let raw = std::fs::read_to_string(&config_path)?;
            let mut root: toml::Table = toml::from_str(&raw)?;
            root.insert("remote_relay".to_owned(), toml::Value::try_from(&settings)?);
            let serialized = toml::to_string_pretty(&root)?;
            let tmp = config_path.with_extension("toml.tmp");
            std::fs::write(&tmp, serialized)?;
            std::fs::rename(&tmp, &config_path)?;
            println!(
                "Paired recorder {} with remote relay ({}).",
                claim.nvr_id, claim.signaling_url
            );
            Ok(())
        }
        RelayCommand::TestTurn {
            service_origin,
            config,
            token_env,
        } => {
            let config_path = config.unwrap_or_else(|| std::path::PathBuf::from("config.toml"));
            let settings = keeppeek::config::load_config(&config_path)
                .map(|c| c.remote_relay)
                .unwrap_or_default();
            let raw_origin = service_origin
                .or(settings.service_origin)
                .unwrap_or_else(|| "https://keeppeek.app".to_owned());
            let origin = keeppeek::config::remote_relay::validate_service_origin(&raw_origin)?;
            let bearer_jwt = if let Some(var_name) = token_env {
                std::env::var(&var_name)
                    .map_err(|_| anyhow::anyhow!("environment variable {var_name} is not set"))?
            } else {
                let secrets = keeppeek::config::load_secrets(&config_path).unwrap_or_default();
                let key = settings
                    .relay_token
                    .as_deref()
                    .and_then(|raw| {
                        raw.strip_prefix("{secret:")
                            .and_then(|rest| rest.strip_suffix('}'))
                    })
                    .unwrap_or(keeppeek::config::remote_relay::DEFAULT_RELAY_TOKEN_SECRET_KEY);
                secrets.get(key).map(ToOwned::to_owned).ok_or_else(|| {
                    anyhow::anyhow!(
                        "missing relay token secret {key}; pair first or pass --token-env"
                    )
                })?
            };
            let report = keeppeek::relay::run_turn_probe(&origin, &bearer_jwt)?;
            println!(
                "TURN probe for {} (server: {}, TTL: {}s, quota_limited: {})",
                report.service_origin,
                report.turn_server.as_deref().unwrap_or("none"),
                report
                    .token_ttl_secs
                    .map_or_else(|| "n/a".to_owned(), |s| s.to_string()),
                report.quota_limited
            );
            for leg in &report.legs {
                let status = match leg.status {
                    keeppeek::relay::TurnProbeLegStatus::Pass => "PASS",
                    keeppeek::relay::TurnProbeLegStatus::Fail => "FAIL",
                    keeppeek::relay::TurnProbeLegStatus::Skipped => "SKIP",
                };
                let rtt = leg
                    .rtt_ms
                    .map_or_else(String::new, |ms| format!(" ({ms} ms)"));
                println!("[{status}] {}{rtt}: {}", leg.leg, leg.detail);
            }
            anyhow::ensure!(report.ok, "TURN probe reported one or more failures");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_cli_accepts_export_and_apply() {
        assert!(
            Cli::try_parse_from([
                "keeppeek",
                "config",
                "export",
                "--output",
                "configuration.zip",
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "keeppeek",
                "config",
                "apply",
                "configuration.zip",
                "--confirm",
            ])
            .is_ok()
        );
    }

    #[test]
    fn config_cli_requires_export_destination_and_retires_managed_commands() {
        assert!(Cli::try_parse_from(["keeppeek", "config", "export"]).is_err());
        assert!(Cli::try_parse_from(["keeppeek", "backup", "list"]).is_err());
        assert!(Cli::try_parse_from(["keeppeek", "config", "create"]).is_err());
    }

    #[test]
    fn mcp_cli_accepts_bridge_flags_and_skill_subcommand() {
        assert!(
            Cli::try_parse_from([
                "keeppeek",
                "mcp",
                "--server",
                "https://keeppeek.example.com",
                "--credential-file",
                "token.txt",
                "--read-only",
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "keeppeek",
                "mcp",
                "skill",
                "--output",
                "skills/keeppeek-mcp"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["keeppeek", "mcp", "skill", "--list"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "keeppeek",
                "mcp",
                "skill",
                "camera-debug",
                "--output",
                "skills/keeppeek-camera-debug"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from([
                "keeppeek",
                "mcp",
                "skill",
                "camera-share",
                "--output",
                "skills/keeppeek-camera-share"
            ])
            .is_ok()
        );
        assert!(
            Cli::try_parse_from(["keeppeek", "mcp", "skill", "--list", "--output", "out"]).is_err()
        );
        assert!(
            Cli::try_parse_from([
                "keeppeek",
                "relay",
                "pair",
                "ABCD-1234",
                "--service-origin",
                "https://keeppeek.app"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["keeppeek", "relay", "test-turn"]).is_ok());
        assert!(
            Cli::try_parse_from([
                "keeppeek",
                "relay",
                "test-turn",
                "--service-origin",
                "https://keeppeek.app",
                "--token-env",
                "KEEPPEEK_RELAY_JWT",
            ])
            .is_ok()
        );
    }

    #[test]
    fn seismograph_monitor_flag_accepts_expected_values() {
        assert!(seismograph_monitor_enabled("1"));
        assert!(seismograph_monitor_enabled(" true "));
        assert!(seismograph_monitor_enabled("TRUE"));
        assert!(!seismograph_monitor_enabled("0"));
        assert!(!seismograph_monitor_enabled("false"));
        assert!(!seismograph_monitor_enabled(""));
    }
}
