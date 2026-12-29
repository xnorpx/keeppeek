use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use anyhow::{Context, bail};
use clap::{Parser, ValueEnum};
use test_camera::fake_fleet::{
    CameraPorts, CameraProtocol, EventTimeline, FakeCameraSpec, RunningFakeCamera,
    default_events_path,
};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Mode {
    Dahua,
    Hikvision,
    #[value(name = "reo-proto", alias = "reolink")]
    ReoProto,
    #[value(name = "rtsp", alias = "generic-rtsp", alias = "onvif")]
    Rtsp,
    Tapo,
    /// Run all five camera families together on loopback addresses (`127.0.0.11`..`127.0.0.15`).
    Fleet,
}

#[derive(Debug, Parser)]
#[command(
    name = "keeppeek-fake-cameras",
    about = "Run fake Dahua, Hikvision, Reolink, Generic RTSP/ONVIF, and Tapo cameras with precomputed car/person events"
)]
struct Cli {
    /// Camera protocol to emulate, or `fleet` to run all five on loopback (`FAKE_CAMERA_PROTOCOL`).
    #[arg(long, value_enum)]
    protocol: Option<Mode>,

    /// Camera ID used in printed KeepPeek TOML (`FAKE_CAMERA_ID`).
    #[arg(long)]
    id: Option<String>,

    /// Camera display name (`FAKE_CAMERA_NAME`).
    #[arg(long)]
    name: Option<String>,

    /// Local IPv4 bind address (`FAKE_CAMERA_BIND_IP`, defaults to `0.0.0.0` or `127.0.0.11` in fleet mode).
    #[arg(long)]
    bind_ip: Option<Ipv4Addr>,

    /// Advertised IPv4 address for ONVIF and RTSP URLs (`FAKE_CAMERA_ADVERTISE_IP`).
    #[arg(long)]
    advertise_ip: Option<Ipv4Addr>,

    /// Directory containing MP4 clips (`FAKE_CAMERA_MEDIA_DIR`, defaults to `/media`).
    #[arg(long)]
    media_dir: Option<PathBuf>,

    /// Directory containing `*.events.json` timelines (`FAKE_CAMERA_EVENTS_DIR`, defaults to `/media/events`).
    #[arg(long)]
    events_dir: Option<PathBuf>,

    /// Explicit MP4 clip filename or path (`FAKE_CAMERA_CLIP`).
    #[arg(long)]
    clip: Option<PathBuf>,

    /// Explicit event timeline JSON path (`FAKE_CAMERA_EVENTS`).
    #[arg(long)]
    events: Option<PathBuf>,

    /// Username accepted by camera authentication (`FAKE_CAMERA_USERNAME`, defaults to `admin`).
    #[arg(long)]
    username: Option<String>,

    /// Password accepted by camera authentication (`FAKE_CAMERA_PASSWORD`, defaults to `keeppeek-demo`).
    #[arg(long)]
    password: Option<String>,

    /// Reolink UID (`FAKE_CAMERA_UID`, defaults to `KEEPPEEKFAKE0001`).
    #[arg(long)]
    uid: Option<String>,

    /// Fixed RTSP port (`FAKE_CAMERA_RTSP_PORT`, defaults to `8554`).
    #[arg(long)]
    rtsp_port: Option<u16>,

    /// Fixed HTTP CGI / ISAPI / Reolink HTTP / Tapo KLAP / Web UI port (`FAKE_CAMERA_HTTP_PORT`, defaults to `8080`).
    #[arg(long)]
    http_port: Option<u16>,

    /// Fixed ONVIF port (`FAKE_CAMERA_ONVIF_PORT`, defaults to `8000`).
    #[arg(long)]
    onvif_port: Option<u16>,

    /// Fixed Reolink Baichuan TCP port (`FAKE_CAMERA_BAICHUAN_PORT`, defaults to `9000`).
    #[arg(long)]
    baichuan_port: Option<u16>,

    /// Fixed Tapo legacy HTTPS port (`FAKE_CAMERA_TAPO_HTTPS_PORT`, defaults to `8443`).
    #[arg(long)]
    tapo_https_port: Option<u16>,

    /// Fixed Tapo port-8800 media port (`FAKE_CAMERA_TAPO_MEDIA_PORT`, defaults to `8800`).
    #[arg(long)]
    tapo_media_port: Option<u16>,

    /// Event timeline speed multiplier (`FAKE_CAMERA_EVENT_SPEED`, defaults to `1.0`).
    #[arg(long)]
    event_speed: Option<f64>,

    /// Suppress printing the ready-to-use KeepPeek `config.toml` camera section(s) on startup.
    #[arg(long)]
    no_print_config: bool,
}

struct CommonSettings {
    media_dir: PathBuf,
    events_dir: PathBuf,
    username: String,
    password: String,
    uid: String,
    ports: CameraPorts,
    event_speed_scale: f64,
}

