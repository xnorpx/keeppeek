use clap::{Parser, Subcommand};
use tracing_subscriber::EnvFilter;

mod catalog;
mod discover;
mod events;
mod reolink_probe;
mod replay;
mod stream_test;

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[derive(Debug, Parser)]
#[command(
    name = "keeppeek-camera",
    about = "Inspect the catalog, discover cameras, and test their live streams"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Report ONVIF capability and explicit service-port evidence in the embedded camera catalog.
    Catalog,
    /// Discover cameras, test credentials, and write staged TOML results.
    Discover(discover::Cli),
    /// Observe ONVIF or ISAPI events without changing camera settings or recording video.
    Events(events::Cli),
    /// Replay a sanitized camera-repro fixture over loopback RTSP, HTTP, and Baichuan.
    Replay(replay::Cli),
    /// Read-only Baichuan probe for Reolink battery info, stream catalog, and `<HaCfg>` webhook support.
    ProbeReolink(reolink_probe::Cli),
    /// Inspect or configure Reolink PIR, AI person detection, and SMTP push eventing over Baichuan.
    ConfigureReolinkPush(reolink_probe::PushCli),
    /// Stream selected camera profiles to MP4 and report ingress statistics.
    Test(stream_test::Cli),
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let is_probe_reolink = matches!(
        cli.command,
        Command::ProbeReolink(_) | Command::ConfigureReolinkPush(_)
    );
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new(if is_probe_reolink {
            "warn"
        } else {
            "info,keeppeek=debug"
        })
    });
    if is_probe_reolink {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .init();
    } else {
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }

    match cli.command {
        Command::Catalog => catalog::run(),
        Command::Discover(command) => discover::run(command),
        Command::Events(command) => {
            tracing::subscriber::with_default(tracing::subscriber::NoSubscriber::default(), || {
                events::run(command)
            })
        }
        Command::Replay(command) => replay::run(command),
        Command::ProbeReolink(command) => reolink_probe::run(command),
        Command::ConfigureReolinkPush(command) => reolink_probe::run_push(command),
        Command::Test(command) => stream_test::run(command),
    }
}