fn env_string(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|val| !val.trim().is_empty())
}

fn env_parse<T: std::str::FromStr>(name: &str) -> anyhow::Result<Option<T>>
where
    T::Err: std::fmt::Display,
{
    env_string(name)
        .map(|raw| {
            raw.parse::<T>()
                .map_err(|err| anyhow::anyhow!("invalid {name}='{raw}': {err}"))
        })
        .transpose()
}

fn resolve_mode(cli: &Cli) -> anyhow::Result<Mode> {
    if let Some(mode) = cli.protocol {
        return Ok(mode);
    }
    let Some(raw) = env_string("FAKE_CAMERA_PROTOCOL") else {
        return Ok(Mode::Fleet);
    };
    match raw.to_ascii_lowercase().as_str() {
        "dahua" => Ok(Mode::Dahua),
        "hikvision" => Ok(Mode::Hikvision),
        "reo-proto" | "reolink" => Ok(Mode::ReoProto),
        "rtsp" | "generic-rtsp" | "onvif" => Ok(Mode::Rtsp),
        "tapo" => Ok(Mode::Tapo),
        "fleet" => Ok(Mode::Fleet),
        _ => bail!(
            "invalid FAKE_CAMERA_PROTOCOL='{raw}'; expected dahua, hikvision, reo-proto, rtsp, tapo, or fleet"
        ),
    }
}

fn resolve_ports(cli: &Cli) -> anyhow::Result<CameraPorts> {
    let defaults = CameraPorts::container_defaults();
    Ok(CameraPorts {
        rtsp: cli
            .rtsp_port
            .or(env_parse("FAKE_CAMERA_RTSP_PORT")?)
            .unwrap_or(defaults.rtsp),
        http: cli
            .http_port
            .or(env_parse("FAKE_CAMERA_HTTP_PORT")?)
            .unwrap_or(defaults.http),
        onvif: cli
            .onvif_port
            .or(env_parse("FAKE_CAMERA_ONVIF_PORT")?)
            .unwrap_or(defaults.onvif),
        baichuan: cli
            .baichuan_port
            .or(env_parse("FAKE_CAMERA_BAICHUAN_PORT")?)
            .unwrap_or(defaults.baichuan),
        tapo_https: cli
            .tapo_https_port
            .or(env_parse("FAKE_CAMERA_TAPO_HTTPS_PORT")?)
            .unwrap_or(defaults.tapo_https),
        tapo_media: cli
            .tapo_media_port
            .or(env_parse("FAKE_CAMERA_TAPO_MEDIA_PORT")?)
            .unwrap_or(defaults.tapo_media),
    })
}

fn resolve_common(cli: &Cli) -> anyhow::Result<CommonSettings> {
    let media_dir = cli
        .media_dir
        .clone()
        .or_else(|| env_string("FAKE_CAMERA_MEDIA_DIR").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/media"));
    let events_dir = cli
        .events_dir
        .clone()
        .or_else(|| env_string("FAKE_CAMERA_EVENTS_DIR").map(PathBuf::from))
        .unwrap_or_else(|| media_dir.join("events"));
    Ok(CommonSettings {
        media_dir,
        events_dir,
        username: cli
            .username
            .clone()
            .or_else(|| env_string("FAKE_CAMERA_USERNAME"))
            .unwrap_or_else(|| "admin".to_owned()),
        password: cli
            .password
            .clone()
            .or_else(|| env_string("FAKE_CAMERA_PASSWORD"))
            .unwrap_or_else(|| "keeppeek-demo".to_owned()),
        uid: cli
            .uid
            .clone()
            .or_else(|| env_string("FAKE_CAMERA_UID"))
            .unwrap_or_else(|| "KEEPPEEKFAKE0001".to_owned()),
        ports: resolve_ports(cli)?,
        event_speed_scale: cli
            .event_speed
            .or(env_parse("FAKE_CAMERA_EVENT_SPEED")?)
            .unwrap_or(1.0),
    })
}

fn resolve_clip_path(
    media_dir: &Path,
    explicit: Option<&Path>,
    protocol: CameraProtocol,
) -> PathBuf {
    match explicit {
        Some(path) if path.is_absolute() || path.exists() => path.to_path_buf(),
        Some(relative) => media_dir.join(relative),
        None => media_dir.join(protocol.default_clip()),
    }
}

fn load_timeline(
    events_dir: &Path,
    explicit: Option<&Path>,
    clip_path: &Path,
) -> anyhow::Result<EventTimeline> {
    if let Some(path) = explicit {
        return EventTimeline::load(path);
    }
    if let Some(path) = default_events_path(events_dir, clip_path) {
        return EventTimeline::load(&path);
    }
    let name = clip_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("clip.mp4");
    tracing::warn!(clip = %clip_path.display(), "no precomputed event timeline found; running video-only");
    Ok(EventTimeline::empty(name, 30_000))
}

fn start_fleet(cli: &Cli, common: &CommonSettings) -> anyhow::Result<Vec<RunningFakeCamera>> {
    let base_ip = cli
        .bind_ip
        .or(env_parse("FAKE_CAMERA_BIND_IP")?)
        .unwrap_or(Ipv4Addr::new(127, 0, 0, 11));
    let octets = base_ip.octets();
    let mut cameras = Vec::with_capacity(5);
    for (idx, protocol) in CameraProtocol::all().into_iter().enumerate() {
        let last_octet = octets[3]
            .checked_add(u8::try_from(idx).expect("fleet count fits u8"))
            .context("fleet base IP last octet overflow")?;
        let ip = Ipv4Addr::new(octets[0], octets[1], octets[2], last_octet);
        let clip_path = resolve_clip_path(&common.media_dir, None, protocol);
        let timeline = load_timeline(&common.events_dir, None, &clip_path)?;
        let spec = FakeCameraSpec {
            protocol,
            id: protocol.default_id().to_owned(),
            name: protocol.default_name().to_owned(),
            bind_ip: ip,
            advertise_ip: ip,
            allow_non_loopback: !ip.is_loopback(),
            main_media: clip_path.clone(),
            sub_media: clip_path,
            timeline,
            username: common.username.clone(),
            password: common.password.clone(),
            uid: format!("{}{idx}", common.uid),
            ports: common.ports,
            event_speed_scale: common.event_speed_scale,
        };
        cameras.push(RunningFakeCamera::start(spec)?);
    }
    Ok(cameras)
}

fn start_single(
    cli: &Cli,
    common: CommonSettings,
    protocol: CameraProtocol,
) -> anyhow::Result<RunningFakeCamera> {
    let bind_ip = cli
        .bind_ip
        .or(env_parse("FAKE_CAMERA_BIND_IP")?)
        .unwrap_or(Ipv4Addr::UNSPECIFIED);
    let advertise_ip = cli
        .advertise_ip
        .or(env_parse("FAKE_CAMERA_ADVERTISE_IP")?)
        .unwrap_or_else(|| {
            if bind_ip.is_unspecified() {
                Ipv4Addr::LOCALHOST
            } else {
                bind_ip
            }
        });
    let explicit_clip = cli
        .clip
        .clone()
        .or_else(|| env_string("FAKE_CAMERA_CLIP").map(PathBuf::from));
    let explicit_events = cli
        .events
        .clone()
        .or_else(|| env_string("FAKE_CAMERA_EVENTS").map(PathBuf::from));
    let clip_path = resolve_clip_path(&common.media_dir, explicit_clip.as_deref(), protocol);
    let timeline = load_timeline(&common.events_dir, explicit_events.as_deref(), &clip_path)?;
    let spec = FakeCameraSpec {
        protocol,
        id: cli
            .id
            .clone()
            .or_else(|| env_string("FAKE_CAMERA_ID"))
            .unwrap_or_else(|| protocol.default_id().to_owned()),
        name: cli
            .name
            .clone()
            .or_else(|| env_string("FAKE_CAMERA_NAME"))
            .unwrap_or_else(|| protocol.default_name().to_owned()),
        bind_ip,
        advertise_ip,
        allow_non_loopback: true,
        main_media: clip_path.clone(),
        sub_media: clip_path,
        timeline,
        username: common.username,
        password: common.password,
        uid: common.uid,
        ports: common.ports,
        event_speed_scale: common.event_speed_scale,
    };
    RunningFakeCamera::start(spec)
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let mode = resolve_mode(&cli)?;
    let common = resolve_common(&cli)?;
    let running = match mode {
        Mode::Fleet => start_fleet(&cli, &common)?,
        Mode::Dahua => vec![start_single(&cli, common, CameraProtocol::Dahua)?],
        Mode::Hikvision => vec![start_single(&cli, common, CameraProtocol::Hikvision)?],
        Mode::ReoProto => vec![start_single(&cli, common, CameraProtocol::ReoProto)?],
        Mode::Rtsp => vec![start_single(&cli, common, CameraProtocol::Rtsp)?],
        Mode::Tapo => vec![start_single(&cli, common, CameraProtocol::Tapo)?],
    };

    for camera in &running {
        let ep = camera.endpoints();
        tracing::info!(
            protocol = ep.protocol.as_str(),
            id = %ep.id,
            advertise_ip = %ep.advertise_ip,
            onvif_port = ep.onvif_port,
            http_port = ep.http_port,
            main_rtsp_url = %ep.main_rtsp_url,
            "fake camera ready"
        );
        if !cli.no_print_config {
            println!("{}", ep.keeppeek_toml());
        }
    }

    let (stop_tx, stop_rx) = mpsc::sync_channel(1);
    ctrlc::set_handler(move || {
        let _ = stop_tx.try_send(());
    })?;
    let _ = stop_rx.recv();
    tracing::info!("shutting down fake cameras");
    drop(running);
    Ok(())
}
